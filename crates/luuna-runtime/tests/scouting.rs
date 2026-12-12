//! Ticket-scoped scouting (ADR 0103) through the authenticated API with the
//! synthetic Pi fixture's scout branch: read-only scouts on slices of a
//! ticket, a plan revision opened through the ordinary plan-create path,
//! conflict when the ticket moves, cancellation and the cost budget. No
//! model is involved and the developer checkout is never written.
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use luuna_runtime::{router, AppState, RuntimeConfig};
use serde_json::{json, Value};
use std::{fs, path::Path, path::PathBuf, process::Command, time::Duration};
use tower::ServiceExt;

const TOKEN: &str = "synthetic-scouting-token-with-at-least-32-bytes";

struct Harness {
    app: Router,
    state: AppState,
    root: PathBuf,
}

impl Harness {
    fn new() -> Self {
        Self::open(false)
    }
    /// A runtime that can enable the project's Missions store (luuna-31d3).
    fn with_components() -> Self {
        Self::open(true)
    }
    fn open(components: bool) -> Self {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/pi-rpc/mock_pi.py")
            .canonicalize()
            .unwrap();
        let root =
            std::env::temp_dir().join(format!("luuna-scouting-test-{}", uuid::Uuid::new_v4()));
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
        let state = if components {
            state
        } else {
            state.without_components()
        };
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
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned())),
        )
    }
    /// A registered project with a confirmed manifest and one ticket.
    async fn ready(&self, repo: &Path) -> Value {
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
            "repositories": [{"id": "app", "remote": "https://example.invalid/fixture.git", "default_branch": "main",
                "profiles": ["python"], "execution": "native", "checks": [passing_check()]}],
            "relationships": [],
            "policy": {"approval": "plan", "testing_prerequisite": true, "publish": "automatic_pr", "merge": "human",
                "max_explorers": 2, "max_implementers": 1, "max_task_repairs": 2},
        });
        let (status, view) = self
            .request(
                "PUT",
                "/api/v1/projects/fixture/manifest",
                Some(json!({"expected_revision": 0, "manifest": manifest})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        let (status, ticket) = self
            .request(
                "POST",
                "/api/v1/projects/fixture/tickets",
                Some(json!({
                    "idempotency_key": "scout-ticket",
                    "title": "Greet the user",
                    "intent": "Make src/main.py print a greeting.",
                    "acceptance_criteria": ["main prints the greeting"],
                    "repository_ids": ["app"],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{ticket}");
        ticket
    }
    /// `ready` with the project's Missions store enabled: the ticket's
    /// store workspace and its issue id, for edits made outside Luuna.
    async fn ready_in_missions(&self, repo: &Path) -> (Value, PathBuf, String) {
        let ticket = self.ready(repo).await;
        let (status, view) = self
            .request("POST", "/api/v1/projects/fixture/components", None)
            .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        let (status, source) = self
            .request(
                "GET",
                &format!("/api/v1/tickets/{}/source", ticket["id"].as_str().unwrap()),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{source}");
        assert_eq!(source["reconciliation_required"], false, "{source}");
        (
            ticket,
            PathBuf::from(source["workspace"].as_str().unwrap()),
            source["source_id"].as_str().unwrap().to_owned(),
        )
    }
    async fn start(&self, ticket: &str, body: Value) -> (StatusCode, Value) {
        let mut body = body;
        body["provider"] = json!("test");
        body["model"] = json!("synthetic");
        self.request(
            "POST",
            &format!("/api/v1/tickets/{ticket}/scouting"),
            Some(body),
        )
        .await
    }
    async fn show(&self, id: &str) -> Value {
        let (status, view) = self
            .request("GET", &format!("/api/v1/scouting/{id}"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        view
    }
    async fn settled(&self, id: &str) -> Value {
        for _ in 0..2400 {
            let view = self.show(id).await;
            if matches!(
                view["state"].as_str(),
                Some("settled" | "failed" | "cancelled" | "conflict")
            ) && self.run(id).await["state"] != "running"
            {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("scouting did not settle: {}", self.show(id).await);
    }
    async fn run(&self, id: &str) -> Value {
        self.request("GET", &format!("/api/v1/runs/{id}"), None)
            .await
            .1
    }
    async fn events(&self, id: &str) -> Vec<Value> {
        self.request("GET", &format!("/api/v1/runs/{id}/events"), None)
            .await
            .1
            .as_array()
            .cloned()
            .unwrap_or_default()
    }
    async fn wait_for_event(&self, id: &str, kind: &str) {
        for _ in 0..1200 {
            if self.events(id).await.iter().any(|e| e["type"] == kind) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{kind} never appeared for {id}");
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.state.cancel_active();
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn python() -> String {
    if cfg!(windows) { "python" } else { "python3" }.into()
}
fn passing_check() -> Value {
    json!({"id": "unit", "executable": python(), "args": ["-c", "print('ok')"], "required": true,
        "timeout_seconds": 30, "capabilities": ["python"], "cwd": "."})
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
    fs::create_dir_all(dir.join("tests")).unwrap();
    fs::write(dir.join("README.md"), "fixture\n").unwrap();
    fs::write(dir.join("src/main.py"), "print('fixture')\n").unwrap();
    fs::write(
        dir.join("tests/test_main.py"),
        "def test_main():\n    pass\n",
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
/// Commit the scout scenarios (area to scenario) the fixture reads.
fn scenarios(dir: &Path, value: Value) {
    fs::write(dir.join("scout-fixture.json"), value.to_string()).unwrap();
    git(dir, &["add", "scout-fixture.json"]);
    git(dir, &["commit", "-q", "-m", "scenarios"]);
}
fn worktrees(dir: &Path) -> usize {
    git(dir, &["worktree", "list", "--porcelain"])
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count()
}
fn of_type<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["type"] == kind).collect()
}

#[tokio::test]
async fn manual_scouting_uses_project_plan_settings_not_scout_limits() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    let ticket = harness.ready(repo.path()).await;
    let (status, setting) = harness
        .request(
            "PUT",
            "/api/v1/projects/fixture/autonomy",
            Some(json!({
                "expected_revision": 0,
                "acknowledged_by": "Fixture Owner",
                "setting": {
                    "schema": "luuna-autonomy/1",
                    "plan_timeout_seconds": 7200,
                    "plan_cost_usd": 2,
                    "plan_attempts": 2
                }
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{setting}");
    let (status, view) = harness
        .start(
            ticket["id"].as_str().unwrap(),
            json!({"key": "project-budgets", "timeout_seconds": 120, "cost_usd": 0.5}),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{view}");
    let view = harness.settled(view["id"].as_str().unwrap()).await;
    assert_eq!(view["state"], "settled", "{view}");
    let (_, plan) = harness
        .request(
            "GET",
            &format!("/api/v1/plans/{}", view["plan_id"].as_str().unwrap()),
            None,
        )
        .await;
    assert_eq!(plan["budgets"]["timeout_seconds"], 7200);
    assert_eq!(plan["budgets"]["cost_usd_micros"], 2_000_000);
    assert_eq!(plan["budgets"]["max_attempts"], 2);
}

#[tokio::test]
async fn scouts_propose_the_next_plan_revision_with_provenance() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    let ticket = harness.ready(repo.path()).await;
    let ticket_id = ticket["id"].as_str().unwrap();
    let head = git(repo.path(), &["rev-parse", "HEAD"]);
    // This runtime has no defaults. Refusals must explain how to configure
    // them, while the explicit request below must still be able to execute.
    for body in [
        json!({"key":"missing"}),
        json!({"key":"missing-model","provider":"test"}),
        json!({"key":"missing-provider","model":"synthetic"}),
    ] {
        let (status, refusal) = harness
            .request(
                "POST",
                &format!("/api/v1/tickets/{ticket_id}/scouting"),
                Some(body),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal}");
        let message = refusal.to_string();
        for guidance in [
            "no default provider/model",
            "runtime.json",
            "LUUNA_DATA_DIR",
            "LUUNA_PI_PROVIDER",
            "LUUNA_PI_MODEL",
            "restart",
            "per request",
        ] {
            assert!(message.contains(guidance), "{message}");
        }
    }
    let (status, view) = harness.start(ticket_id, json!({"key": "first"})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{view}");
    let id = view["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("scouting-"), "{id}");
    assert_eq!(view["ticket_revision"], ticket["revision"]);
    let view = harness.settled(&id).await;
    assert_eq!(view["state"], "settled", "{view}");
    let scouts = view["scouts"].as_array().unwrap();
    assert_eq!(scouts.len(), 3, "{view}");
    assert!(
        scouts
            .iter()
            .all(|s| s["state"] == "valid"
                && s["result_hash"].as_str().unwrap().starts_with("sha256:")),
        "{view}"
    );
    assert!(view["usage"]["cost_usd"].as_f64().unwrap() > 0.0, "{view}");
    assert!(view.get("approval").is_none(), "{view}");
    // The plan revision was opened through the ordinary plan-create path.
    let plan_id = view["plan_id"].as_str().unwrap();
    let (status, plan) = harness
        .request("GET", &format!("/api/v1/plans/{plan_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["hash"], view["plan_hash"]);
    assert_eq!(plan["ticket_revision"], ticket["revision"]);
    assert_eq!(plan["budgets"]["max_attempts"], 3);
    // No standing policy or baseline timing: independent workflow defaults.
    assert_eq!(plan["budgets"]["timeout_seconds"], 3600);
    assert_eq!(plan["budgets"]["cost_usd_micros"], 1_000_000);
    let task = &plan["tasks"][0];
    assert_eq!(task["repository_id"], "app");
    assert_eq!(task["paths"], json!(["src", "tests"]));
    assert_eq!(
        task["acceptance_criteria"],
        json!(["main prints the greeting", "src/main.py still runs"])
    );
    let events = harness.events(&id).await;
    assert_eq!(of_type(&events, "scouting.started").len(), 1);
    assert_eq!(of_type(&events, "scouting.scout_finished").len(), 3);
    assert_eq!(of_type(&events, "scouting.settled").len(), 1);
    let proposed = of_type(&events, "scouting.plan_proposed");
    assert_eq!(proposed.len(), 1);
    let provenance = &proposed[0]["payload"]["provenance"];
    assert_eq!(provenance["scouting_id"], id.as_str());
    assert_eq!(provenance["result_hashes"].as_array().unwrap().len(), 3);
    assert_eq!(of_type(&events, "scout.started").len(), 3);
    // Read-only: the checkout is untouched and the worktrees are gone.
    assert_eq!(git(repo.path(), &["rev-parse", "HEAD"]), head);
    assert_eq!(git(repo.path(), &["status", "--porcelain"]), "");
    assert_eq!(worktrees(repo.path()), 1);
    // Idempotent by key: the same key returns the same run, no second plan.
    let (status, again) = harness.start(ticket_id, json!({"key": "first"})).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["id"], id.as_str());
    let (status, refused) = harness
        .start(ticket_id, json!({"key": "first", "scouts": 2}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let (_, plans) = harness
        .request("GET", &format!("/api/v1/tickets/{ticket_id}/plans"), None)
        .await;
    assert_eq!(plans.as_array().unwrap().len(), 1, "{plans}");
}

#[tokio::test]
async fn a_ticket_edit_during_scouting_is_a_conflict() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    let ticket = harness.ready(repo.path()).await;
    scenarios(repo.path(), json!({"*": "scout_hold_1.5"}));
    let ticket_id = ticket["id"].as_str().unwrap();
    let (status, view) = harness
        .start(ticket_id, json!({"key": "edit", "scouts": 1}))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{view}");
    let id = view["id"].as_str().unwrap().to_owned();
    harness.wait_for_event(&id, "scout.started").await;
    let (status, edited) = harness
        .request(
            "PUT",
            &format!("/api/v1/tickets/{ticket_id}"),
            Some(json!({"expected_revision": ticket["revision"], "intent": "Print a different greeting."})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    let view = harness.settled(&id).await;
    assert_eq!(view["state"], "conflict", "{view}");
    assert!(view.get("plan_id").is_none(), "{view}");
    assert!(view["error"].as_str().unwrap().contains("moved"), "{view}");
    let (_, plans) = harness
        .request("GET", &format!("/api/v1/tickets/{ticket_id}/plans"), None)
        .await;
    assert_eq!(plans.as_array().unwrap().len(), 0, "{plans}");
}

#[tokio::test]
async fn a_cancelled_scouting_run_stops_its_scouts() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    let ticket = harness.ready(repo.path()).await;
    scenarios(repo.path(), json!({"*": "scout_hold_30"}));
    let ticket_id = ticket["id"].as_str().unwrap();
    let (status, view) = harness
        .start(ticket_id, json!({"key": "cancel", "scouts": 2}))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{view}");
    let id = view["id"].as_str().unwrap().to_owned();
    // A second run of the same ticket waits for this one.
    let (status, busy) = harness.start(ticket_id, json!({"key": "other"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{busy}");
    harness.wait_for_event(&id, "scout.started").await;
    let (status, cancelled) = harness
        .request("POST", &format!("/api/v1/scouting/{id}/cancel"), None)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{cancelled}");
    let view = harness.settled(&id).await;
    assert_eq!(view["state"], "cancelled", "{view}");
    assert!(view.get("plan_id").is_none(), "{view}");
    assert!(
        view["scouts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["state"] == "cancelled"),
        "{view}"
    );
    assert_eq!(worktrees(repo.path()), 1);
    let (status, again) = harness
        .request("POST", &format!("/api/v1/scouting/{id}/cancel"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["state"], "cancelled");
}

#[tokio::test]
async fn a_spent_cost_budget_fails_the_run_without_a_plan() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    let ticket = harness.ready(repo.path()).await;
    let ticket_id = ticket["id"].as_str().unwrap();
    let (status, refused) = harness
        .start(ticket_id, json!({"key": "big", "cost_usd": 16.0}))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    scenarios(repo.path(), json!({"*": "scout_expensive"}));
    let (status, view) = harness
        .start(
            ticket_id,
            json!({"key": "budget", "scouts": 2, "cost_usd": 0.5}),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{view}");
    let id = view["id"].as_str().unwrap().to_owned();
    let view = harness.settled(&id).await;
    assert_eq!(view["state"], "failed", "{view}");
    assert!(
        view["error"].as_str().unwrap().contains("budget exceeded"),
        "{view}"
    );
    assert!(view.get("plan_id").is_none(), "{view}");
    assert!(
        view["scouts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["state"] == "budget_exceeded"),
        "{view}"
    );
}

#[tokio::test]
async fn an_unknown_scouting_run_is_not_found() {
    let harness = Harness::new();
    let (status, _) = harness
        .request("GET", "/api/v1/scouting/scouting-missing", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = harness
        .request(
            "POST",
            "/api/v1/tickets/missing/scouting",
            Some(json!({"key": "k", "provider": "test", "model": "synthetic"})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn only_run_offers_manually_scouted_plans_to_the_standing_policy() {
    for level in [None, Some("off"), Some("ask"), Some("propose"), Some("run")] {
        check_manual_scouting_level(level).await;
    }
}

async fn check_manual_scouting_level(level: Option<&str>) {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    let ticket = harness.ready(repo.path()).await;
    let (status, ticket) = harness
        .request(
            "PUT",
            &format!("/api/v1/tickets/{}", ticket["id"].as_str().unwrap()),
            Some(json!({"expected_revision": ticket["revision"], "labels": ["owner-context"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ticket}");
    let (status, policy) = harness
        .request(
            "PUT",
            "/api/v1/projects/fixture/approval-policy",
            Some(
                json!({"expected_revision": 0, "acknowledged_by": "Dana Developer", "policy": {
                    "schema": "luuna-approval-policy/1",
                    "repositories": ["app"],
                    "allowed_paths": ["**"],
                    "forbidden_paths": ["secrets/**"],
                    "max_cost_usd": 0.5,
                    "max_attempts": 1,
                    "max_workers": 2,
                    "max_repairs": 2,
                    "forbid": ["dependencies", "lockfiles", "migrations", "ci", "secrets"],
                    "require_passing_baseline": false,
                    "expires_at": "2099-01-01T00:00:00Z",
                }}),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{policy}");
    if let Some(level) = level {
        let (status, setting) = harness
            .request(
                "PUT",
                "/api/v1/projects/fixture/autonomy",
                Some(
                    json!({"expected_revision": 0, "acknowledged_by": "Fixture Owner",
                    "setting": {"schema": "luuna-autonomy/1", "enabled": true, "level": level}}),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{setting}");
    }
    let (status, view) = harness
        .start(
            ticket["id"].as_str().unwrap(),
            json!({"key": "policy", "scouts": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{view}");
    let view = harness.settled(view["id"].as_str().unwrap()).await;
    assert_eq!(view["state"], "settled", "{view}");
    assert!(view["plan_hash"].is_string(), "{view}");
    // Revision and provenance are carried by the proposal event, not the
    // scouting API view. Check the retained draft through the ordinary API too.
    let events = harness.events(view["id"].as_str().unwrap()).await;
    let proposed = of_type(&events, "scouting.plan_proposed");
    assert_eq!(proposed.len(), 1, "{events:?}");
    let proposal = &proposed[0]["payload"];
    assert_eq!(proposal["plan_id"], view["plan_id"]);
    assert_eq!(proposal["plan_hash"], view["plan_hash"]);
    assert!(proposal["plan_revision"].is_number(), "{proposal}");
    assert_eq!(proposal["provenance"]["scouting_id"], view["id"]);
    assert_eq!(
        proposal["provenance"]["result_hashes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (status, plan) = harness
        .request(
            "GET",
            &format!("/api/v1/plans/{}", view["plan_id"].as_str().unwrap()),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["revision"], proposal["plan_revision"]);
    assert_eq!(plan["hash"], view["plan_hash"]);
    let approval = &view["approval"];
    if level != Some("run") {
        assert!(approval.is_null(), "{view}");
        let store = luuna_storage::Store::open(harness.root.join("luuna.sqlite3")).unwrap();
        for run in store.runs().unwrap() {
            if run.metadata["plan_id"] == view["plan_id"] {
                assert_eq!(run.state, luuna_domain::RunState::PlanReady);
            }
        }
        let current = store
            .get_ticket(ticket["id"].as_str().unwrap())
            .unwrap()
            .unwrap();
        if level == Some("propose") {
            assert_eq!(
                current
                    .labels
                    .iter()
                    .filter(|l| *l == "needs-human")
                    .count(),
                1
            );
            for label in ticket["labels"].as_array().unwrap() {
                assert!(current
                    .labels
                    .iter()
                    .any(|l| Some(l.as_str()) == label.as_str()));
            }
        }
        return;
    }
    assert!(
        approval["approved_by"]
            .as_str()
            .is_some_and(|by| by.starts_with("policy:")),
        "{view}"
    );
    assert_eq!(approval["policy_hash"], policy["hash"], "{view}");
    assert_eq!(plan["budgets"]["cost_usd_micros"], 500_000);
    assert_eq!(plan["budgets"]["max_attempts"], 1);
    assert!(approval["rules"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["passed"] == true));
}

#[tokio::test]
async fn a_shutdown_fails_a_running_scouting_run_closed() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    let ticket = harness.ready(repo.path()).await;
    scenarios(repo.path(), json!({"*": "scout_hold_30"}));
    let (status, view) = harness
        .start(
            ticket["id"].as_str().unwrap(),
            json!({"key": "restart", "scouts": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{view}");
    let id = view["id"].as_str().unwrap().to_owned();
    harness.wait_for_event(&id, "scout.started").await;
    harness.state.shutdown().await;
    let view = harness.show(&id).await;
    assert_eq!(view["state"], "failed", "{view}");
    assert!(
        view["error"].as_str().unwrap().contains("interrupted"),
        "{view}"
    );
    assert!(view.get("plan_id").is_none(), "{view}");
}

/// A second ticket of the fixture project, with a Missions type and labels.
async fn categorized_ticket(harness: &Harness, key: &str, kind: &str, labels: Value) -> String {
    let (status, ticket) = harness
        .request(
            "POST",
            "/api/v1/projects/fixture/tickets",
            Some(json!({
                "idempotency_key": key,
                "title": format!("Greet the user ({key})"),
                "intent": "Make src/main.py print a greeting.",
                "acceptance_criteria": ["main prints the greeting"],
                "repository_ids": ["app"],
                "type": kind,
                "labels": labels,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");
    ticket["id"].as_str().unwrap().to_owned()
}

/// ADR 0109: the category sizes the scouting and how far scouts may widen
/// the plan's criteria.
async fn scout_category(kind: &str, labels: Value, areas: &[&str], criteria: Value) {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    harness.ready(repo.path()).await;
    let ticket_id = categorized_ticket(&harness, kind, kind, labels).await;
    let (status, view) = harness.start(&ticket_id, json!({"key": "routed"})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{view}");
    let id = view["id"].as_str().unwrap().to_owned();
    let view = harness.settled(&id).await;
    assert_eq!(view["state"], "settled", "{view}");
    let started: Vec<&str> = view["scouts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["area"].as_str().unwrap())
        .collect();
    assert_eq!(started, areas, "{view}");
    let events = harness.events(&id).await;
    let started_event = of_type(&events, "scouting.started");
    let expected_category = if kind == "task" { "chore" } else { kind };
    assert_eq!(
        started_event[0]["payload"]["category"], expected_category,
        "{events:?}"
    );
    let (_, plan) = harness
        .request(
            "GET",
            &format!("/api/v1/plans/{}", view["plan_id"].as_str().unwrap()),
            None,
        )
        .await;
    assert_eq!(plan["tasks"][0]["acceptance_criteria"], criteria, "{plan}");
}

#[tokio::test]
async fn a_bug_gets_two_scouts_and_a_few_added_criteria() {
    scout_category(
        "bug",
        json!(["runtime"]),
        &["code-paths", "tests-checks"],
        json!(["main prints the greeting", "src/main.py still runs"]),
    )
    .await;
}

#[tokio::test]
async fn a_chore_gets_one_scout_and_keeps_its_own_criteria() {
    scout_category(
        "task",
        json!(["chore"]),
        &["code-paths"],
        json!(["main prints the greeting"]),
    )
    .await;
}

#[tokio::test]
async fn a_no_code_ticket_is_never_scouted() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    harness.ready(repo.path()).await;
    let ticket_id = categorized_ticket(&harness, "verify", "task", json!(["no-code"])).await;
    let (status, refusal) = harness
        .start(&ticket_id, json!({"key": "nothing-to-write"}))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refusal}");
    assert!(refusal.to_string().contains("no-code"), "{refusal}");
}

/// A same-key retry replays its run even after the ticket's category moved:
/// the omitted scout count is the one that run resolved.
#[tokio::test]
async fn a_retry_replays_its_run_after_the_category_changes() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    harness.ready(repo.path()).await;
    let ticket_id = categorized_ticket(&harness, "retry", "task", json!([])).await;
    let (status, view) = harness.start(&ticket_id, json!({"key": "retry"})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{view}");
    let id = view["id"].as_str().unwrap().to_owned();
    assert_eq!(view["scouts"].as_array().unwrap().len(), 3, "{view}");
    harness.settled(&id).await;
    for change in [json!({"type": "bug"}), json!({"labels": ["no-code"]})] {
        let (_, ticket) = harness
            .request("GET", &format!("/api/v1/tickets/{ticket_id}"), None)
            .await;
        let mut edit = change.clone();
        edit["expected_revision"] = ticket["revision"].clone();
        let (status, edited) = harness
            .request("PUT", &format!("/api/v1/tickets/{ticket_id}"), Some(edit))
            .await;
        assert_eq!(status, StatusCode::OK, "{edited}");
        let (status, again) = harness.start(&ticket_id, json!({"key": "retry"})).await;
        assert_eq!(status, StatusCode::OK, "{change}: {again}");
        assert_eq!(again["id"], id.as_str(), "{change}");
    }
    // A different scout count is still a different request.
    let (status, refused) = harness
        .start(&ticket_id, json!({"key": "retry", "scouts": 1}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
}

/// Edit a Missions issue as a person or another tool would, outside Luuna.
async fn edit_outside(workspace: &Path, issue: &str, change: &str) {
    luuna_components::Components::discover()
        .expect("the component toolchain")
        .call(
            "missions",
            workspace,
            &["update".into(), issue.into(), change.into()],
        )
        .await
        .unwrap();
}

async fn plan_revisions(harness: &Harness, ticket: &str) -> Vec<u64> {
    let (status, plans) = harness
        .request("GET", &format!("/api/v1/tickets/{ticket}/plans"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{plans}");
    plans
        .as_array()
        .unwrap()
        .iter()
        .map(|plan| plan["ticket_revision"].as_u64().unwrap())
        .collect()
}

/// luuna-31d3: a ticket edited outside Luuna is reconciled when its scouting
/// starts, so the plan binds the edited revision instead of being refused.
#[tokio::test]
async fn an_outside_edit_is_reconciled_before_any_scout_runs() {
    let harness = Harness::with_components();
    let repo = tempfile::tempdir().unwrap();
    let (ticket, workspace, issue) = harness.ready_in_missions(repo.path()).await;
    let ticket_id = ticket["id"].as_str().unwrap();
    edit_outside(&workspace, &issue, "--title=Greet the user warmly").await;
    let (status, view) = harness
        .start(ticket_id, json!({"key": "outside", "scouts": 1}))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{view}");
    assert_eq!(view["ticket_revision"], 2, "{view}");
    let view = harness.settled(view["id"].as_str().unwrap()).await;
    assert_eq!(view["state"], "settled", "{view}");
    assert_eq!(plan_revisions(&harness, ticket_id).await, vec![2]);
    let (_, current) = harness
        .request("GET", &format!("/api/v1/tickets/{ticket_id}"), None)
        .await;
    assert_eq!(current["title"], "Greet the user warmly", "{current}");
}

/// luuna-31d3: a ticket closed outside Luuna is refused before any scout runs.
#[tokio::test]
async fn a_ticket_closed_outside_is_refused_before_any_scout_runs() {
    let harness = Harness::with_components();
    let repo = tempfile::tempdir().unwrap();
    let (ticket, workspace, issue) = harness.ready_in_missions(repo.path()).await;
    let ticket_id = ticket["id"].as_str().unwrap();
    edit_outside(&workspace, &issue, "--status=closed").await;
    let before = worktrees(repo.path());
    let (status, refusal) = harness
        .start(ticket_id, json!({"key": "closed", "scouts": 1}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refusal}");
    assert!(refusal.to_string().contains("closed"), "{refusal}");
    assert_eq!(worktrees(repo.path()), before, "no scout worktree was made");
    // The refusal kept nothing: the same key starts once the ticket reopens.
    edit_outside(&workspace, &issue, "--status=open").await;
    let (status, view) = harness
        .start(ticket_id, json!({"key": "closed", "scouts": 1}))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{view}");
    harness.settled(view["id"].as_str().unwrap()).await;
}

/// luuna-31d3: an outside edit that leaves what was scouted unchanged, made
/// while the scouts run, never wastes the finished scouting.
#[tokio::test]
async fn an_outside_status_change_during_scouting_keeps_the_plan() {
    let harness = Harness::with_components();
    let repo = tempfile::tempdir().unwrap();
    let (ticket, workspace, issue) = harness.ready_in_missions(repo.path()).await;
    scenarios(repo.path(), json!({"*": "scout_hold_1.5"}));
    let ticket_id = ticket["id"].as_str().unwrap();
    let (status, view) = harness
        .start(ticket_id, json!({"key": "during", "scouts": 1}))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{view}");
    assert_eq!(view["ticket_revision"], 1, "{view}");
    let id = view["id"].as_str().unwrap().to_owned();
    harness.wait_for_event(&id, "scout.started").await;
    edit_outside(&workspace, &issue, "--status=in_progress").await;
    let view = harness.settled(&id).await;
    assert_eq!(view["state"], "settled", "{view}");
    assert_eq!(view["ticket_revision"], 2, "{view}");
    assert_eq!(plan_revisions(&harness, ticket_id).await, vec![2]);
    let events = harness.events(&id).await;
    let rebound = of_type(&events, "scouting.ticket_rebound");
    assert_eq!(rebound.len(), 1, "{events:?}");
    assert_eq!(
        (
            rebound[0]["payload"]["from_revision"].clone(),
            rebound[0]["payload"]["to_revision"].clone()
        ),
        (json!(1), json!(2)),
        "{rebound:?}"
    );
}

/// An outside edit to what was scouted is still a conflict: the plan would
/// describe a ticket that no longer exists.
#[tokio::test]
async fn an_outside_intent_edit_during_scouting_is_a_conflict() {
    let harness = Harness::with_components();
    let repo = tempfile::tempdir().unwrap();
    let (ticket, workspace, issue) = harness.ready_in_missions(repo.path()).await;
    scenarios(repo.path(), json!({"*": "scout_hold_1.5"}));
    let ticket_id = ticket["id"].as_str().unwrap();
    let (status, view) = harness
        .start(ticket_id, json!({"key": "during", "scouts": 1}))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{view}");
    let id = view["id"].as_str().unwrap().to_owned();
    harness.wait_for_event(&id, "scout.started").await;
    edit_outside(&workspace, &issue, "--title=Greet someone else").await;
    let view = harness.settled(&id).await;
    assert_eq!(view["state"], "conflict", "{view}");
    assert!(view["error"].as_str().unwrap().contains("moved"), "{view}");
    assert!(plan_revisions(&harness, ticket_id).await.is_empty());
}
