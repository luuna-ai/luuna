//! The autonomy steward (ADR 0106 points 2 and 3) through the authenticated
//! API with the synthetic Pi fixture, a local bare repository standing in for
//! the GitHub remote and a fake GitHub REST server. After a person writes the
//! policy and the autonomy setting, no client call adopts, scouts, approves,
//! implements, validates or publishes: the steward and the hands-off driver
//! do. A policy refusal hands the ticket to a person, a pause stops new work
//! within one tick, and a restarted runtime resumes the steward.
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

const TOKEN: &str = "synthetic-steward-token-with-at-least-32-bytes";
const REMOTE: &str = "https://github.com/luuna-test/fixture.git";

struct Harness {
    app: Router,
    state: Option<AppState>,
    root: PathBuf,
    fake: Fake,
    api: String,
}

fn open(root: &Path, api: &str) -> Result<AppState, String> {
    // The steward ticks fast in tests; production ticks every 20 seconds.
    std::env::set_var("LUUNA_STEWARD_TICK_MS", "100");
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/pi-rpc/mock_pi.py")
        .canonicalize()
        .unwrap();
    AppState::open(RuntimeConfig {
        data_dir: root.to_path_buf(),
        pi_program: python().into(),
        pi_launcher_args: vec![script.to_string_lossy().into_owned()],
        git_program: "git".into(),
        provider: Some("test".into()),
        model: Some("synthetic".into()),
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
        let root = std::env::temp_dir().join(format!("luuna-steward-{}", uuid::Uuid::new_v4()));
        let state = open(&root, &api).unwrap();
        Self {
            app: router(state.clone()),
            state: Some(state),
            root,
            fake,
            api,
        }
    }

    async fn restart(&mut self) {
        let state = self.state.take().unwrap();
        state.shutdown().await;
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
    async fn register(&self, repo: &Path, checks: Vec<Value>) {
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
    /// Enable components, the standing policy, and one open Missions issue
    /// labelled `jev`; returns the issue id.
    async fn prepared(&self, repo: &Path, forbidden: &[&str]) -> String {
        self.prepared_with(repo, forbidden, check(PASSING), false)
            .await
    }
    /// [`Harness::prepared`] with the manifest's one required check and the
    /// policy's baseline requirement chosen by the test.
    async fn prepared_with(
        &self,
        repo: &Path,
        forbidden: &[&str],
        required: Value,
        require_passing_baseline: bool,
    ) -> String {
        self.prepared_for(
            repo,
            forbidden,
            required,
            require_passing_baseline,
            "write_in_scope",
        )
        .await
    }
    /// [`Harness::prepared_with`] whose issue names the fixture writer's and
    /// reviewer's `scenario`.
    async fn prepared_for(
        &self,
        repo: &Path,
        forbidden: &[&str],
        required: Value,
        require_passing_baseline: bool,
        scenario: &str,
    ) -> String {
        self.register(repo, vec![required]).await;
        let (status, view) = self
            .request("POST", "/api/v1/projects/fixture/components", None)
            .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        let (status, policy) = self
            .request(
                "PUT",
                "/api/v1/projects/fixture/approval-policy",
                Some(
                    json!({"expected_revision": 0, "acknowledged_by": "Dana Developer", "policy": {
                        "schema": "luuna-approval-policy/1",
                        "repositories": ["app"],
                        "allowed_paths": ["**"],
                        "forbidden_paths": forbidden,
                        "max_cost_usd": 5,
                        "max_attempts": 3,
                        "max_workers": 2,
                        "max_repairs": 2,
                        "forbid": ["dependencies", "lockfiles", "migrations", "ci", "secrets"],
                        "require_passing_baseline": require_passing_baseline,
                        "expires_at": "2099-01-01T00:00:00Z",
                    }}),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{policy}");
        // An unlabelled runtime ticket shows where the Missions store lives;
        // the steward does not pick it up.
        let (status, ticket) = self
            .request(
                "POST",
                "/api/v1/projects/fixture/tickets",
                Some(
                    json!({"idempotency_key": "locator", "title": "Not for the steward",
                    "intent": "Locate the store.", "acceptance_criteria": ["none"],
                    "repository_ids": ["app"]}),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{ticket}");
        let (status, source) = self
            .request(
                "GET",
                &format!("/api/v1/tickets/{}/source", ticket["id"].as_str().unwrap()),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{source}");
        let workspace = PathBuf::from(source["workspace"].as_str().unwrap());
        let components = luuna_components::Components::discover().expect("the component toolchain");
        let filed = components
            .call(
                "missions",
                &workspace,
                &[
                    "create".into(),
                    "--title=Greeting crashes at startup".into(),
                    "--type=bug".into(),
                    "--labels=jev".into(),
                ],
            )
            .await
            .unwrap();
        let issue = filed["id"].as_str().unwrap().to_owned();
        // The fixture writer reads its scenario from the acceptance criteria,
        // which an issue carries in Luuna's ticket envelope.
        let ticket_id = {
            use sha2::{Digest, Sha256};
            let digest = format!("{:x}", Sha256::digest(format!("fixture\n{issue}")));
            format!("ticket-adopted-{}", &digest[..32])
        };
        let envelope = json!({"luuna_ticket_schema": 1, "ticket_id": ticket_id, "project_id": "fixture",
            "intent": "Make src/main.py print the greeting.",
            "acceptance_criteria": [format!("fixture:{scenario}"), "main prints the greeting"],
            "repository_ids": ["app"]});
        components
            .call(
                "missions",
                &workspace,
                &[
                    "update".into(),
                    issue.clone(),
                    format!("--description={envelope}"),
                ],
            )
            .await
            .unwrap();
        issue
    }
    async fn autonomy(&self, setting: Value) {
        let (_, current) = self
            .request("GET", "/api/v1/projects/fixture/autonomy", None)
            .await;
        let (status, view) = self
            .request(
                "PUT",
                "/api/v1/projects/fixture/autonomy",
                Some(
                    json!({"expected_revision": current["revision"].as_u64().unwrap_or(0),
                    "acknowledged_by": "Dana Developer", "setting": setting}),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{view}");
    }
    async fn project_events(&self) -> Vec<Value> {
        let (status, page) = self
            .request("GET", "/api/v1/projects/fixture/events?after=0", None)
            .await;
        assert_eq!(status, StatusCode::OK, "{page}");
        page.as_array()
            .cloned()
            .or_else(|| page["events"].as_array().cloned())
            .unwrap_or_default()
    }
    async fn wait_project_event(&self, kind: &str) -> Value {
        for _ in 0..2400 {
            if let Some(event) = self
                .project_events()
                .await
                .into_iter()
                .find(|e| e["type"] == kind)
            {
                return event;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no {kind}: {:#?}", self.autonomy_events().await);
    }
    async fn autonomy_events(&self) -> Vec<Value> {
        self.project_events()
            .await
            .into_iter()
            .filter(|e| {
                e["type"]
                    .as_str()
                    .is_some_and(|t| t.starts_with("autonomy."))
            })
            .collect()
    }
    async fn run(&self, id: &str) -> Value {
        self.request("GET", &format!("/api/v1/runs/{id}"), None)
            .await
            .1
    }
    async fn ticket(&self, id: &str) -> Value {
        self.request("GET", &format!("/api/v1/tickets/{id}"), None)
            .await
            .1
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

fn run_setting() -> Value {
    json!({"schema": "luuna-autonomy/1", "enabled": true, "level": "run", "pick_up": ["jev"]})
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

#[tokio::test]
async fn an_open_jev_issue_becomes_a_pull_request_with_no_client_calls() {
    let mut harness = Harness::new().await;
    let repo = Repo::new();
    let issue = harness.prepared(repo.path(), &["secrets/**"]).await;
    harness.autonomy(run_setting()).await;
    // From here on the test only reads.
    let adopted = harness.wait_project_event("autonomy.adopted").await;
    assert_eq!(adopted["payload"]["issue"], issue.as_str(), "{adopted}");
    let published = harness.wait_project_event("autonomy.published").await;
    let run = published["payload"]["run"].as_str().unwrap();
    let (status, record) = harness
        .request("GET", &format!("/api/v1/runs/{run}/publication"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{record}");
    assert_eq!(record["publication_state"], "pr_open", "{record}");
    assert_eq!(harness.fake.lock().unwrap().count("POST", "/pulls"), 1);
    assert_no_merge_requests(&harness.fake);
    for kind in ["autonomy.scouting_started", "autonomy.approved"] {
        let events = harness.autonomy_events().await;
        let event = events.iter().find(|e| e["type"] == kind).unwrap();
        assert!(event["payload"]["reason"].is_string(), "{event}");
    }
    // Compare the complete project stream, which also mirrors workflow events,
    // rather than merely checking that adopt_refused disappeared.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let settled = harness.project_events().await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(harness.project_events().await, settled);

    harness.restart().await;
    // Startup lifecycle events are allowed; idle ticks after startup are not.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let settled = harness.project_events().await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(harness.project_events().await, settled);
}

#[tokio::test]
async fn bound_source_issues_are_idle_input_even_after_restart() {
    let mut harness = Harness::new().await;
    let repo = Repo::new();
    let issue = harness.prepared(repo.path(), &["secrets/**"]).await;
    let store = luuna_storage::Store::open(harness.root.join("luuna.sqlite3")).unwrap();
    let locator = store.tickets("fixture").unwrap().pop().unwrap();
    drop(store);
    let (_, source) = harness
        .request(
            "GET",
            &format!("/api/v1/tickets/{}/source", locator.id),
            None,
        )
        .await;
    let workspace = PathBuf::from(source["workspace"].as_str().unwrap());
    let components = luuna_components::Components::discover().unwrap();
    // A foreign envelope is ownership even without a marker or local ticket.
    let envelope = json!({"luuna_ticket_schema": 1, "ticket_id": "foreign-ticket",
        "project_id": "fixture", "intent": "Owned elsewhere",
        "acceptance_criteria": ["none"], "repository_ids": ["app"]});
    components
        .call(
            "missions",
            &workspace,
            &[
                "update".into(),
                issue.clone(),
                format!("--description={envelope}"),
            ],
        )
        .await
        .unwrap();
    // A reserved marker is independently sufficient, without an envelope.
    components
        .call(
            "missions",
            &workspace,
            &[
                "create".into(),
                "--title=Already owned".into(),
                "--type=bug".into(),
                format!(
                    "--labels=jev,{}other-ticket",
                    luuna_domain::RESERVED_LABEL_PREFIX
                ),
            ],
        )
        .await
        .unwrap();
    let mut setting = run_setting();
    setting["max_new_per_day"] = json!(1);
    harness.autonomy(setting).await;
    harness.wait_project_event("autonomy.steward_started").await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let settled = harness.project_events().await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(harness.project_events().await, settled);
    assert!(!settled.iter().any(|e| matches!(
        e["type"].as_str(),
        Some("autonomy.adopted" | "autonomy.adopt_refused")
    )));
    let store = luuna_storage::Store::open(harness.root.join("luuna.sqlite3")).unwrap();
    assert_eq!(store.tickets("fixture").unwrap().len(), 1);
    drop(store);
    harness.restart().await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let settled = harness.project_events().await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(harness.project_events().await, settled);

    // Bound inputs must not consume the adoption budget or hide eligible work.
    let filed = components
        .call(
            "missions",
            &workspace,
            &[
                "create".into(),
                "--title=Unbound eligible issue".into(),
                "--type=bug".into(),
                "--labels=jev".into(),
            ],
        )
        .await
        .unwrap();
    let adopted = harness.wait_project_event("autonomy.adopted").await;
    assert_eq!(adopted["payload"]["issue"], filed["id"]);
    assert!(!harness
        .project_events()
        .await
        .iter()
        .any(|e| e["type"] == "autonomy.adopt_refused"));
}

#[tokio::test]
async fn steward_plan_budgets_use_completed_baseline_durations() {
    // 600 seconds exercises the reported workload; 1200 distinguishes actual
    // baseline sizing from the one-hour fallback for missing timing evidence.
    for (minutes, expected_timeout) in [(10, 3600), (20, 5400)] {
        let harness = Harness::new().await;
        let repo = Repo::new();
        harness.prepared(repo.path(), &["secrets/**"]).await;
        // Keep the real completed baseline's identity and passing results, but
        // replace wall-clock timing deterministically rather than sleeping.
        // Autonomy is still disabled, so no scout can observe the old timing.
        let finished = format!("2026-12-06T00:{minutes:02}:00Z");
        let output = Command::new(python())
            .args([
                "-c",
                "import json, sqlite3, sys; c = sqlite3.connect(sys.argv[1]); rows = c.execute('SELECT id, payload FROM baselines').fetchall(); assert len(rows) == 1; id, payload = rows[0]; b = json.loads(payload); assert b['status'] == 'passed'; b['started_at'] = '2026-12-06T00:00:00Z'; b['finished_at'] = sys.argv[2]; c.execute('UPDATE baselines SET payload = ? WHERE id = ?', (json.dumps(b), id)); c.commit()",
            ])
            .arg(harness.root.join("luuna.sqlite3"))
            .arg(&finished)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let store = luuna_storage::Store::open(harness.root.join("luuna.sqlite3")).unwrap();
        let baseline = store.latest_baseline("fixture", "app").unwrap().unwrap();
        assert_eq!(baseline.status, luuna_domain::BaselineStatus::Passed);
        assert_eq!(baseline.finished_at.as_deref(), Some(finished.as_str()));
        drop(store);

        let mut setting = run_setting();
        // Above the standing policy's ceilings: the generated plan must be
        // clamped before hashing/approval without changing those ceilings.
        setting["plan_cost_usd"] = json!(8);
        setting["plan_attempts"] = json!(5);
        harness.autonomy(setting).await;
        let approved = harness.wait_project_event("autonomy.approved").await;
        let (status, plan) = harness
            .request(
                "GET",
                &format!(
                    "/api/v1/plans/{}",
                    approved["payload"]["plan"].as_str().unwrap()
                ),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{plan}");
        assert_eq!(plan["budgets"]["timeout_seconds"], expected_timeout);
        // Initial validation plus two repair validations, with thirty minutes
        // left for implementation and review (ADR 0106's documented default).
        assert!(expected_timeout >= minutes * 60 * 3 + 1800);
        assert_eq!(plan["budgets"]["cost_usd_micros"], 5_000_000);
        assert_eq!(plan["budgets"]["max_attempts"], 3);
    }
}

/// Build a genuinely approved, candidate-bound workflow through the storage
/// gates. Only the external writer is synthetic: its completed attempt freezes
/// a candidate, then a transport failure pauses validation without losing it.
fn paused_workflow(harness: &Harness, repo: &Path, name: &str) -> luuna_domain::PlanRevision {
    paused_workflow_in(harness, repo, name, None)
}

/// A paused workflow whose writer, when `worktree` is given, really leased and
/// released a Git worktree there holding `HEAD` as its candidate commit.
fn paused_workflow_in(
    harness: &Harness,
    repo: &Path,
    name: &str,
    worktree: Option<&Path>,
) -> luuna_domain::PlanRevision {
    use luuna_domain::{Approval, AttemptState, CandidateSet, RunState, Ticket, TicketSource};
    use std::collections::BTreeMap;

    let mut store = luuna_storage::Store::open(harness.root.join("luuna.sqlite3")).unwrap();
    let ticket = Ticket {
        schema_version: "0.1".into(),
        id: format!("{name}-ticket"),
        project_id: "fixture".into(),
        revision: 1,
        source: TicketSource::LuunaSqliteTemporary,
        title: "Stopped workflow".into(),
        intent: "Exercise stale repair cleanup.".into(),
        acceptance_criteria: vec!["The stopped candidate is preserved.".into()],
        repository_ids: vec!["app".into()],
        purpose: luuna_domain::TicketPurpose::Feature,
        ticket_type: Default::default(),
        priority: luuna_domain::DEFAULT_TICKET_PRIORITY,
        labels: vec![],
        status: Default::default(),
        created_at: "2026-12-06T00:00:00Z".into(),
        updated_at: "2026-12-06T00:00:00Z".into(),
    };
    store
        .create_ticket(&ticket, &format!("{name}-fixture"))
        .unwrap();
    let project = store.get_project("fixture").unwrap().unwrap();
    let baseline = store.latest_baseline("fixture", "app").unwrap().unwrap();
    let mut plan: luuna_domain::PlanRevision =
        serde_json::from_str(include_str!("../../../fixtures/domain/plan.valid.json")).unwrap();
    plan.id = format!("{name}-plan");
    plan.project_id = "fixture".into();
    plan.ticket_id = ticket.id.clone();
    plan.ticket_revision = ticket.revision;
    plan.manifest_hash = project.manifest_hash.unwrap();
    plan.base_commits = BTreeMap::from([("app".into(), git(repo, &["rev-parse", "HEAD"]))]);
    let plan = plan.seal().unwrap();
    let run = store
        .open_plan_workflow(&format!("{name}-workflow"), &plan)
        .unwrap();
    let approval = Approval {
        schema_version: "0.1".into(),
        id: format!("{name}-approval"),
        plan_id: plan.id.clone(),
        plan_revision: plan.revision,
        plan_hash: plan.hash.clone(),
        approved_by: "Fixture developer".into(),
        approved_at: "2026-12-06T00:00:00Z".into(),
        permissions: plan.permissions.clone(),
        approver_kind: None,
        policy_id: None,
        policy_hash: None,
        rules: vec![],
    };
    let run = store
        .approve_plan(&run.id, run.revision, &approval)
        .unwrap();
    let run = store
        .begin_implementation(&run.id, run.revision, &baseline.environment_fingerprint)
        .unwrap();
    let writer = format!("{name}-writer");
    if let Some(worktree) = worktree {
        let head = git(repo, &["rev-parse", "HEAD"]);
        fs::create_dir_all(worktree.parent().unwrap()).unwrap();
        git(
            repo,
            &[
                "worktree",
                "add",
                "--detach",
                "--quiet",
                worktree.to_str().unwrap(),
                &head,
            ],
        );
        let lease = luuna_domain::WorktreeLease {
            id: format!("{name}-lease"),
            run_id: run.id.clone(),
            project_id: "fixture".into(),
            repository_id: "app".into(),
            path: worktree.to_string_lossy().into_owned(),
            base_commit: head.clone(),
            state: luuna_domain::LeaseState::Active,
            candidate_commit: None,
            created_at: "2026-12-06T00:00:00Z".into(),
            released_at: None,
            reason: None,
        };
        store.acquire_worktree_lease(&lease).unwrap();
        store
            .release_worktree_lease(
                &lease.id,
                luuna_domain::LeaseState::Released,
                Some(&head),
                None,
            )
            .unwrap();
    }
    store
        .start_attempt(&writer, &run.id, "implement", 2, json!({}))
        .unwrap();
    store
        .finish_attempt(
            &writer,
            AttemptState::Completed,
            json!({"usage": {"elapsed_seconds": 1, "cost_usd_micros": 1}}),
        )
        .unwrap();
    let mut candidate = CandidateSet {
        schema_version: "0.1".into(),
        id: format!("{name}-candidate"),
        revision: 1,
        plan_hash: plan.hash.clone(),
        repository_commits: BTreeMap::from([("app".into(), "c".repeat(40))]),
        dependency_bindings: BTreeMap::new(),
        hash: String::new(),
    };
    candidate.hash = candidate.computed_hash().unwrap();
    store
        .record_candidate(
            &run.id,
            run.revision,
            &candidate,
            &BTreeMap::from([("app".into(), "d".repeat(40))]),
            &writer,
        )
        .unwrap();
    let run = store.get_run(&run.id).unwrap().unwrap();
    store
        .fail_candidate_stage(
            &run.id,
            run.revision,
            &candidate.hash,
            RunState::Paused,
            "validation transport stopped; repair is available",
        )
        .unwrap();
    store
        .record_project_event(
            "fixture",
            "autonomy.approved",
            json!({"ticket": ticket.id, "run": run.id, "plan": plan.id}),
        )
        .unwrap();
    plan
}

#[tokio::test]
async fn stale_paused_bindings_are_dismissed_once_and_survive_restart() {
    for changed in ["plan", "ticket", "manifest"] {
        let mut harness = Harness::new().await;
        let repo = Repo::new();
        harness.register(repo.path(), vec![check(PASSING)]).await;
        let plan = paused_workflow(&harness, repo.path(), "stale");
        let path = harness.root.join("luuna.sqlite3");
        let mut store = luuna_storage::Store::open(&path).unwrap();
        // Establish that this is repairable before changing exactly one binding.
        let candidate = store.current_candidate("stale-workflow").unwrap().unwrap();
        store
            .can_candidate_repair("stale-workflow", &candidate.candidate.hash)
            .unwrap();
        let evidence = serde_json::to_value(&candidate).unwrap();
        let before = store.get_run("stale-workflow").unwrap().unwrap();
        let history = serde_json::to_value(store.events_after(&before.id, 0).unwrap()).unwrap();
        match changed {
            "plan" => {
                let mut next = plan.clone();
                next.revision += 1;
                store.save_plan(&next.seal().unwrap()).unwrap();
            }
            "ticket" => {
                store
                    .update_ticket(
                        &plan.ticket_id,
                        1,
                        "Changed intent",
                        "Re-plan this.",
                        &["new scope".into()],
                    )
                    .unwrap();
            }
            "manifest" => {}
            _ => unreachable!(),
        }
        drop(store);
        if changed == "manifest" {
            let manifest = json!({
                "schema_version": "0.1", "id": "fixture", "name": "Changed fixture", "revision": 2,
                "repositories": [{"id": "app", "remote": REMOTE, "default_branch": "main",
                    "profiles": ["python"], "execution": "native", "checks": [check(PASSING)]}],
                "relationships": [],
                "policy": {"approval": "plan", "testing_prerequisite": true, "publish": "automatic_pr", "merge": "human",
                    "max_explorers": 1, "max_implementers": 1, "max_task_repairs": 2},
            });
            let (status, view) = harness
                .request(
                    "PUT",
                    "/api/v1/projects/fixture/manifest",
                    Some(json!({"expected_revision": 1, "manifest": manifest})),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{view}");
        }
        harness.autonomy(run_setting()).await;
        let event = harness
            .wait_project_event("autonomy.workflow_abandoned")
            .await;
        assert_eq!(event["payload"]["run"], "stale-workflow");
        let reason = event["payload"]["reason"].as_str().unwrap();
        assert!(reason.contains(changed), "{event}");
        assert!(reason.contains("re-plan before repair"), "{event}");
        for restart in [false, true] {
            if restart {
                harness.restart().await;
            }
            // Account for startup events separately, then compare every event.
            tokio::time::sleep(Duration::from_millis(600)).await;
            let settled = harness.project_events().await;
            tokio::time::sleep(Duration::from_millis(600)).await;
            assert_eq!(harness.project_events().await, settled, "{changed}");
            assert_eq!(
                settled
                    .iter()
                    .filter(|e| e["type"] == "autonomy.workflow_abandoned")
                    .count(),
                1,
                "{changed}"
            );
            assert!(!settled
                .iter()
                .any(|e| e["type"] == "autonomy.repair_resumed"));
            let store = luuna_storage::Store::open(&path).unwrap();
            let after = store.get_run(&before.id).unwrap().unwrap();
            assert_eq!(after.state, before.state);
            assert_eq!(after.revision, before.revision);
            assert_eq!(after.metadata["dismissed"]["state"], "paused");
            assert_eq!(after.metadata["dismissed"]["revision"], before.revision);
            let mut metadata = after.metadata.clone();
            metadata.as_object_mut().unwrap().remove("dismissed");
            assert_eq!(metadata, before.metadata);
            assert_eq!(
                store.get_plan(&plan.id, plan.revision).unwrap().unwrap(),
                plan
            );
            assert_eq!(
                serde_json::to_value(store.current_candidate(&before.id).unwrap().unwrap())
                    .unwrap(),
                evidence
            );
            let events = serde_json::to_value(store.events_after(&before.id, 0).unwrap()).unwrap();
            let events = events.as_array().unwrap();
            let original = history.as_array().unwrap();
            assert_eq!(&events[..original.len()], original.as_slice());
            assert_eq!(events.len(), original.len() + 1);
            assert_eq!(events.last().unwrap()["type"], "run.dismissed");
        }
    }
}

#[tokio::test]
async fn a_superseded_paused_workflow_gives_its_worktree_back() {
    // ADR 0109: a paused workflow whose plan was superseded can only be
    // planned again, so the steward's sweep removes its worktree and keeps
    // the candidate commit under refs/luuna/ in the developer's repository.
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    let worktree = harness
        .root
        .join("worktrees")
        .join("stale-workflow")
        .join("1")
        .join("app");
    let plan = paused_workflow_in(&harness, repo.path(), "stale", Some(&worktree));
    let head = git(repo.path(), &["rev-parse", "HEAD"]);
    assert!(worktree.join(".git").exists());
    let path = harness.root.join("luuna.sqlite3");
    let mut store = luuna_storage::Store::open(&path).unwrap();
    let mut next = plan.clone();
    next.revision += 1;
    store.save_plan(&next.seal().unwrap()).unwrap();
    drop(store);
    harness.autonomy(run_setting()).await;
    let mut removed = None;
    for _ in 0..2400 {
        let store = luuna_storage::Store::open(&path).unwrap();
        removed = store
            .events_after("stale-workflow", 0)
            .unwrap()
            .into_iter()
            .find(|e| e.event_type == "worktree.removed");
        if removed.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let removed = removed.expect("the superseded workflow's worktree was never removed");
    assert!(
        removed.payload["reason"]
            .as_str()
            .unwrap()
            .contains("superseded"),
        "{:?}",
        removed.payload
    );
    assert!(!worktree.exists(), "{}", worktree.display());
    assert!(!harness.root.join("worktrees/stale-workflow").exists());
    assert_eq!(
        git(
            repo.path(),
            &[
                "rev-parse",
                "refs/luuna/candidates/stale-workflow/stale-lease"
            ]
        ),
        head
    );
    assert!(!git(repo.path(), &["worktree", "list"]).contains("stale-workflow"));
    // The run itself is unchanged: still paused, its records kept.
    let store = luuna_storage::Store::open(&path).unwrap();
    assert_eq!(
        store.get_run("stale-workflow").unwrap().unwrap().state,
        luuna_domain::RunState::Paused
    );
    assert_eq!(store.worktree_leases("stale-workflow").unwrap().len(), 1);
}

#[tokio::test]
async fn stale_cleanup_does_not_starve_current_repairs_or_bypass_the_writer_slot() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    paused_workflow(&harness, repo.path(), "current");
    let stale = paused_workflow(&harness, repo.path(), "stale");
    paused_workflow(&harness, repo.path(), "busy");
    let path = harness.root.join("luuna.sqlite3");
    let mut store = luuna_storage::Store::open(&path).unwrap();
    let candidate = store.current_candidate("busy-workflow").unwrap().unwrap();
    let run = store.get_run("busy-workflow").unwrap().unwrap();
    let baseline = store.latest_baseline("fixture", "app").unwrap().unwrap();
    let busy = store
        .begin_candidate_repair(
            &run.id,
            run.revision,
            &candidate.candidate.hash,
            &baseline.environment_fingerprint,
        )
        .unwrap();
    let mut next = stale;
    next.revision += 1;
    store.save_plan(&next.seal().unwrap()).unwrap();
    drop(store);

    harness.autonomy(run_setting()).await;
    harness.wait_project_event("autonomy.steward_started").await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let settled = harness.project_events().await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(harness.project_events().await, settled);
    assert!(!settled.iter().any(|e| matches!(
        e["type"].as_str(),
        Some("autonomy.repair_resumed" | "autonomy.workflow_abandoned")
    )));

    // Release the synthetic writer. Dismiss its exact stopped revision so it
    // is not another contender; the newest remaining pause is the stale one.
    let mut store = luuna_storage::Store::open(&path).unwrap();
    store
        .fail_candidate_stage(
            &busy.id,
            busy.revision,
            &candidate.candidate.hash,
            luuna_domain::RunState::Paused,
            "synthetic writer released the slot",
        )
        .unwrap();
    store.dismiss_run(&busy.id).unwrap();
    drop(store);
    harness
        .wait_project_event("autonomy.workflow_abandoned")
        .await;
    let repair = harness.wait_project_event("autonomy.repair_resumed").await;
    assert_eq!(repair["payload"]["run"], "current-workflow", "{repair}");
    // There is intentionally no physical writer worktree in this storage
    // fixture. Its actionable refusal must remain a repair failure, not be
    // misclassified as stale authorization or cost the candidate its history.
    let events = harness.project_events().await;
    assert_eq!(
        events
            .iter()
            .filter(|e| e["type"] == "autonomy.workflow_abandoned")
            .count(),
        1
    );
    let store = luuna_storage::Store::open(&path).unwrap();
    let current = store.get_run("current-workflow").unwrap().unwrap();
    assert!(current.metadata["dismissed"].is_null());
    assert!(store.current_candidate(&current.id).unwrap().is_some());
}

#[tokio::test]
async fn propose_hands_the_drafted_plan_to_a_person_despite_a_passing_policy() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.prepared(repo.path(), &["secrets/**"]).await;
    let mut setting = run_setting();
    setting["level"] = json!("propose");
    harness.autonomy(setting).await;
    let event = harness.wait_project_event("autonomy.needs_human").await;
    assert_eq!(event["payload"]["labelled"], true, "{event}");
    let ticket = harness
        .ticket(event["payload"]["ticket"].as_str().unwrap())
        .await;
    let labels = ticket["labels"].as_array().unwrap();
    assert_eq!(labels.iter().filter(|l| *l == "needs-human").count(), 1);
    assert!(labels.iter().any(|l| l == "jev"), "{ticket}");
    let store = luuna_storage::Store::open(harness.root.join("luuna.sqlite3")).unwrap();
    let plan_id = event["payload"]["plan"].as_str().unwrap();
    let plan = store.latest_plan(plan_id).unwrap().unwrap();
    assert_eq!(
        Some(plan.revision),
        event["payload"]["plan_revision"].as_u64()
    );
    for run in store.runs().unwrap() {
        if run.metadata["plan_id"] == plan_id {
            assert_eq!(run.state, luuna_domain::RunState::PlanReady);
        }
    }
    assert_eq!(harness.fake.lock().unwrap().count("POST", "/pulls"), 0);
}

#[tokio::test]
async fn a_policy_refusal_labels_the_ticket_needs_human() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    // The scout proposes src; the policy forbids it.
    harness.prepared(repo.path(), &["src/**"]).await;
    harness.autonomy(run_setting()).await;
    let event = harness.wait_project_event("autonomy.needs_human").await;
    let failing = event["payload"]["failing"].as_array().unwrap();
    assert!(!failing.is_empty(), "{event}");
    assert!(failing
        .iter()
        .all(|f| f["rule"].is_string() && f["detail"].is_string()));
    let ticket = harness
        .ticket(event["payload"]["ticket"].as_str().unwrap())
        .await;
    assert!(
        ticket["labels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l == "needs-human"),
        "{ticket}"
    );
    assert_eq!(harness.fake.lock().unwrap().count("POST", "/pulls"), 0);
}

#[tokio::test]
async fn a_pause_stops_new_work_within_one_tick_and_a_restart_resumes() {
    let mut harness = Harness::new().await;
    let repo = Repo::new();
    harness.prepared(repo.path(), &["secrets/**"]).await;
    let mut paused = run_setting();
    paused["paused"] = json!(true);
    harness.autonomy(paused).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        !harness
            .autonomy_events()
            .await
            .iter()
            .any(|e| e["type"] == "autonomy.adopted"),
        "a paused setting starts nothing"
    );
    // Enabled, then paused at once: at most the tick in progress acts.
    harness.autonomy(run_setting()).await;
    harness.wait_project_event("autonomy.steward_started").await;
    let (status, view) = harness
        .request(
            "POST",
            "/api/v1/projects/fixture/autonomy/pause",
            Some(json!({"by": "Dana Developer", "reason": "test"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    harness.wait_project_event("autonomy.steward_stopped").await;
    let settled = harness.autonomy_events().await.len();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        harness.autonomy_events().await.len(),
        settled,
        "no work after the pause"
    );

    // Resume, stop the runtime, and the new runtime's steward carries on.
    let (status, view) = harness
        .request(
            "POST",
            "/api/v1/projects/fixture/autonomy/resume",
            Some(json!({"by": "Dana Developer"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    harness.restart().await;
    harness.wait_project_event("autonomy.published").await;
    let started = harness
        .autonomy_events()
        .await
        .iter()
        .filter(|e| e["type"] == "autonomy.steward_started")
        .count();
    assert!(started >= 2, "the restarted runtime started its steward");
}

#[tokio::test]
async fn a_queued_workflow_whose_paths_changed_on_main_is_scouted_again() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.prepared(repo.path(), &["secrets/**"]).await;
    // A person's own hands-off workflow holds the repository writer slot, so
    // the steward's workflow is approved but queued behind it.
    let (status, ticket) = harness
        .request(
            "POST",
            "/api/v1/projects/fixture/tickets",
            Some(
                json!({"idempotency_key": "hold", "title": "Hold the writer",
                "intent": "Hold the writer slot.",
                "acceptance_criteria": ["fixture:write_hold_9", "main prints the greeting"],
                "repository_ids": ["app"]}),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");
    let (status, opened) = harness
        .request(
            "POST",
            &format!("/api/v1/tickets/{}/plans", ticket["id"].as_str().unwrap()),
            Some(json!({
                "task": {"repository_id": "app", "paths": ["src"], "operations": ["read", "write"]},
                "budgets": {"max_attempts": 1},
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{opened}");
    let plan = &opened["plan"];
    let (status, approved) = harness
        .request(
            "POST",
            &format!("/api/v1/plans/{}/approvals", plan["id"].as_str().unwrap()),
            Some(
                json!({"plan_revision": plan["revision"], "plan_hash": plan["hash"], "approved_by": "developer",
                "hands_off": {"provider": "test", "model": "synthetic"}}),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{approved}");
    let hold = opened["run"]["id"].as_str().unwrap().to_owned();
    let run_events = |id: String| {
        let harness = &harness;
        async move {
            harness
                .request("GET", &format!("/api/v1/runs/{id}/events"), None)
                .await
                .1
                .as_array()
                .cloned()
                .unwrap_or_default()
        }
    };
    let wait_run_event = |id: String, kind: &'static str| {
        let run_events = &run_events;
        async move {
            for _ in 0..1200 {
                if run_events(id.clone())
                    .await
                    .iter()
                    .any(|e| e["type"] == kind)
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            panic!("no {kind} on {id}: {:?}", run_events(id.clone()).await);
        }
    };
    wait_run_event(hold.clone(), "attempt.started").await;

    harness.autonomy(run_setting()).await;
    let approved = harness.wait_project_event("autonomy.approved").await;
    let workflow = approved["payload"]["run"].as_str().unwrap().to_owned();
    let ticket = approved["payload"]["ticket"].as_str().unwrap().to_owned();
    wait_run_event(workflow.clone(), "workflow.queued").await;
    // The developer merges a change inside the plan's `src` while it waits.
    fs::write(repo.path().join("src/helper.py"), "VALUE = 1\n").unwrap();
    git(repo.path(), &["add", "src/helper.py"]);
    git(repo.path(), &["commit", "-q", "-m", "feat: helper"]);

    let replan = harness.wait_project_event("autonomy.replan").await;
    assert_eq!(replan["payload"]["ticket"], ticket.as_str(), "{replan}");
    assert_eq!(replan["payload"]["run"], workflow.as_str(), "{replan}");
    let reason = replan["payload"]["reason"].as_str().unwrap();
    assert!(
        reason.contains("src/helper.py") && reason.contains("plan again"),
        "{reason}"
    );
    // The stale workflow is not current work: the steward scouts the ticket
    // again, and the replan is not a failed cycle.
    for _ in 0..2400 {
        let scouted = harness
            .autonomy_events()
            .await
            .iter()
            .filter(|e| {
                e["type"] == "autonomy.scouting_started"
                    && e["payload"]["ticket"] == ticket.as_str()
            })
            .count();
        if scouted >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let events = harness.autonomy_events().await;
    assert!(
        events
            .iter()
            .filter(|e| e["type"] == "autonomy.scouting_started"
                && e["payload"]["ticket"] == ticket.as_str())
            .count()
            >= 2,
        "{events:#?}"
    );
    assert!(
        !events.iter().any(|e| e["type"] == "autonomy.cycle_failed"),
        "{events:#?}"
    );
}

/// luuna-9e7c: a merge to the default branch moves the base every new plan
/// needs a baseline at. Here the baseline at the plan's base fails, then a
/// merge fixes the default branch. The steward starts exactly one baseline at
/// the new current base, scouts the stale waiting plan again on it, and the
/// new plan is approved, with no client call.
#[tokio::test]
async fn a_merge_while_a_plan_waits_for_its_baseline_starts_one_baseline_at_the_new_base() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    // The required check fails while the gate file exists, so the test
    // decides when the default branch is "broken".
    let gate = harness.root.join("main-is-broken");
    let gated = format!(
        "import os, sys; bad = os.path.exists({gate:?}); print('running 1 tests'); print('test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured' if bad else 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured'); sys.exit(1 if bad else 0)",
        gate = gate.to_string_lossy().replace('\\', "/")
    );
    harness
        .prepared_with(repo.path(), &["secrets/**"], check(&gated), true)
        .await;
    // A merge breaks the default branch: the baseline at the new base fails.
    fs::write(&gate, "broken\n").unwrap();
    fs::write(repo.path().join("README.md"), "fixture, broken\n").unwrap();
    git(repo.path(), &["commit", "-q", "-am", "docs: break main"]);
    let broken = git(repo.path(), &["rev-parse", "HEAD"]);

    harness.autonomy(run_setting()).await;
    let started = harness
        .wait_project_event("autonomy.baseline_started")
        .await;
    assert_eq!(started["payload"]["commit"], broken.as_str(), "{started}");
    let failed_run = started["payload"]["run"].as_str().unwrap().to_owned();
    for _ in 0..1200 {
        if harness.run(&failed_run).await["state"] == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(harness.run(&failed_run).await["state"], "failed");
    // The plan now waits on a failed baseline, and says so.
    let mut waiting = None;
    for _ in 0..2400 {
        waiting = harness.autonomy_events().await.into_iter().find(|e| {
            e["type"] == "autonomy.plan_waiting"
                && e["payload"]["reason"]
                    .as_str()
                    .is_some_and(|r| r.contains("settled Failed"))
        });
        if waiting.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let waiting =
        waiting.unwrap_or_else(|| panic!("the plan never said it waits on the failed baseline"));
    let ticket = waiting["payload"]["ticket"].as_str().unwrap().to_owned();

    // The next merge fixes the default branch.
    fs::remove_file(&gate).unwrap();
    fs::write(repo.path().join("README.md"), "fixture, fixed\n").unwrap();
    git(repo.path(), &["commit", "-q", "-am", "docs: fix main"]);
    let fixed = git(repo.path(), &["rev-parse", "HEAD"]);

    let replan = harness.wait_project_event("autonomy.replan").await;
    assert_eq!(replan["payload"]["ticket"], ticket.as_str(), "{replan}");
    let reason = replan["payload"]["reason"].as_str().unwrap();
    assert!(
        reason.contains(&broken) && reason.contains(&fixed),
        "{reason}"
    );
    // The ticket is scouted on the new base and its plan is approved.
    for _ in 0..2400 {
        if harness
            .autonomy_events()
            .await
            .iter()
            .any(|e| e["type"] == "autonomy.approved" && e["payload"]["ticket"] == ticket.as_str())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let events = harness.autonomy_events().await;
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "autonomy.approved" && e["payload"]["ticket"] == ticket.as_str()),
        "{events:#?}"
    );
    // Exactly one baseline ran at each base, and none silently.
    let at = |commit: &str| {
        events
            .iter()
            .filter(|e| {
                e["type"] == "autonomy.baseline_started" && e["payload"]["commit"] == commit
            })
            .count()
    };
    assert_eq!(at(&broken), 1, "{events:#?}");
    assert_eq!(at(&fixed), 1, "{events:#?}");
    assert!(
        !events
            .iter()
            .any(|e| e["type"] == "autonomy.cycle_failed" || e["type"] == "autonomy.needs_human"),
        "{events:#?}"
    );
}

/// A required check that passes on the fixture's own `src/main.py` and fails
/// on anything the synthetic writer or its repair writer wrote.
const FAILS_ON_WRITER: &str = "import sys; ok = 'synthetic' not in open('src/main.py').read(); print('running 1 tests'); print('test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured' if ok else 'test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured'); sys.exit(0 if ok else 1)";

/// luuna-020e: a hands-off workflow that spends its budget (here its
/// repairs) without a passing candidate is not left paused for a person.
/// The steward scouts the ticket again with the spent workflow's failing
/// checks or review findings in the scouts' assignment, records why, never
/// retries the futile repair, and after `max_cycles_per_ticket` hands the
/// ticket to a person instead of scouting it again.
#[tokio::test]
async fn a_workflow_that_spent_its_budget_is_scouted_again_with_what_failed() {
    for (scenario, required, expect) in [
        ("write_in_scope", check(FAILS_ON_WRITER), "failing_checks"),
        ("review_blocking", check(PASSING), "review_findings"),
    ] {
        let harness = Harness::new().await;
        let repo = Repo::new();
        harness
            .prepared_for(repo.path(), &["secrets/**"], required, false, scenario)
            .await;
        let mut setting = run_setting();
        setting["max_cycles_per_ticket"] = json!(2);
        // Above the two cycles, so the cycle limit, not the kill switch, ends it.
        setting["failure_pause_threshold"] = json!(5);
        harness.autonomy(setting).await;

        let approved = harness.wait_project_event("autonomy.approved").await;
        let first = approved["payload"]["run"].as_str().unwrap().to_owned();
        let ticket = approved["payload"]["ticket"].as_str().unwrap().to_owned();
        let needs = harness.wait_project_event("autonomy.needs_human").await;
        assert_eq!(needs["payload"]["ticket"], ticket.as_str(), "{needs}");
        assert_eq!(
            needs["payload"]["failing"][0]["rule"], "max_cycles_per_ticket",
            "{needs}"
        );
        let events = harness.autonomy_events().await;
        let scoutings: Vec<&Value> = events
            .iter()
            .filter(|e| {
                e["type"] == "autonomy.scouting_started"
                    && e["payload"]["ticket"] == ticket.as_str()
            })
            .collect();
        assert_eq!(scoutings.len(), 2, "{scenario}: {events:#?}");
        // The second cycle names the spent workflow and why it stopped.
        let again = scoutings[1];
        assert_eq!(
            again["payload"]["previous_workflow"],
            first.as_str(),
            "{again}"
        );
        let reason = again["payload"]["reason"].as_str().unwrap();
        assert!(
            reason.contains(&first) && reason.contains("budget"),
            "{reason}"
        );
        // Its scouts were given what failed.
        let scouting = again["payload"]["scouting"].as_str().unwrap();
        let (status, view) = harness
            .request("GET", &format!("/api/v1/scouting/{scouting}"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        let prior = &view["prior_attempt"];
        assert_eq!(prior["run"], first.as_str(), "{view}");
        assert!(
            prior["reason"].as_str().unwrap().contains("re-plan"),
            "{view}"
        );
        let found = prior[expect].as_array().unwrap();
        match expect {
            "failing_checks" => assert!(
                found
                    .iter()
                    .any(|c| c["check"] == "unit" && c["status"] == "failed"),
                "{view}"
            ),
            _ => assert!(
                found
                    .iter()
                    .any(|f| f["explanation"] == "seeded issue" && f["path"] == "src/main.py"),
                "{view}"
            ),
        }
        // The spent workflow is never offered a futile repair.
        assert!(
            !events
                .iter()
                .any(|e| e["type"] == "autonomy.repair_resumed"
                    && e["payload"]["run"] == first.as_str()),
            "{scenario}: {events:#?}"
        );
        let labels = harness.ticket(&ticket).await["labels"].clone();
        assert!(
            labels
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l == "needs-human"),
            "{labels}"
        );
        assert_eq!(harness.fake.lock().unwrap().count("POST", "/pulls"), 0);
    }
}

/// luuna-2529: removing the `needs-human` label alone does nothing, because
/// the steward rebuilds a ticket's state from its events. A person hands the
/// ticket back with `POST /api/v1/tickets/{id}/autonomy/return`, which
/// removes the label and records `autonomy.returned`; the steward then scouts
/// the ticket again with a fresh cycle budget.
#[tokio::test]
async fn a_person_hands_a_needs_human_ticket_back_with_a_fresh_cycle_budget() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    // The scout proposes src; the policy forbids it, so every cycle ends
    // with the ticket handed to a person.
    harness.prepared(repo.path(), &["src/**"]).await;
    let mut setting = run_setting();
    setting["max_cycles_per_ticket"] = json!(1);
    harness.autonomy(setting).await;
    let event = harness.wait_project_event("autonomy.needs_human").await;
    let ticket = event["payload"]["ticket"].as_str().unwrap().to_owned();
    let path = format!("/api/v1/tickets/{ticket}/autonomy/return");

    // Only a named person, with a reason, can hand it back.
    for body in [
        json!({"by": "agent:steward", "reason": "try again"}),
        json!({"by": "policy:standing", "reason": "try again"}),
        json!({"by": "Dana Developer", "reason": "  "}),
    ] {
        let (status, view) = harness.request("POST", &path, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{view}");
    }
    let (status, view) = harness
        .request(
            "POST",
            "/api/v1/tickets/ticket-missing/autonomy/return",
            Some(json!({"by": "Dana Developer", "reason": "try again"})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{view}");
    // A ticket the steward never handed over has nothing to return.
    let (_, tickets) = harness
        .request("GET", "/api/v1/projects/fixture/tickets", None)
        .await;
    let tickets = tickets
        .as_array()
        .cloned()
        .or_else(|| tickets["tickets"].as_array().cloned())
        .unwrap();
    let locator = tickets
        .iter()
        .find(|t| t["title"] == "Not for the steward")
        .unwrap();
    let (status, view) = harness
        .request(
            "POST",
            &format!(
                "/api/v1/tickets/{}/autonomy/return",
                locator["id"].as_str().unwrap()
            ),
            Some(json!({"by": "Dana Developer", "reason": "try again"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{view}");

    // The steward does not scout a handed-over ticket again by itself.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let scoutings = |events: &[Value]| {
        events
            .iter()
            .filter(|e| {
                e["type"] == "autonomy.scouting_started"
                    && e["payload"]["ticket"] == ticket.as_str()
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(scoutings(&harness.autonomy_events().await).len(), 1);

    let (status, view) = harness
        .request(
            "POST",
            &path,
            Some(json!({"by": "Dana Developer", "reason": "the policy now allows src"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["ticket"], ticket.as_str(), "{view}");
    let labels = harness.ticket(&ticket).await["labels"].clone();
    assert!(
        !labels
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l == "needs-human"),
        "{labels}"
    );
    let returned = harness.wait_project_event("autonomy.returned").await;
    assert_eq!(returned["payload"]["ticket"], ticket.as_str(), "{returned}");
    assert_eq!(returned["payload"]["by"], "Dana Developer", "{returned}");
    assert_eq!(
        returned["payload"]["reason"], "the policy now allows src",
        "{returned}"
    );

    // A fresh budget: the ticket is scouted again as its first cycle, and
    // handed back to a person when the policy refuses it again.
    let mut again = Vec::new();
    for _ in 0..2400 {
        again = scoutings(&harness.autonomy_events().await);
        if again.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(again.len(), 2, "{again:#?}");
    assert_eq!(again[1]["payload"]["cycle"], 1, "{:#}", again[1]);
    for _ in 0..2400 {
        let handed = harness
            .autonomy_events()
            .await
            .into_iter()
            .filter(|e| {
                e["type"] == "autonomy.needs_human" && e["payload"]["ticket"] == ticket.as_str()
            })
            .count();
        if handed >= 2 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "the returned ticket was not handed over again: {:#?}",
        harness.autonomy_events().await
    );
}
