//! A baseline that runs in the developer checkout (ADR 0084) re-inspects it
//! after every recipe: an edit or a moved HEAD while checks ran refuses the
//! evidence and names what changed, and the checkout is never written by
//! Luuna (luuna-3cad). The "concurrent edit" is made by a fixture check, the
//! runtime cannot tell who changed the checkout and must not need to.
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
        let root =
            std::env::temp_dir().join(format!("luuna-baseline-test-{}", uuid::Uuid::new_v4()));
        let state = AppState::open(runtime_config(&root)).unwrap();
        Self::serving(state, root)
    }
    fn serving(state: AppState, root: PathBuf) -> Self {
        Self {
            app: router(state.clone()),
            state,
            root,
        }
    }
    async fn raw(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Vec<u8>) {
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
        (status, bytes.to_vec())
    }
    async fn request(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (status, bytes) = self.raw(method, path, body).await;
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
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
    async fn events(&self, id: &str) -> Vec<Value> {
        let (_, events) = self
            .request("GET", &format!("/api/v1/runs/{id}/events"), None)
            .await;
        events.as_array().cloned().unwrap_or_default()
    }
    async fn confirm(&self, project: &str, revision: u64, checks: Vec<Value>) -> Value {
        let manifest = json!({
            "schema_version": "0.1", "id": project, "name": "Fixture", "revision": revision + 1,
            "repositories": [{"id": "app", "remote": "https://example.invalid/fixture.git", "default_branch": "main",
                "profiles": ["python"], "execution": "native", "checks": checks}],
            "relationships": [],
            "policy": {"approval": "plan", "testing_prerequisite": true, "publish": "automatic_pr", "merge": "human",
                "max_explorers": 1, "max_implementers": 1, "max_task_repairs": 2},
        });
        let (status, view) = self
            .request(
                "PUT",
                &format!("/api/v1/projects/{project}/manifest"),
                Some(json!({"expected_revision": revision, "manifest": manifest})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        view
    }
    async fn baseline(&self, project: &str, include_optional: bool) -> Value {
        let (status, run) = self
            .request(
                "POST",
                &format!("/api/v1/projects/{project}/baselines"),
                Some(json!({"repository_id": "app", "include_optional": include_optional})),
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{run}");
        run
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.state.cancel_active();
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn runtime_config(root: &Path) -> RuntimeConfig {
    RuntimeConfig {
        data_dir: root.to_path_buf(),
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

async fn recorded(harness: &Harness, run_id: &str) -> Value {
    let (_, baselines) = harness
        .request("GET", "/api/v1/projects/fixture/baselines", None)
        .await;
    baselines
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["run_id"] == run_id)
        .cloned()
        .unwrap_or_else(|| panic!("no baseline for run {run_id}: {baselines}"))
}

fn started(events: &[Value], recipe: &str) -> bool {
    events
        .iter()
        .any(|e| e["type"] == "check.started" && e["payload"]["recipe_id"] == recipe)
}

#[tokio::test]
async fn an_unchanged_checkout_passes_as_before() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    clean_repository(repo.path());
    register(&harness, repo.path()).await;
    harness
        .confirm(
            "fixture",
            0,
            vec![
                check("first", "print('ran 1 test')", true, 30),
                check("second", "print('ran 1 test')", true, 30),
            ],
        )
        .await;
    let head = git(repo.path(), &["rev-parse", "HEAD"]);
    let run = harness.baseline("fixture", false).await;
    let id = run["id"].as_str().unwrap().to_owned();
    let terminal = harness.terminal(&id).await;
    assert_eq!(terminal["state"], "completed", "{terminal}");
    let baseline = recorded(&harness, &id).await;
    assert_eq!(baseline["status"], "passed", "{baseline}");
    assert_eq!(baseline["identity"]["commit"], head);
    assert_eq!(baseline["results"].as_array().unwrap().len(), 2);
    assert_eq!(git(repo.path(), &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn a_file_edited_mid_run_refuses_the_baseline_and_names_it() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    clean_repository(repo.path());
    register(&harness, repo.path()).await;
    // The first check fails on its own after the edit: the edit, not the
    // check's verdict, is what the baseline reports, and no later check runs.
    harness
        .confirm(
            "fixture",
            0,
            vec![
                check(
                    "edit",
                    "open('README.md', 'a').write('edited mid-run'); raise SystemExit(1)",
                    true,
                    30,
                ),
                check("after", "print('ran 1 test')", true, 30),
            ],
        )
        .await;
    let run = harness.baseline("fixture", false).await;
    let id = run["id"].as_str().unwrap().to_owned();
    let terminal = harness.terminal(&id).await;
    assert_eq!(terminal["state"], "failed", "{terminal}");
    let baseline = recorded(&harness, &id).await;
    assert_eq!(baseline["status"], "failed", "{baseline}");
    let reason = baseline["reason"].as_str().unwrap();
    assert!(
        reason.contains("checkout changed during the baseline")
            && reason.contains("README.md")
            && reason.contains("start the baseline again"),
        "{reason}"
    );
    assert!(!started(&harness.events(&id).await, "after"));
    // Luuna leaves the developer's edit where it is.
    assert_eq!(
        fs::read_to_string(repo.path().join("README.md")).unwrap(),
        "fixture\nedited mid-run"
    );
}

#[tokio::test]
async fn head_moved_mid_run_refuses_the_baseline() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    clean_repository(repo.path());
    register(&harness, repo.path()).await;
    let commit = &code_commit("code.txt", "moved");
    harness
        .confirm(
            "fixture",
            0,
            vec![
                check("commit", commit, true, 30),
                check("after", "print('ran 1 test')", true, 30),
            ],
        )
        .await;
    let head = git(repo.path(), &["rev-parse", "HEAD"]);
    let run = harness.baseline("fixture", false).await;
    let id = run["id"].as_str().unwrap().to_owned();
    let terminal = harness.terminal(&id).await;
    assert_eq!(terminal["state"], "failed", "{terminal}");
    let baseline = recorded(&harness, &id).await;
    assert_eq!(baseline["status"], "failed", "{baseline}");
    let reason = baseline["reason"].as_str().unwrap();
    assert!(
        reason.contains("checkout changed during the baseline")
            && reason.contains(&format!("HEAD moved from {head}")),
        "{reason}"
    );
    assert_eq!(baseline["results"][0]["status"], "passed");
    assert!(!started(&harness.events(&id).await, "after"));
}

/// A fixture check that commits one file in the checkout, as a developer or
/// Luuna's store auto-commit (ADR 0068) would while checks run.
fn code_commit(path: &str, message: &str) -> String {
    format!(
        "import os, subprocess; os.makedirs(os.path.dirname('{path}') or '.', exist_ok=True); open('{path}', 'a').write('x\\n'); subprocess.run(['git', 'add', '--', '{path}'], check=True); subprocess.run(['git', '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', '-c', 'commit.gpgsign=false', 'commit', '-q', '-m', '{message}'], check=True); print('ran 1 test')"
    )
}

#[tokio::test]
async fn a_store_only_commit_mid_run_keeps_the_baseline() {
    // The runtime commits its own .luuna/ store after a ticket or memory
    // write (ADR 0068); that moves HEAD but not the code the checks read, so
    // the baseline still passes, bound to the commit it started at
    // (luuna-7ac0).
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    clean_repository(repo.path());
    register(&harness, repo.path()).await;
    harness
        .confirm(
            "fixture",
            0,
            vec![
                check(
                    "store",
                    &code_commit(".luuna/missions/issues.jsonl", "luuna: missions create"),
                    true,
                    30,
                ),
                check("after", "print('ran 1 test')", true, 30),
            ],
        )
        .await;
    let head = git(repo.path(), &["rev-parse", "HEAD"]);
    let run = harness.baseline("fixture", false).await;
    let id = run["id"].as_str().unwrap().to_owned();
    let terminal = harness.terminal(&id).await;
    assert_eq!(terminal["state"], "completed", "{terminal}");
    let baseline = recorded(&harness, &id).await;
    assert_eq!(baseline["status"], "passed", "{baseline}");
    assert_ne!(git(repo.path(), &["rev-parse", "HEAD"]), head);
    assert_eq!(baseline["identity"]["commit"], head, "{baseline}");
    assert!(started(&harness.events(&id).await, "after"));
}
