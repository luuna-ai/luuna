//! Hands-off workflows (ADR 0105) through the authenticated API with the
//! synthetic Pi fixture, a local bare repository standing in for the GitHub
//! remote and a fake GitHub REST server. After the approval no client calls
//! implement, validate, repair or publish: the runtime drives the plan to an
//! open pull request, queues a second workflow behind the repository writer
//! slot, resumes validation after a restart and repairs a candidate after the
//! developer's HEAD moved past the planned base. Merge stays human.
mod support;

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
use support::{assert_no_merge_requests, start_fake_github, Fake};
use tower::ServiceExt;

const TOKEN: &str = "synthetic-test-token-with-at-least-32-bytes";
const REMOTE: &str = "https://github.com/luuna-test/fixture.git";

struct Harness {
    app: Router,
    state: Option<AppState>,
    root: PathBuf,
    fake: Fake,
    api: String,
}

fn open(root: &Path, api: &str) -> Result<AppState, String> {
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
    async fn new() -> Self {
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
    async fn restart(&mut self) {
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
    async fn events(&self, id: &str) -> Vec<String> {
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
    async fn wait_for_event(&self, id: &str, kind: &str) {
        for _ in 0..1200 {
            if self.events(id).await.iter().any(|e| e == kind) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no {kind} event: {:?}", self.events(id).await);
    }
    async fn register(&self, repo: &Path, checks: Vec<Value>) {
        self.register_with(repo, checks, json!({})).await
    }
    /// `register`, with extra manifest policy fields.
    async fn register_with(&self, repo: &Path, checks: Vec<Value>, policy: Value) {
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
        let mut manifest = manifest;
        for (key, value) in policy.as_object().into_iter().flatten() {
            manifest["policy"][key] = value.clone();
        }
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
    /// Ticket, plan and a hands-off approval: the last call any client makes.
    async fn approve_hands_off(&self, scenario: &str) -> String {
        self.approve_hands_off_with(scenario, json!({"max_attempts": 2}), None)
            .await
    }
    async fn approve_hands_off_with(
        &self,
        scenario: &str,
        budgets: Value,
        max_task_repairs: Option<u32>,
    ) -> String {
        self.approve_labelled(scenario, budgets, max_task_repairs, &[])
            .await
    }
    async fn approve_labelled(
        &self,
        scenario: &str,
        budgets: Value,
        max_task_repairs: Option<u32>,
        labels: &[&str],
    ) -> String {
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
                    "labels": labels,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{ticket}");
        let (status, opened) = self
            .request(
                "POST",
                &format!("/api/v1/tickets/{}/plans", ticket["id"].as_str().unwrap()),
                Some({
                    let mut body = json!({
                        "task": {"repository_id": "app", "paths": ["src"], "operations": ["read", "write"]},
                        "budgets": budgets,
                    });
                    if let Some(allowance) = max_task_repairs {
                        body["max_task_repairs"] = json!(allowance);
                    }
                    body
                }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{opened}");
        let plan = &opened["plan"];
        let (status, approved) = self
            .request(
                "POST",
                &format!("/api/v1/plans/{}/approvals", plan["id"].as_str().unwrap()),
                Some(json!({"plan_revision": plan["revision"], "plan_hash": plan["hash"], "approved_by": "developer",
                    "hands_off": {"provider": "test", "model": "synthetic"}})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{approved}");
        opened["run"]["id"].as_str().unwrap().to_owned()
    }
    /// Wait, without acting, until the workflow's pull request is open.
    async fn published(&self, id: &str) -> Value {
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
    fn pull_requests(&self) -> usize {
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

struct Repo(tempfile::TempDir);
impl Repo {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn path(&self) -> &Path {
        self.0.path()
    }
}
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(bare_path(self.0.path()));
    }
}

fn python() -> String {
    if cfg!(windows) { "python" } else { "python3" }.into()
}
fn check(code: &str) -> Value {
    json!({"id": "unit", "executable": python(), "args": ["-c", code], "required": true,
        "timeout_seconds": 60, "capabilities": ["python"], "cwd": "."})
}
const PASSING: &str =
    "print('running 1 tests'); print('test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured')";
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
    git(dir, &["remote", "add", "origin", REMOTE]);
    let bare = bare_path(dir);
    git(dir, &["init", "-q", "--bare", "-b", "main", &bare]);
    git(dir, &["push", "-q", &bare, "main:refs/heads/main"]);
    git(
        dir,
        &["config", &format!("url.{bare}.pushInsteadOf"), REMOTE],
    );
}
fn bare_path(dir: &Path) -> String {
    dir.parent()
        .unwrap()
        .join(format!(
            "{}-origin.git",
            dir.file_name().unwrap().to_string_lossy()
        ))
        .to_string_lossy()
        .replace('\\', "/")
}
fn snapshot(dir: &Path) -> (String, String) {
    (
        git(dir, &["rev-parse", "HEAD"]),
        git(dir, &["status", "--porcelain=v1", "--untracked-files=all"]),
    )
}

#[tokio::test]
async fn an_approved_plan_reaches_an_open_pull_request_and_a_second_workflow_queues() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    let before = snapshot(repo.path());
    let first = harness.approve_hands_off("write_in_scope").await;
    let second = harness.approve_hands_off("write_in_scope").await;
    let one = harness.published(&first).await;
    let two = harness.published(&second).await;
    assert_ne!(
        one["repositories"]["app"]["branch"],
        two["repositories"]["app"]["branch"]
    );
    assert_eq!(harness.pull_requests(), 2);
    // Only one writer held the repository: one workflow waited for the slot.
    let queued = [&first, &second].len()
        - [harness.events(&first).await, harness.events(&second).await]
            .iter()
            .filter(|events| !events.iter().any(|e| e == "workflow.queued"))
            .count();
    assert_eq!(queued, 1);
    for id in [&first, &second] {
        let events = harness.events(id).await;
        for kind in [
            "workflow.hands_off",
            "candidate.recorded",
            "candidate.validation_started",
            "candidate.review_finished",
            "publication.pr_opened",
        ] {
            assert!(events.iter().any(|e| e == kind), "{kind}: {events:?}");
        }
        assert!(!events.iter().any(|e| e == "workflow.hands_off_stopped"));
    }
    assert_eq!(snapshot(repo.path()), before);
    assert_no_merge_requests(&harness.fake);
}

#[tokio::test]
async fn a_restart_preserves_hands_off_while_implementation_is_queued() {
    let mut harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    let blocker = harness.approve_hands_off("write_hold_4").await;
    harness.wait_for_event(&blocker, "attempt.started").await;
    let id = harness.approve_hands_off("write_in_scope").await;
    harness.wait_for_event(&id, "workflow.queued").await;

    harness.restart().await;
    let record = harness.published(&id).await;
    assert_eq!(record["publication_state"], "pr_open");
    let events = harness.events(&id).await;
    assert!(events.iter().any(|e| e == "workflow.hands_off_resumed"));
    assert!(!events.iter().any(|e| e == "workflow.hands_off_stopped"));
    assert_eq!(
        harness.payloads(&id, "publication.requested").await.len(),
        1
    );
    assert_no_merge_requests(&harness.fake);
}

async fn queued_publication(restart: bool) {
    let mut harness = Harness::new().await;
    let repo = Repo::new();
    let slow = format!("import time; time.sleep(1); {PASSING}");
    harness.register(repo.path(), vec![check(&slow)]).await;
    let id = harness.approve_hands_off("write_in_scope").await;
    harness.wait_for_event(&id, "candidate.recorded").await;
    let blocker = harness.approve_hands_off("write_hold_4").await;
    harness.wait_for_event(&blocker, "attempt.started").await;
    harness.wait_for_event(&id, "publication.pending").await;
    let pending = harness.payloads(&id, "publication.pending").await;
    assert_eq!(pending.len(), 1);
    assert!(pending[0]["reason"]
        .as_str()
        .unwrap()
        .contains("active writer"));
    let hash = pending[0]["candidate_hash"].clone();
    let (status, body) = harness
        .request("GET", &format!("/api/v1/runs/{id}/publication"), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["error"]
        .as_str()
        .unwrap()
        .contains("not published yet"));
    tokio::time::sleep(Duration::from_millis(650)).await;
    assert_eq!(harness.payloads(&id, "publication.pending").await.len(), 1);
    assert!(!harness
        .events(&id)
        .await
        .iter()
        .any(|e| e == "workflow.hands_off_stopped"));
    if restart {
        harness.restart().await;
    }
    let record = harness.published(&id).await;
    assert_eq!(record["candidate_hash"], hash);
    assert_eq!(harness.payloads(&id, "publication.pending").await.len(), 1);
    assert_eq!(
        harness.payloads(&id, "publication.requested").await.len(),
        1
    );
    let (_, candidate) = harness
        .request("GET", &format!("/api/v1/runs/{id}/candidate"), None)
        .await;
    let commit = candidate["evidence"]["candidate"]["repository_commits"]["app"]
        .as_str()
        .unwrap();
    let branch = record["repositories"]["app"]["branch"].as_str().unwrap();
    assert_eq!(
        git(
            repo.path(),
            &["--git-dir", &bare_path(repo.path()), "rev-parse", branch]
        ),
        commit
    );
    assert_no_merge_requests(&harness.fake);
}

#[tokio::test]
async fn reviewed_publication_waits_for_the_writer_without_another_command() {
    queued_publication(false).await;
}

#[tokio::test]
async fn reviewed_pending_publication_resumes_after_restart() {
    queued_publication(true).await;
}

#[tokio::test]
async fn a_restart_during_validation_resumes_it_and_still_publishes() {
    let mut harness = Harness::new().await;
    let repo = Repo::new();
    let slow = format!("import time; time.sleep(3); {PASSING}");
    harness.register(repo.path(), vec![check(&slow)]).await;
    let id = harness.approve_hands_off("write_in_scope").await;
    harness
        .wait_for_event(&id, "candidate.validation_started")
        .await;
    harness.restart().await;
    let record = harness.published(&id).await;
    assert_eq!(record["publication_state"], "pr_open");
    let events = harness.events(&id).await;
    assert!(
        events.iter().any(|e| e == "workflow.hands_off_resumed"),
        "{events:?}"
    );
    assert!(
        events.iter().any(|e| e == "run.interrupted"
            || e == "candidate.interrupted"
            || e == "candidate.stage_failed"),
        "{events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| *e == "candidate.validation_started")
            .count(),
        2,
        "{events:?}"
    );
    assert_eq!(harness.pull_requests(), 1);
    assert_no_merge_requests(&harness.fake);
}

#[tokio::test]
async fn a_failing_candidate_is_repaired_after_the_developer_head_moved() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    let regression = String::from("from pathlib import Path; import sys, time; bad = 'seeded regression' in Path('src/main.py').read_text(); time.sleep(1 if bad else 0); print('running 1 tests'); print('test result: ' + ('FAILED. 0 passed; 1 failed' if bad else 'ok. 1 passed; 0 failed; 0 ignored; 0 measured')); sys.exit(1 if bad else 0)");
    harness
        .register(repo.path(), vec![check(&regression)])
        .await;
    let id = harness.approve_hands_off("repair_in_scope").await;
    harness.wait_for_event(&id, "candidate.recorded").await;
    // The developer commits unrelated work on main while the candidate is checked.
    fs::write(
        repo.path().join("README.md"),
        "fixture, edited by the developer\n",
    )
    .unwrap();
    git(
        repo.path(),
        &["commit", "-q", "-am", "unrelated developer work"],
    );
    let moved = snapshot(repo.path());
    let record = harness.published(&id).await;
    assert_eq!(record["publication_state"], "pr_open");
    let events = harness.events(&id).await;
    assert!(
        events.iter().any(|e| e == "candidate.repair_started"),
        "{events:?}"
    );
    let (_, candidate) = harness
        .request("GET", &format!("/api/v1/runs/{id}/candidate"), None)
        .await;
    assert_eq!(
        candidate["evidence"]["candidate"]["revision"], 2,
        "{candidate}"
    );
    // The developer's checkout is exactly as they left it.
    assert_eq!(snapshot(repo.path()), moved);
    assert_eq!(harness.pull_requests(), 1);
    assert_no_merge_requests(&harness.fake);
}

/// A check that fails while `src/main.py` holds the seeded regression.
const REGRESSION: &str = "from pathlib import Path; import sys, time; bad = 'seeded regression' in Path('src/main.py').read_text(); time.sleep(1 if bad else 0); print('running 1 tests'); print('test result: ' + ('FAILED. 0 passed; 1 failed' if bad else 'ok. 1 passed; 0 failed; 0 ignored; 0 measured')); sys.exit(1 if bad else 0)";

impl Harness {
    async fn payloads(&self, id: &str, kind: &str) -> Vec<Value> {
        self.request("GET", &format!("/api/v1/runs/{id}/events"), None)
            .await
            .1
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|e| e["type"] == kind)
            .map(|e| e["payload"].clone())
            .collect()
    }
}

#[tokio::test]
async fn a_waiting_repair_takes_the_writer_slot_before_any_new_first_implementation() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(REGRESSION)]).await;
    // A's candidate fails its check; while it is validated, B's writer takes
    // the repository slot and holds it, so A's repair finds the slot busy.
    let a = harness.approve_hands_off("repair_in_scope").await;
    harness.wait_for_event(&a, "candidate.recorded").await;
    let b = harness.approve_hands_off("write_hold_4").await;
    harness.wait_for_event(&b, "attempt.started").await;
    // The repair waits for the slot (queued once) instead of pausing.
    harness.wait_for_event(&a, "workflow.queued").await;
    assert!(
        !harness
            .events(&a)
            .await
            .iter()
            .any(|e| e == "workflow.hands_off_stopped"),
        "{}",
        harness.run(&a).await
    );
    assert_ne!(harness.run(&a).await["state"], "paused");
    // A new plan approved while the repair waits does not start ahead of it.
    let c = harness.approve_hands_off("write_in_scope").await;
    harness.wait_for_event(&a, "candidate.repair_started").await;
    assert!(
        !harness
            .events(&c)
            .await
            .iter()
            .any(|e| e == "candidate.recorded"),
        "a first implementation took the slot before the waiting repair"
    );
    for id in [&a, &b, &c] {
        harness.published(id).await;
        let events = harness.events(id).await;
        assert!(
            !events.iter().any(|e| e == "workflow.hands_off_stopped"),
            "{events:?}"
        );
    }
    assert_eq!(harness.payloads(&a, "workflow.queued").await.len(), 1);
    assert_eq!(harness.pull_requests(), 3);
    assert_no_merge_requests(&harness.fake);
}

/// luuna-eef8: a workflow whose ticket is in the pipeline lane (label
/// `pipeline`) takes the repository writer slot before feature workflows that
/// were approved earlier and already wait for it.
#[tokio::test]
async fn a_pipeline_workflow_approved_last_implements_before_waiting_features() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    // Room for every waiting workflow to be approved, not deferred.
    harness
        .register_with(
            repo.path(),
            vec![check(PASSING)],
            json!({"max_approved_unstarted": 4}),
        )
        .await;
    let blocker = harness.approve_hands_off("write_hold_3").await;
    harness.wait_for_event(&blocker, "attempt.started").await;
    let mut features = Vec::new();
    for _ in 0..3 {
        let id = harness.approve_hands_off("write_in_scope").await;
        harness.wait_for_event(&id, "workflow.queued").await;
        features.push(id);
    }
    let pipeline = harness
        .approve_labelled(
            "write_hold_1",
            json!({"max_attempts": 2}),
            None,
            &["pipeline"],
        )
        .await;
    harness.wait_for_event(&pipeline, "workflow.queued").await;
    harness.wait_for_event(&pipeline, "attempt.started").await;
    for id in &features {
        assert!(
            harness.payloads(id, "attempt.started").await.is_empty(),
            "feature {id} took the writer slot before the pipeline workflow"
        );
    }
    for id in features.iter().chain([&blocker, &pipeline]) {
        harness.published(id).await;
    }
    assert_eq!(harness.pull_requests(), 5);
    assert_no_merge_requests(&harness.fake);
}

#[tokio::test]
async fn a_queued_automatic_repair_survives_restart_without_another_approval() {
    let mut harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(REGRESSION)]).await;
    let id = harness.approve_hands_off("repair_in_scope").await;
    harness.wait_for_event(&id, "candidate.recorded").await;
    let blocker = harness.approve_hands_off("write_hold_4").await;
    harness.wait_for_event(&blocker, "attempt.started").await;
    harness.wait_for_event(&id, "workflow.queued").await;
    let queued = harness.payloads(&id, "workflow.queued").await;
    let intent = harness
        .payloads(&id, "candidate.automatic_repair_pending")
        .await;
    assert_eq!(queued.len(), 1);
    assert_eq!(intent.len(), 1);
    assert_eq!(intent[0]["provider"], "test");
    assert_eq!(intent[0]["model"], "synthetic");
    assert_eq!(queued[0]["candidate_hash"], intent[0]["candidate_hash"]);
    assert_eq!(harness.payloads(&id, "attempt.started").await.len(), 1);
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert_eq!(harness.payloads(&id, "workflow.queued").await.len(), 1);
    harness.restart().await;
    harness.published(&id).await;
    assert_eq!(harness.payloads(&id, "workflow.queued").await.len(), 1);
    assert_eq!(
        harness
            .payloads(&id, "candidate.repair_started")
            .await
            .len(),
        1
    );
    assert_eq!(harness.payloads(&id, "attempt.started").await.len(), 2);
    let events = harness.events(&id).await;
    assert!(events
        .iter()
        .any(|kind| kind == "workflow.hands_off_resumed"));
    assert!(!events.iter().any(|kind| kind == "candidate.stage_failed"));
    assert!(!events
        .iter()
        .any(|kind| kind == "workflow.hands_off_stopped"));
    assert_no_merge_requests(&harness.fake);
}

