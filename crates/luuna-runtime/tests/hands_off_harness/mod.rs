//! The hands-off test harness (copied from `hands_off.rs`, parameterized
//! by budgets and by whether the approval is hands-off), shared by
//! `base_follows_main.rs` and `writer_retry.rs`.
#![allow(dead_code)]
use super::support::{start_fake_github, Fake};
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use luuna_runtime::{router, AppState, PublicationSettings, RuntimeConfig};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tower::ServiceExt;

pub const TOKEN: &str = "synthetic-test-token-with-at-least-32-bytes";
pub const REMOTE: &str = "https://github.com/luuna-test/fixture.git";

pub struct Harness {
    app: Router,
    pub state: Option<AppState>,
    root: PathBuf,
    pub fake: Fake,
    api: String,
}

pub fn open(root: &Path, api: &str) -> Result<AppState, String> {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/pi-rpc/mock_pi.py")
        .canonicalize()
        .unwrap();
    AppState::open(RuntimeConfig {
        data_dir: root.to_path_buf(),
        pi_program: python().into(),
        pi_launcher_args: vec![script.to_string_lossy().into_owned()],
        git_program: "git".into(),
        provider: None,
        model: None,
        token: TOKEN.into(),
        max_run_seconds: 10,
    })
    .map(|state| {
        state.with_publication(PublicationSettings {
            github_api_url: api.to_owned(),
            github_token: Some("synthetic-github-token".into()),
            request_timeout: Duration::from_secs(1),
            observe_timeout: Duration::from_secs(5),
            git_timeout: Duration::from_secs(60),
        })
    })
    .map_err(|error| error.to_string())
}

impl Harness {
    pub async fn new() -> Self {
        let (fake, api) = start_fake_github().await;
        let root = std::env::temp_dir().join(format!("luuna-hands-off-{}", uuid::Uuid::new_v4()));
        let state = open(&root, &api).unwrap();
        Self {
            app: router(state.clone()),
            state: Some(state),
            root,
            fake,
            api,
        }
    }

