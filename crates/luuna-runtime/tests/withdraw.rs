//! ADR 0083 through the authenticated API with the synthetic Pi fixture: a
//! workflow with no work running is cancelled directly, and a plan made for an
//! earlier ticket revision can still be withdrawn.
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use luuna_runtime::{router, AppState, RuntimeConfig};
use serde_json::{json, Value};
use std::{fs, path::Path, path::PathBuf, process::Command, time::Duration};
use tower::ServiceExt;

const TOKEN: &str = "synthetic-test-token-with-at-least-32-bytes";

struct Harness {
    app: Router,
    state: AppState,
    root: PathBuf,
}
impl Harness {
    fn new() -> Self {
        Self::with_pi(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/pi-rpc/mock_pi.py")
                .canonicalize()
                .unwrap(),
        )
    }
    fn with_pi(script: PathBuf) -> Self {
        let root =
            std::env::temp_dir().join(format!("luuna-withdraw-test-{}", uuid::Uuid::new_v4()));
        let state = AppState::open(RuntimeConfig {
            data_dir: root.clone(),
            pi_program: python().into(),
            pi_launcher_args: vec![script.to_string_lossy().into_owned()],
            git_program: "git".into(),
            provider: None,
            model: None,
            token: TOKEN.into(),
            max_run_seconds: 10,
        })
        .unwrap();
        Self {
            app: router(state.clone()),
            state,
            root,
        }
    }
    async fn request(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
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
    async fn run(&self, id: &str) -> Value {
        self.request("GET", &format!("/api/v1/runs/{id}"), None)
            .await
            .1
    }
    /// Wait until the run leaves `Implementing`/`Running`; `validating` is the M2c settle state.
    async fn settled(&self, id: &str) -> Value {
        for _ in 0..600 {
            let run = self.run(id).await;
            if run["state"] == "validating" {
                self.released(id).await;
                return run;
            }
            if matches!(
                run["state"].as_str(),
                Some("completed" | "failed" | "cancelled" | "interrupted")
            ) {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("run did not settle: {}", self.run(id).await);
    }
    /// The runtime reports `validating` before it removes the run from its active
    /// map (src/lib.rs); wait for the candidate view to say it has let go.
    async fn released(&self, id: &str) {
        for _ in 0..600 {
            if self.candidate(id).await["active"] == false {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("run was never released: {}", self.candidate(id).await);
    }
    async fn events(&self, id: &str) -> Vec<Value> {
        self.request("GET", &format!("/api/v1/runs/{id}/events"), None)
            .await
            .1
            .as_array()
            .cloned()
            .unwrap_or_default()
    }
    async fn confirm(&self, revision: u64, checks: Vec<Value>) -> Value {
        let manifest = json!({
            "schema_version": "0.1", "id": "fixture", "name": "Fixture", "revision": revision + 1,
            "repositories": [{"id": "app", "remote": "https://example.invalid/fixture.git", "default_branch": "main",
                "profiles": ["python"], "execution": "native", "checks": checks}],
            "relationships": [],
            "policy": {"approval": "plan", "testing_prerequisite": true, "publish": "automatic_pr", "merge": "human",
                "max_explorers": 1, "max_implementers": 1, "max_task_repairs": 2},
        });
        let (status, view) = self
            .request(
                "PUT",
                "/api/v1/projects/fixture/manifest",
                Some(json!({"expected_revision": revision, "manifest": manifest})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        view
    }
    async fn baseline(&self) {
        let (status, run) = self
            .request(
                "POST",
                "/api/v1/projects/fixture/baselines",
                Some(json!({"repository_id": "app"})),
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{run}");
        let run = self.settled(run["id"].as_str().unwrap()).await;
        assert_eq!(run["state"], "completed", "{run}");
    }
    async fn ticket(&self, scenario: &str) -> Value {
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
        ticket
    }
    async fn plan(&self, ticket_id: &str, budgets: Value) -> Value {
        let (status, opened) = self
            .request(
                "POST",
                &format!("/api/v1/tickets/{ticket_id}/plans"),
                Some(json!({
                    "task": {"repository_id": "app", "paths": ["src"], "operations": ["read", "write"]},
                    "budgets": budgets,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{opened}");
        opened
    }
    async fn approve(&self, plan: &Value) -> Value {
        let (status, approved) = self
            .request(
                "POST",
                &format!("/api/v1/plans/{}/approvals", plan["id"].as_str().unwrap()),
                Some(json!({"plan_revision": plan["revision"], "plan_hash": plan["hash"], "approved_by": "developer"})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{approved}");
        approved
    }
    async fn implement(&self, run_id: &str) -> (StatusCode, Value) {
        self.request(
            "POST",
            &format!("/api/v1/runs/{run_id}/implement"),
            Some(json!({"provider": "test", "model": "synthetic"})),
        )
        .await
    }
    async fn candidate(&self, run_id: &str) -> Value {
        let (status, body) = self
            .request("GET", &format!("/api/v1/runs/{run_id}/candidate"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.state.cancel_active();
        // A restart transfers ownership of this directory to the new harness.
        if !self.root.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

fn python() -> String {
    if cfg!(windows) { "python" } else { "python3" }.into()
}
fn check(id: &str, code: &str) -> Value {
    json!({"id": id, "executable": python(), "args": ["-c", code], "required": true,
        "timeout_seconds": 30, "capabilities": ["python"], "cwd": "."})
}
fn passing_check() -> Value {
    check(
        "unit",
        "print('running 1 tests'); print('test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured')",
    )
}
fn git(dir: &Path, args: &[&str]) -> String {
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
fn clean_repository(dir: &Path) {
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
async fn register(harness: &Harness, dir: &Path) {
    let (status, view) = harness
        .request(
            "POST",
            "/api/v1/projects",
            Some(json!({"id":"fixture","name":"Fixture","repositories":[{"id":"app","path":dir.to_string_lossy()}]})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{view}");
}
/// Working files and git index of the developer checkout; the shared object store may grow.
async fn ready(harness: &Harness, repo: &Path) {
    clean_repository(repo);
    register(harness, repo).await;
    harness.confirm(0, vec![passing_check()]).await;
    harness.baseline().await;
}

async fn cancel(harness: &Harness, run_id: &str) -> (StatusCode, Value) {
    harness
        .request("POST", &format!("/api/v1/runs/{run_id}/cancel"), None)
        .await
}
async fn cancelled_events(harness: &Harness, run_id: &str) -> Vec<Value> {
    harness
        .events(run_id)
        .await
        .into_iter()
        .filter(|e| e["type"] == "run.cancelled")
        .collect()
}

#[tokio::test]
async fn an_approved_workflow_that_never_started_is_cancelled_and_the_ticket_can_be_planned_again()
{
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    ready(&harness, repo.path()).await;
    let ticket = harness.ticket("write_in_scope").await;
    let ticket_id = ticket["id"].as_str().unwrap().to_owned();
    let opened = harness.plan(&ticket_id, json!({})).await;
    harness.approve(&opened["plan"]).await;
    let run_id = opened["run"]["id"].as_str().unwrap().to_owned();
    assert_eq!(harness.run(&run_id).await["state"], "approved");

    let (status, run) = cancel(&harness, &run_id).await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(run["state"], "cancelled");
    let events = cancelled_events(&harness, &run_id).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["payload"]["previous_state"], "approved");
    assert!(events[0]["payload"]["reason"]
        .as_str()
        .unwrap()
        .contains("no work was running"));

    let (status, again) = cancel(&harness, &run_id).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["state"], "cancelled");
    assert_eq!(cancelled_events(&harness, &run_id).await.len(), 1);

    let (status, refused) = harness.implement(&run_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");

    let next = harness.plan(&ticket_id, json!({})).await;
    assert_eq!(next["run"]["state"], "plan_ready", "{next}");
    assert_eq!(next["plan"]["revision"], 2, "{next}");
}

#[tokio::test]
async fn a_plan_ready_workflow_is_withdrawn_before_approval() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    ready(&harness, repo.path()).await;
    let ticket = harness.ticket("write_in_scope").await;
    let opened = harness
        .plan(ticket["id"].as_str().unwrap(), json!({}))
        .await;
    let run_id = opened["run"]["id"].as_str().unwrap().to_owned();
    assert_eq!(harness.run(&run_id).await["state"], "plan_ready");

    let (status, run) = cancel(&harness, &run_id).await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(run["state"], "cancelled");
    let events = cancelled_events(&harness, &run_id).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["payload"]["previous_state"], "plan_ready");

    let plan = &opened["plan"];
    let (status, refused) = harness
        .request(
            "POST",
            &format!("/api/v1/plans/{}/approvals", plan["id"].as_str().unwrap()),
            Some(json!({"plan_revision": plan["revision"], "plan_hash": plan["hash"], "approved_by": "developer"})),
        )
        .await;
    assert!(!status.is_success(), "{status} {refused}");
    assert_eq!(harness.run(&run_id).await["state"], "cancelled");
}

#[tokio::test]
async fn a_ticket_edit_leaves_the_approved_plan_approved_but_stale_and_cancel_still_settles_it() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    ready(&harness, repo.path()).await;
    let ticket = harness.ticket("write_in_scope").await;
    let ticket_id = ticket["id"].as_str().unwrap().to_owned();
    let opened = harness.plan(&ticket_id, json!({})).await;
    harness.approve(&opened["plan"]).await;
    let run_id = opened["run"]["id"].as_str().unwrap().to_owned();

    let (status, edited) = harness
        .request(
            "PUT",
            &format!("/api/v1/tickets/{ticket_id}"),
            Some(json!({"expected_revision": 1, "title": "Implement the new greeting"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["revision"], 2);
    let run = harness.run(&run_id).await;
    assert_eq!(run["state"], "approved", "{run}");
    assert_eq!(run["metadata"]["ticket_revision"], 1, "{run}");

    let (status, run) = cancel(&harness, &run_id).await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(run["state"], "cancelled");
}