#[tokio::test]
async fn cancelling_a_queued_automatic_repair_prevents_a_later_writer() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(REGRESSION)]).await;
    let id = harness.approve_hands_off("repair_in_scope").await;
    harness.wait_for_event(&id, "candidate.recorded").await;
    let blocker = harness.approve_hands_off("write_hold_4").await;
    harness.wait_for_event(&blocker, "attempt.started").await;
    harness.wait_for_event(&id, "workflow.queued").await;
    let (status, result) = harness
        .request("POST", &format!("/api/v1/runs/{id}/cancel"), None)
        .await;
    // The validation worker still owns the queued repair, so cancellation is
    // asynchronous: the route acknowledges it before the worker settles.
    assert_eq!(status, StatusCode::ACCEPTED, "{result}");
    harness.published(&blocker).await;
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert_eq!(harness.run(&id).await["state"], "cancelled");
    assert!(harness
        .payloads(&id, "candidate.repair_started")
        .await
        .is_empty());
    assert_eq!(harness.payloads(&id, "attempt.started").await.len(), 1);
    // A later implementation is not held by the cancelled repair's priority.
    let later = harness.approve_hands_off("write_in_scope").await;
    harness.published(&later).await;
}

#[tokio::test]
async fn a_candidate_failing_a_cheap_check_reports_without_running_the_full_suite() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    // Listed first, but a full workspace suite always runs last; it leaves a
    // marker so a run on the failing candidate would be visible.
    let mut full = check(&format!(
        "from pathlib import Path; Path('full-suite-ran').write_text('x'); {PASSING}"
    ));
    full["id"] = json!("test-workspace");
    full["args"]
        .as_array_mut()
        .unwrap()
        .push(json!("--workspace"));
    let mut cheap = check(REGRESSION);
    cheap["id"] = json!("fmt");
    harness.register(repo.path(), vec![full, cheap]).await;
    let id = harness.approve_hands_off("repair_in_scope").await;
    harness
        .wait_for_event(&id, "candidate.checks_skipped")
        .await;
    let skipped = harness.payloads(&id, "candidate.checks_skipped").await;
    assert_eq!(
        skipped[0]["not_run"][0]["recipe_id"], "test-workspace",
        "{skipped:?}"
    );
    assert_eq!(skipped[0]["not_run"][0]["status"], "not_run");
    // The failure is still repaired and the repaired candidate runs every check.
    harness.published(&id).await;
    let (_, candidate) = harness
        .request("GET", &format!("/api/v1/runs/{id}/candidate"), None)
        .await;
    let results = candidate["evidence"]["results"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(results.len(), 2, "{candidate}");
    assert!(
        results.iter().all(|r| r["status"] == "passed"),
        "{candidate}"
    );
    assert_no_merge_requests(&harness.fake);
}

