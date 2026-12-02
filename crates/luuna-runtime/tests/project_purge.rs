//! ADR 0087: purging a project through the authenticated API. A real git
//! checkout and Python check fixtures; no model, and the checkout is never
//! written.
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use luuna_domain::StoreMode;
use luuna_runtime::{router, AppState, RuntimeConfig};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tower::ServiceExt;

const TOKEN: &str = "synthetic-test-token-with-at-least-32-bytes";

/// A runtime with no component toolchain over one data folder, which a
/// restart opens again.
struct Harness {
    app: Option<Router>,
    state: Option<AppState>,
    root: PathBuf,
}
impl Harness {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("luuna-purge-test-{}", uuid::Uuid::new_v4()));
        let mut harness = Self {
            app: None,
            state: None,
            root,
        };
        harness.open();
        harness
    }
    fn open(&mut self) {
        let state = AppState::open(configuration(self.root.clone()))
            .unwrap()
            .without_components();
        self.app = Some(router(state.clone()));
        self.state = Some(state);
    }
    /// Stop this runtime and start another on the same data folder. Settled
    /// workers drop their state, so the owner lock is free shortly after.
    async fn restart(&mut self) {
        self.app = None;
        self.state = None;
        for _ in 0..200 {
            if let Ok(state) = AppState::open(configuration(self.root.clone())) {
                let state = state.without_components();
                self.app = Some(router(state.clone()));
                self.state = Some(state);
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        self.open();
    }
    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        auth: bool,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(path);
        if auth {
            request = request.header("Authorization", format!("Bearer {TOKEN}"));
        }
        if body.is_some() {
            request = request.header("Content-Type", "application/json");
        }
        let response = self
            .app
            .clone()
            .unwrap()
            .oneshot(
                request
                    .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
    async fn request(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.send(method, path, body, true).await
    }
    async fn terminal(&self, id: &str) -> Value {
        for _ in 0..400 {
            let (_, run) = self
                .request("GET", &format!("/api/v1/runs/{id}"), None)
                .await;
            if matches!(
                run["state"].as_str(),
                Some("completed" | "failed" | "cancelled" | "interrupted")
            ) {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("baseline run did not terminate");
    }
    async fn baseline(&self, include_optional: bool) -> String {
        let (status, run) = self
            .request(
                "POST",
                "/api/v1/projects/fixture/baselines",
                Some(json!({"repository_id": "app", "include_optional": include_optional})),
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{run}");
        run["id"].as_str().unwrap().to_owned()
    }
    /// Purge, waiting while a just-settled run is still leaving the runtime.
    async fn purge(&self, confirm: &str) -> (StatusCode, Value) {
        let path = format!("/api/v1/projects/fixture?purge=true&confirm={confirm}");
        for _ in 0..200 {
            let (status, body) = self.request("DELETE", &path, None).await;
            let settling = status == StatusCode::CONFLICT
                && body["error"]
                    .as_str()
                    .is_some_and(|error| error.contains("still settling"));
            if !settling {
                return (status, body);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("a run of the project never settled");
    }
    async fn register(&self, dir: &Path) -> (StatusCode, Value) {
        self.request(
            "POST",
            "/api/v1/projects",
            Some(json!({"id":"fixture","name":"Fixture","repositories":[{"id":"app","path":dir.to_string_lossy()}]})),
        )
        .await
    }
    async fn event_types(&self) -> Vec<String> {
        let (_, events) = self
            .request("GET", "/api/v1/projects/fixture/events", None)
            .await;
        events
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|event| event["type"].as_str().unwrap_or_default().to_owned())
            .collect()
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

fn configuration(root: PathBuf) -> RuntimeConfig {
    RuntimeConfig {
        data_dir: root,
        pi_program: python().into(),
        pi_launcher_args: vec![],
        git_program: "git".into(),
        provider: None,
        model: None,
        token: TOKEN.into(),
        max_run_seconds: 10,
    }
}

fn python() -> String {
    if cfg!(windows) { "python" } else { "python3" }.into()
}

fn check(id: &str, code: &str, required: bool, timeout: u64) -> Value {
    json!({"id": id, "executable": python(), "args": ["-c", code], "required": required,
        "timeout_seconds": timeout, "capabilities": ["python"], "cwd": "."})
}

fn git(dir: &Path, args: &[&str]) {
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
}

fn clean_repository(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    fs::write(dir.join("README.md"), "fixture\n").unwrap();
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname = \"fixture\"\n",
    )
    .unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "initial"]);
    git(
        dir,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/fixture.git",
        ],
    );
}

/// Every file under `dir`, `.git` included, with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

async fn confirm(harness: &Harness) {
    let manifest = json!({
        "schema_version": "0.1", "id": "fixture", "name": "Fixture", "revision": 1,
        "repositories": [{"id": "app", "remote": "https://example.invalid/fixture.git", "default_branch": "main",
            "profiles": ["python"], "execution": "native", "checks": [
                check("unit", "print('test result: ok. 1 passed; 0 failed')", true, 30),
                check("slow", "import time; time.sleep(60)", false, 120),
            ]}],
        "relationships": [],
        "policy": {"approval": "plan", "testing_prerequisite": true, "publish": "automatic_pr", "merge": "human",
            "max_explorers": 1, "max_implementers": 1, "max_task_repairs": 2},
    });
    let (status, view) = harness
        .request(
            "PUT",
            "/api/v1/projects/fixture/manifest",
            Some(json!({"expected_revision": 0, "manifest": manifest})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
}

#[tokio::test]
async fn purging_deletes_the_projects_records_after_a_backup_and_frees_its_id_and_folders() {
    let mut harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    clean_repository(repo.path());
    let (status, view) = harness.register(repo.path()).await;
    assert_eq!(status, StatusCode::CREATED, "{view}");
    let local_path = view["repositories"][0]["local_path"]
        .as_str()
        .unwrap()
        .to_owned();
    confirm(&harness).await;
    let purge = "/api/v1/projects/fixture?purge=true&confirm=fixture";

    // Authentication, explicit confirmation and an existing project first;
    // each refusal changes nothing.
    assert_eq!(
        harness.send("DELETE", purge, None, false).await.0,
        StatusCode::UNAUTHORIZED
    );
    for refused in [
        "/api/v1/projects/fixture?purge=true",
        "/api/v1/projects/fixture?purge=true&confirm=other",
        "/api/v1/projects/fixture?confirm=fixture",
        "/api/v1/projects/fixture?purge=true&confirm=fixture&force=true",
    ] {
        let (status, body) = harness.request("DELETE", refused, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}: {body}");
        assert_eq!(
            harness
                .request("GET", "/api/v1/projects/fixture", None)
                .await
                .0,
            StatusCode::OK,
            "{refused}"
        );
    }
    let (status, body) = harness
        .request("DELETE", "/api/v1/projects/fixture?purge=true", None)
        .await;
    assert!(
        body["error"].as_str().unwrap().contains("confirm=fixture"),
        "{status} {body}"
    );
    let (status, _) = harness
        .request(
            "DELETE",
            "/api/v1/projects/missing?purge=true&confirm=missing",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A running baseline holds the purge back, and names itself.
    let slow = harness.baseline(true).await;
    let (status, body) = harness.request("DELETE", purge, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let error = body["error"].as_str().unwrap();
    assert!(error.contains(&slow), "{error}");
    assert!(error.contains("before purging the project"), "{error}");
    let (status, _) = harness
        .request("POST", &format!("/api/v1/runs/{slow}/cancel"), None)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(harness.terminal(&slow).await["state"], "cancelled");

    // A completed baseline, a ticket, a discovery and Luuna-owned folders.
    let run = harness.baseline(false).await;
    assert_eq!(harness.terminal(&run).await["state"], "completed");
    let (status, ticket) = harness
        .request(
            "POST",
            "/api/v1/projects/fixture/tickets",
            Some(json!({"idempotency_key": "purge-ticket", "title": "Greet", "intent": "Print the greeting.",
                "acceptance_criteria": ["it greets"], "repository_ids": ["app"]})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");
    let (status, discovery) = harness
        .request("POST", "/api/v1/projects/fixture/discover", None)
        .await;
    assert_eq!(status, StatusCode::CREATED, "{discovery}");
    let data = harness.root.clone();
    for (folder, file) in [
        (format!("worktrees/{run}/1/app"), "marker"),
        ("sandboxes/fixture/home".into(), "marker"),
        ("components/projects/fixture".into(), "marker"),
    ] {
        fs::create_dir_all(data.join(&folder)).unwrap();
        fs::write(data.join(&folder).join(file), &folder).unwrap();
    }
    // Repository-mode stores live in the checkout and stay there.
    luuna_storage::write_project_store_mode(
        &data,
        "fixture",
        &StoreMode::Repository {
            repository: "app".into(),
        },
    )
    .unwrap();
    assert!(data.join(format!("artifacts/{run}")).is_dir());
    let slow_artifacts = data.join(format!("artifacts/{slow}")).exists();
    let checkout = snapshot(repo.path());
    assert!(checkout.keys().any(|path| path.starts_with(".git")));

    let (status, body) = harness.purge("fixture").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["purged"], "fixture");
    assert_eq!(body["was_removed"], false);
    assert_eq!(body["deleted"]["projects"], 1);
    assert_eq!(body["deleted"]["runs"], 2);
    assert_eq!(body["deleted"]["tickets"], 1);
    assert_eq!(body["deleted"]["discoveries"], 1);
    assert_eq!(body["deleted"]["baselines"], 2);
    assert_eq!(
        body["kept_checkouts"],
        json!([{"repository_id": "app", "local_path": local_path}])
    );
    assert_eq!(
        body["repository_store"],
        json!({"repository_id": "app", "local_path": local_path})
    );
    let backup = PathBuf::from(body["backup"].as_str().unwrap());
    assert_eq!(backup.parent().unwrap(), data.join("backups"));
    assert!(backup
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("purge-fixture-"));
    let moved: Vec<&str> = body["moved"]
        .as_array()
        .unwrap()
        .iter()
        .map(|path| path.as_str().unwrap())
        .collect();
    let mut expected = vec![
        "project-records/fixture".to_owned(),
        "projects/fixture".into(),
        "components/projects/fixture".into(),
        "sandboxes/fixture".into(),
        format!("worktrees/{run}"),
        format!("artifacts/{run}"),
    ];
    if slow_artifacts {
        expected.push(format!("artifacts/{slow}"));
    }
    for path in &expected {
        assert!(moved.contains(&path.as_str()), "{path} not in {moved:?}");
        assert!(!data.join(path).exists(), "{path} is still in place");
        assert!(
            backup.join("files").join(path).exists(),
            "{path} not backed up"
        );
    }
    assert_eq!(
        fs::read_to_string(backup.join(format!("files/worktrees/{run}/1/app/marker"))).unwrap(),
        format!("worktrees/{run}/1/app")
    );
    assert!(backup.join("luuna.sqlite3").is_file());
    let manifest: Value =
        serde_json::from_slice(&fs::read(backup.join("purge.json")).unwrap()).unwrap();
    assert_eq!(manifest["state"], "complete");
    let log = fs::read_to_string(data.join("backups/purges.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 1);
    assert!(log.contains("\"project.purged\""), "{log}");
    // The checkout, .git included, is byte for byte what it was.
    assert_eq!(snapshot(repo.path()), checkout);
    assert_eq!(
        harness
            .request("GET", "/api/v1/projects/fixture", None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    for id in [&run, &slow] {
        assert_eq!(
            harness
                .request("GET", &format!("/api/v1/runs/{id}"), None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }
    let (status, _) = harness.purge("fixture").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A restart keeps it gone, and the same folder starts a new project.
    harness.restart().await;
    assert_eq!(
        harness
            .request("GET", "/api/v1/projects/fixture", None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let (_, list) = harness.request("GET", "/api/v1/projects", None).await;
    assert_eq!(list, json!([]));
    let (status, view) = harness.register(repo.path()).await;
    assert_eq!(status, StatusCode::CREATED, "{view}");
    let types = harness.event_types().await;
    assert!(
        !types
            .iter()
            .any(|t| t == "project.removed" || t == "project.restored"),
        "{types:?}"
    );
    let (_, baselines) = harness
        .request("GET", "/api/v1/projects/fixture/baselines", None)
        .await;
    assert_eq!(baselines, json!([]));
    assert!(!data.join(format!("worktrees/{run}")).exists());

    // A removed project can be purged too.
    let (status, body) = harness
        .request("DELETE", "/api/v1/projects/fixture", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"removed": "fixture"}));
    let (status, body) = harness.purge("fixture").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["was_removed"], true);
    assert_eq!(body["repository_store"], Value::Null);
    let log = fs::read_to_string(data.join("backups/purges.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 2);
    let (status, _) = harness.register(repo.path()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(snapshot(repo.path()), checkout);
}

/// An Orbit command a crash interrupted leaves its artifacts under
/// `orbit/<execution>/` without its closing event. The start is recorded
/// before anything runs, so a purge after the restart still finds the folder
/// and moves it into the backup. The first runtime runs on a tokio runtime of
/// its own, shut down while the command runs, as a crash would end it.
#[test]
fn a_purge_moves_the_artifacts_of_an_orbit_command_a_crash_interrupted() {
    let mut harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    clean_repository(repo.path());
    let checkout = snapshot(repo.path());
    let data = harness.root.clone();
    let crashed = tokio::runtime::Runtime::new().unwrap();
    let execution = crashed.block_on(async {
        let (status, view) = harness.register(repo.path()).await;
        assert_eq!(status, StatusCode::CREATED, "{view}");
        let request = Request::builder()
            .method("POST")
            .uri("/api/v1/projects/fixture/orbit/exec")
            .header("Authorization", format!("Bearer {TOKEN}"))
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({"executable": python(), "args": ["-c", "import time; time.sleep(60)"],
                    "timeout_seconds": 120})
                .to_string(),
            ))
            .unwrap();
        tokio::spawn(harness.app.clone().unwrap().oneshot(request));
        for _ in 0..400 {
            let started = fs::read_dir(data.join("orbit"))
                .into_iter()
                .flatten()
                .flatten()
                .find(|entry| entry.path().join("app").is_dir());
            if let Some(entry) = started {
                return entry.file_name().to_string_lossy().into_owned();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the Orbit command never started");
    });
    // The crash: the command and its request end without a result.
    crashed.shutdown_timeout(Duration::from_secs(30));
    let entry = format!("orbit/{execution}");
    assert!(data.join(&entry).is_dir());

    tokio::runtime::Runtime::new().unwrap().block_on(async {
        harness.restart().await;
        let (status, body) = harness.purge("fixture").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            body["moved"]
                .as_array()
                .unwrap()
                .iter()
                .any(|path| path == entry.as_str()),
            "{entry} not moved: {body}"
        );
        assert!(!data.join(&entry).exists(), "{entry} is still in place");
        let backup = PathBuf::from(body["backup"].as_str().unwrap());
        assert!(backup.join("files").join(&entry).join("app").is_dir());
    });
    assert_eq!(snapshot(repo.path()), checkout);
}