    /// An orderly runtime stop, then a new runtime on the same data directory:
    /// startup recovery runs and hands-off workflows resume.
    pub async fn restart(&mut self) {
        let state = self.state.take().unwrap();
        state.shutdown().await;
        // Drop every clone this harness holds, then wait for the old drivers
        // to let go of the data directory's owner lock.
        drop(state);
        self.app = Router::new();
        let state = loop {
            match open(&self.root, &self.api) {
                Ok(state) => break state,
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        };
        self.app = router(state.clone());
        self.state = Some(state);
    }

    /// [`Self::restart`] where the stopping runtime first waits up to
    /// `drain` for running writers (luuna-6adb).
    pub async fn restart_with_writer_drain(&mut self, drain: Duration) {
        let state = self.state.take().unwrap().with_writer_drain(drain);
        self.state = Some(state);
        self.restart().await;
    }

    pub async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("Authorization", format!("Bearer {TOKEN}"));
        if body.is_some() {
            request = request.header("Content-Type", "application/json");
        }
        let response = self
            .app
            .clone()
            .oneshot(
                request
                    .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 32 * 1024 * 1024)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
    pub async fn run(&self, id: &str) -> Value {
        self.request("GET", &format!("/api/v1/runs/{id}"), None)
            .await
            .1
    }
    pub async fn events(&self, id: &str) -> Vec<String> {
        self.request("GET", &format!("/api/v1/runs/{id}/events"), None)
            .await
            .1
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|e| e["type"].as_str().unwrap_or_default().to_owned())
            .collect()
    }
    pub async fn wait_for_event(&self, id: &str, kind: &str) {
        for _ in 0..1200 {
            if self.events(id).await.iter().any(|e| e == kind) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no {kind} event: {:?}", self.events(id).await);
    }
    pub async fn register(&self, repo: &Path, checks: Vec<Value>) {
        clean_repository(repo);
        let (status, view) = self
            .request(
                "POST",
                "/api/v1/projects",
                Some(json!({"id":"fixture","name":"Fixture","repositories":[{"id":"app","path":repo.to_string_lossy()}]})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{view}");
        let manifest = json!({
            "schema_version": "0.1", "id": "fixture", "name": "Fixture", "revision": 1,
            "repositories": [{"id": "app", "remote": REMOTE, "default_branch": "main",
                "profiles": ["python"], "execution": "native", "checks": checks}],
            "relationships": [],
            "policy": {"approval": "plan", "testing_prerequisite": true, "publish": "automatic_pr", "merge": "human",
                "max_explorers": 1, "max_implementers": 1, "max_task_repairs": 2},
        });
        let (status, view) = self
            .request(
                "PUT",
                "/api/v1/projects/fixture/manifest",
                Some(json!({"expected_revision": 0, "manifest": manifest})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        let (status, run) = self
            .request(
                "POST",
                "/api/v1/projects/fixture/baselines",
                Some(json!({"repository_id": "app"})),
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{run}");
        let id = run["id"].as_str().unwrap();
        for _ in 0..1200 {
            if self.run(id).await["state"] == "completed" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("baseline did not complete: {}", self.run(id).await);
    }
    /// Ticket and plan, not yet approved: the opened plan and its workflow run.
    pub async fn open_plan(&self, scenario: &str, budgets: Value) -> (Value, String) {
        let (status, ticket) = self
            .request(
                "POST",
                "/api/v1/projects/fixture/tickets",
                Some(json!({
                    "idempotency_key": format!("key-{}", uuid::Uuid::new_v4()),
                    "title": "Implement the greeting",
                    "intent": "Make src/main.py print the greeting.",
                    "acceptance_criteria": [format!("fixture:{scenario}"), "main prints the greeting"],
                    "repository_ids": ["app"],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{ticket}");
        let (status, opened) = self
            .request(
                "POST",
                &format!("/api/v1/tickets/{}/plans", ticket["id"].as_str().unwrap()),
                Some(json!({
                    "task": {"repository_id": "app", "paths": ["src"], "operations": ["read", "write"]},
                    "budgets": budgets,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{opened}");
        (
            opened["plan"].clone(),
            opened["run"]["id"].as_str().unwrap().to_owned(),
        )
    }
    /// Ticket, plan and a hands-off approval: the last call any client makes.
    pub async fn approve_hands_off(
        &self,
        scenario: &str,
        budgets: Value,
        hands_off: bool,
    ) -> String {
        let (plan, run) = self.open_plan(scenario, budgets).await;
        let plan = &plan;
        let (status, approved) = self
            .request(
                "POST",
                &format!("/api/v1/plans/{}/approvals", plan["id"].as_str().unwrap()),
                Some(if hands_off {
                    json!({"plan_revision": plan["revision"], "plan_hash": plan["hash"], "approved_by": "developer",
                        "hands_off": {"provider": "test", "model": "synthetic"}})
                } else {
                    json!({"plan_revision": plan["revision"], "plan_hash": plan["hash"], "approved_by": "developer"})
                }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{approved}");
        run
    }
    /// Wait, without acting, until the workflow's pull request is open.
    pub async fn published(&self, id: &str) -> Value {
        for _ in 0..2400 {
            let (status, record) = self
                .request("GET", &format!("/api/v1/runs/{id}/publication"), None)
                .await;
            if status == StatusCode::OK && record["publication_state"] == "pr_open" {
                return record;
            }
            // The runtime records why it stopped driving; a state such as
            // `failed` alone is not final while an automatic repair follows.
            let events = self.events(id).await;
            if status != StatusCode::OK && events.iter().any(|e| e == "workflow.hands_off_stopped")
            {
                let (_, raw) = self
                    .request("GET", &format!("/api/v1/runs/{id}/events"), None)
                    .await;
                panic!("workflow stopped: {} {raw}", self.run(id).await);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "never published: {} {:?}",
            self.run(id).await,
            self.events(id).await
        );
    }
    pub fn pull_requests(&self) -> usize {
        self.fake.lock().unwrap().count("POST", "/pulls")
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(state) = &self.state {
            state.cancel_active();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub struct Repo(tempfile::TempDir);
impl Repo {
    pub fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    pub fn path(&self) -> &Path {
        self.0.path()
    }
}
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(bare_path(self.0.path()));
    }
}

pub fn python() -> String {
    if cfg!(windows) { "python" } else { "python3" }.into()
}
pub fn check(code: &str) -> Value {
    json!({"id": "unit", "executable": python(), "args": ["-c", code], "required": true,
        "timeout_seconds": 60, "capabilities": ["python"], "cwd": "."})
}
pub const PASSING: &str =
    "print('running 1 tests'); print('test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured')";
pub fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}
pub fn clean_repository(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("README.md"), "fixture\n").unwrap();
    fs::write(dir.join("src/main.py"), "print('fixture')\n").unwrap();
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname = \"fixture\"\n",
    )
    .unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "initial"]);
    git(dir, &["remote", "add", "origin", REMOTE]);
    let bare = bare_path(dir);
    git(dir, &["init", "-q", "--bare", "-b", "main", &bare]);
    git(dir, &["push", "-q", &bare, "main:refs/heads/main"]);
    git(
        dir,
        &["config", &format!("url.{bare}.pushInsteadOf"), REMOTE],
    );
}
pub fn bare_path(dir: &Path) -> String {
    dir.parent()
        .unwrap()
        .join(format!(
            "{}-origin.git",
            dir.file_name().unwrap().to_string_lossy()
        ))
        .to_string_lossy()
        .replace('\\', "/")
}
pub fn snapshot(dir: &Path) -> (String, String) {
    (
        git(dir, &["rev-parse", "HEAD"]),
        git(dir, &["status", "--porcelain=v1", "--untracked-files=all"]),
    )
}