impl Harness {
    async fn candidate(&self, id: &str) -> Value {
        self.request("GET", &format!("/api/v1/runs/{id}/candidate"), None)
            .await
            .1
    }
}

/// luuna-6bc5: once hands-off driving stopped, a person's `lu run repair`
/// recorded a candidate that sat at `validating` forever, and nothing handed
/// the workflow back. The repaired candidate is now validated without another
/// call, and `POST …/hands-off` resumes driving under the existing approval.
#[tokio::test]
async fn a_repair_after_hands_off_stopped_is_validated_and_hands_off_resumes() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(REGRESSION)]).await;
    let id = harness
        .approve_hands_off_with("repair_after_release", json!({"max_attempts": 4}), None)
        .await;
    // The automatic repair writes outside its scope, so driving stops.
    harness
        .wait_for_event(&id, "workflow.hands_off_stopped")
        .await;
    let stopped = harness.candidate(&id).await;
    assert_eq!(stopped["repair_allowed"], true, "{stopped}");
    let hash = stopped["evidence"]["candidate"]["hash"].clone();
    // Resuming is refused until there is something to drive.
    let (status, refused) = harness
        .request(
            "POST",
            &format!("/api/v1/runs/{id}/hands-off"),
            Some(json!({"by": "developer"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    // The person's one fix.
    fs::write(harness.root.join("worktrees").join(&id).join("RELEASE"), "").unwrap();
    let (status, repair) = harness
        .request(
            "POST",
            &format!("/api/v1/runs/{id}/repair"),
            Some(json!({"candidate_hash": hash, "provider": "test", "model": "synthetic"})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{repair}");
    // No client calls validate: the repaired candidate is checked and reviewed.
    let mut reviewed = Value::Null;
    for _ in 0..2400 {
        reviewed = harness.candidate(&id).await;
        if reviewed["evidence"]["status"] == "reviewed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        reviewed["evidence"]["status"],
        "reviewed",
        "{reviewed} {:?}",
        harness.events(&id).await
    );
    assert_eq!(
        reviewed["evidence"]["candidate"]["revision"], 2,
        "{reviewed}"
    );
    assert_eq!(
        harness
            .payloads(&id, "workflow.validation_started")
            .await
            .len(),
        1
    );
    // Hands-off stays stopped until a person resumes it: nothing is published.
    assert_eq!(harness.pull_requests(), 0);
    let (status, resumed) = harness
        .request(
            "POST",
            &format!("/api/v1/runs/{id}/hands-off"),
            Some(json!({"by": "developer"})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{resumed}");
    let record = loop_until_published(&harness, &id).await;
    assert_eq!(record["publication_state"], "pr_open");
    let resumed = harness.payloads(&id, "workflow.hands_off_resumed").await;
    assert_eq!(resumed.last().unwrap()["by"], "developer", "{resumed:?}");
    // A second resume while driving is refused.
    let (status, _) = harness
        .request(
            "POST",
            &format!("/api/v1/runs/{id}/hands-off"),
            Some(json!({"by": "developer"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(harness.pull_requests(), 1);
    assert_no_merge_requests(&harness.fake);
}

/// A slower `REGRESSION`, so a person can resume hands-off while the
/// candidate's check is still running.
const SLOW_REGRESSION: &str = "from pathlib import Path; import sys, time; bad = 'seeded regression' in Path('src/main.py').read_text(); time.sleep(3 if bad else 0); print('running 1 tests'); print('test result: ' + ('FAILED. 0 passed; 1 failed' if bad else 'ok. 1 passed; 0 failed; 0 ignored; 0 measured')); sys.exit(1 if bad else 0)";

#[tokio::test]
async fn resuming_hands_off_during_the_validation_after_a_stop_hands_its_repair_to_the_runtime() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness
        .register(repo.path(), vec![check(SLOW_REGRESSION)])
        .await;
    let id = harness
        .approve_hands_off_with("repair_after_release", json!({"max_attempts": 4}), Some(3))
        .await;
    harness
        .wait_for_event(&id, "workflow.hands_off_stopped")
        .await;
    let hash = harness.candidate(&id).await["evidence"]["candidate"]["hash"].clone();
    // The person's repair misses the regression; the automatic one fixes it.
    fs::write(
        harness.root.join("worktrees").join(&id).join("RELEASE"),
        "once",
    )
    .unwrap();
    let (status, repair) = harness
        .request(
            "POST",
            &format!("/api/v1/runs/{id}/repair"),
            Some(json!({"candidate_hash": hash, "provider": "test", "model": "synthetic"})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{repair}");
    // Resume while the runtime's validation of that repair is still running.
    harness
        .wait_for_event(&id, "workflow.validation_started")
        .await;
    let (status, resumed) = harness
        .request(
            "POST",
            &format!("/api/v1/runs/{id}/hands-off"),
            Some(json!({"by": "developer"})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{resumed}");
    let record = loop_until_published(&harness, &id).await;
    assert_eq!(record["publication_state"], "pr_open");
    let events = harness.events(&id).await;
    assert!(
        !events
            .iter()
            .skip_while(|e| *e != "workflow.hands_off_resumed")
            .any(|e| e == "workflow.hands_off_stopped"),
        "{events:?}"
    );
    let candidate = harness.candidate(&id).await;
    assert_eq!(
        candidate["evidence"]["candidate"]["revision"], 3,
        "{candidate}"
    );
    assert_eq!(harness.pull_requests(), 1);
    assert_no_merge_requests(&harness.fake);
}

async fn loop_until_published(harness: &Harness, id: &str) -> Value {
    for _ in 0..2400 {
        let (status, record) = harness
            .request("GET", &format!("/api/v1/runs/{id}/publication"), None)
            .await;
        if status == StatusCode::OK && record["publication_state"] == "pr_open" {
            return record;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!(
        "never published: {} {:?}",
        harness.run(id).await,
        harness.events(id).await
    );
}

#[tokio::test]
async fn a_restart_during_the_validation_after_a_stop_validates_the_repair_again() {
    let mut harness = Harness::new().await;
    let repo = Repo::new();
    harness
        .register(repo.path(), vec![check(SLOW_REGRESSION)])
        .await;
    let id = harness
        .approve_hands_off_with("repair_after_release", json!({"max_attempts": 4}), Some(3))
        .await;
    harness
        .wait_for_event(&id, "workflow.hands_off_stopped")
        .await;
    let hash = harness.candidate(&id).await["evidence"]["candidate"]["hash"].clone();
    // The person's repair still fails its (slow) check.
    fs::write(
        harness.root.join("worktrees").join(&id).join("RELEASE"),
        "once",
    )
    .unwrap();
    let (status, repair) = harness
        .request(
            "POST",
            &format!("/api/v1/runs/{id}/repair"),
            Some(json!({"candidate_hash": hash, "provider": "test", "model": "synthetic"})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{repair}");
    harness
        .wait_for_event(&id, "workflow.validation_started")
        .await;
    harness.restart().await;
    // The runtime validates the interrupted candidate again, without
    // automatic repair or publication: hands-off stays stopped.
    let mut failed = Value::Null;
    for _ in 0..2400 {
        failed = harness.candidate(&id).await;
        if failed["evidence"]["status"] == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(failed["evidence"]["status"], "failed", "{failed}");
    assert_eq!(failed["evidence"]["candidate"]["revision"], 2, "{failed}");
    assert_eq!(
        harness
            .payloads(&id, "workflow.validation_started")
            .await
            .len(),
        2
    );
    let events = harness.events(&id).await;
    assert!(
        !events.iter().any(|e| e == "workflow.hands_off_resumed"),
        "{events:?}"
    );
    assert_eq!(harness.pull_requests(), 0);
}

/// luuna-a2a7: the REGRESSION check, except that a run in the developer
/// checkout itself (a baseline, never a candidate worktree) waits while the
/// `hold` file exists and then fails while the `fail` file exists.
fn baseline_hold_check(repo: &Path, hold: &Path, fail: &Path) -> Value {
    let code = format!(
        "import os, sys, time; a = sys.argv; c = os.path.realpath(os.getcwd()) == os.path.realpath(a[1]); [time.sleep(0.05) for _ in iter(lambda: c and os.path.exists(a[2]), False)]; c and os.path.exists(a[3]) and (print('running 1 tests'), print('test result: FAILED. 0 passed; 1 failed'), sys.exit(1)); {REGRESSION}"
    );
    let mut recipe = check(&code);
    for path in [repo, hold, fail] {
        recipe["args"]
            .as_array_mut()
            .unwrap()
            .push(json!(path.to_string_lossy()));
    }
    recipe
}

impl Harness {
    /// Start a baseline of `app` at the checkout's HEAD while `hold` exists,
    /// so it stays running until the test removes the file.
    async fn hold_baseline(&self, hold: &Path) -> String {
        fs::write(hold, "").unwrap();
        let (status, run) = self
            .request(
                "POST",
                "/api/v1/projects/fixture/baselines",
                Some(json!({"repository_id": "app"})),
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{run}");
        run["id"].as_str().unwrap().to_owned()
    }
    async fn wait_for_run_state(&self, id: &str, state: &str) {
        for _ in 0..1200 {
            if self.run(id).await["state"] == state {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("run never reached {state}: {}", self.run(id).await);
    }
}

#[tokio::test]
async fn an_automatic_repair_waits_for_a_running_baseline_at_its_base_and_proceeds_when_it_passes()
{
    let harness = Harness::new().await;
    let repo = Repo::new();
    let hold = harness.root.join("HOLD_BASELINE");
    let fail = harness.root.join("FAIL_BASELINE");
    harness
        .register(
            repo.path(),
            vec![baseline_hold_check(repo.path(), &hold, &fail)],
        )
        .await;
    let id = harness.approve_hands_off("repair_in_scope").await;
    harness.wait_for_event(&id, "candidate.recorded").await;
    // A baseline at the same base starts while the candidate's check fails.
    let baseline = harness.hold_baseline(&hold).await;
    harness.wait_for_event(&id, "workflow.queued").await;
    let queued = harness.payloads(&id, "workflow.queued").await;
    assert!(
        queued[0]["waiting_for"]
            .as_str()
            .unwrap()
            .contains("baseline"),
        "{queued:?}"
    );
    tokio::time::sleep(Duration::from_millis(450)).await;
    let events = harness.events(&id).await;
    assert!(
        !events.iter().any(|e| e == "workflow.hands_off_stopped"),
        "{events:?}"
    );
    assert!(
        !events.iter().any(|e| e == "candidate.repair_started"),
        "the repair started before the baseline passed: {events:?}"
    );
    assert_ne!(harness.run(&id).await["state"], "paused");
    assert_eq!(harness.payloads(&id, "workflow.queued").await.len(), 1);
    // The baseline passes; the repair runs without another command.
    fs::remove_file(&hold).unwrap();
    harness.wait_for_run_state(&baseline, "completed").await;
    let record = harness.published(&id).await;
    assert_eq!(record["publication_state"], "pr_open");
    assert_eq!(
        harness
            .payloads(&id, "candidate.repair_started")
            .await
            .len(),
        1
    );
    assert_eq!(harness.payloads(&id, "workflow.queued").await.len(), 1);
    assert_no_merge_requests(&harness.fake);
}

#[tokio::test]
async fn an_automatic_repair_waiting_for_a_baseline_is_refused_when_the_baseline_fails() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    let hold = harness.root.join("HOLD_BASELINE");
    let fail = harness.root.join("FAIL_BASELINE");
    harness
        .register(
            repo.path(),
            vec![baseline_hold_check(repo.path(), &hold, &fail)],
        )
        .await;
    let id = harness.approve_hands_off("repair_in_scope").await;
    harness.wait_for_event(&id, "candidate.recorded").await;
    let baseline = harness.hold_baseline(&hold).await;
    harness.wait_for_event(&id, "workflow.queued").await;
    fs::write(&fail, "").unwrap();
    fs::remove_file(&hold).unwrap();
    harness.wait_for_run_state(&baseline, "failed").await;
    harness
        .wait_for_event(&id, "workflow.hands_off_stopped")
        .await;
    let (_, raw) = harness
        .request("GET", &format!("/api/v1/runs/{id}/events"), None)
        .await;
    assert!(raw.to_string().contains("not passed"), "{raw}");
    assert!(harness
        .payloads(&id, "candidate.repair_started")
        .await
        .is_empty());
    assert_eq!(harness.pull_requests(), 0);
}

#[tokio::test]
async fn a_baseline_running_at_a_commit_the_workflow_never_built_on_does_not_hold_back_a_repair() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    let hold = harness.root.join("HOLD_BASELINE");
    let fail = harness.root.join("FAIL_BASELINE");
    harness
        .register(
            repo.path(),
            vec![baseline_hold_check(repo.path(), &hold, &fail)],
        )
        .await;
    let id = harness.approve_hands_off("repair_in_scope").await;
    harness.wait_for_event(&id, "candidate.recorded").await;
    // The default branch moves on and a baseline of the new HEAD starts and
    // keeps running. The repair keeps the workflow's base, so that baseline
    // says nothing about it.
    fs::write(
        repo.path().join("README.md"),
        "fixture, edited by the developer\n",
    )
    .unwrap();
    git(
        repo.path(),
        &["commit", "-q", "-am", "unrelated developer work"],
    );
    let baseline = harness.hold_baseline(&hold).await;
    let record = harness.published(&id).await;
    assert_eq!(record["publication_state"], "pr_open");
    assert_eq!(harness.run(&baseline).await["state"], "running");
    assert!(harness.payloads(&id, "workflow.queued").await.is_empty());
    assert_eq!(
        harness
            .payloads(&id, "candidate.repair_started")
            .await
            .len(),
        1
    );
    fs::remove_file(&hold).unwrap();
    harness.wait_for_run_state(&baseline, "completed").await;
    assert_no_merge_requests(&harness.fake);
}

#[tokio::test]
async fn a_repair_on_an_advanced_base_waits_for_the_baseline_running_there() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    let hold = harness.root.join("HOLD_BASELINE");
    let fail = harness.root.join("FAIL_BASELINE");
    harness
        .register(
            repo.path(),
            vec![baseline_hold_check(repo.path(), &hold, &fail)],
        )
        .await;
    // The workflow waits for the writer slot while the default branch moves
    // on, so its first implementation advances its base to the new HEAD.
    let blocker = harness.approve_hands_off("write_hold_4").await;
    harness.wait_for_event(&blocker, "attempt.started").await;
    let id = harness.approve_hands_off("repair_in_scope").await;
    harness.wait_for_event(&id, "workflow.queued").await;
    fs::write(
        repo.path().join("README.md"),
        "fixture, edited by the developer\n",
    )
    .unwrap();
    git(
        repo.path(),
        &["commit", "-q", "-am", "unrelated developer work"],
    );
    harness.wait_for_event(&id, "candidate.recorded").await;
    assert!(harness
        .events(&id)
        .await
        .iter()
        .any(|e| e == "workflow.base_advanced"));
    // A baseline of that base starts while the candidate's check fails: the
    // older pass at the approved base does not admit the repair.
    let baseline = harness.hold_baseline(&hold).await;
    harness
        .wait_for_event(&id, "candidate.automatic_repair_pending")
        .await;
    tokio::time::sleep(Duration::from_millis(450)).await;
    let events = harness.events(&id).await;
    assert!(
        !events.iter().any(|e| e == "candidate.repair_started"),
        "the repair started before the baseline at its base passed: {events:?}"
    );
    assert!(
        !events.iter().any(|e| e == "workflow.hands_off_stopped"),
        "{events:?}"
    );
    let queued = harness.payloads(&id, "workflow.queued").await;
    assert!(
        queued.iter().any(|q| q["waiting_for"]
            .as_str()
            .unwrap_or_default()
            .contains("baseline")),
        "{queued:?}"
    );
    fs::remove_file(&hold).unwrap();
    harness.wait_for_run_state(&baseline, "completed").await;
    let record = harness.published(&id).await;
    assert_eq!(record["publication_state"], "pr_open");
    assert_eq!(
        harness
            .payloads(&id, "candidate.repair_started")
            .await
            .len(),
        1
    );
    harness.published(&blocker).await;
    assert_no_merge_requests(&harness.fake);
}
