//! Standing approval policy (ADR 0103, ADR 0105) through the authenticated
//! API with the synthetic Pi fixture, a local bare repository standing in for
//! the GitHub remote and a fake GitHub REST server. A person writes the
//! policy; the runtime approves a plan revision only when every rule passes,
//! records the approval as the policy and drives it hands-off to an open pull
//! request. Any failing rule leaves the plan for a person.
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
    state: AppState,
    root: PathBuf,
    fake: Fake,
}

impl Harness {
    async fn new() -> Self {
        let (fake, api) = start_fake_github().await;
        let root = std::env::temp_dir().join(format!("luuna-policy-{}", uuid::Uuid::new_v4()));
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/pi-rpc/mock_pi.py")
            .canonicalize()
            .unwrap();
        let state = AppState::open(RuntimeConfig {
            data_dir: root.clone(),
            pi_program: python().into(),
            pi_launcher_args: vec![script.to_string_lossy().into_owned()],
            git_program: "git".into(),
            provider: Some("test".into()),
            model: Some("synthetic".into()),
            token: TOKEN.into(),
            max_run_seconds: 10,
        })
        .unwrap()
        .with_publication(PublicationSettings {
            github_api_url: api,
            github_token: Some("synthetic-github-token".into()),
            request_timeout: Duration::from_secs(1),
            observe_timeout: Duration::from_secs(5),
            git_timeout: Duration::from_secs(60),
        });
        Self {
            app: router(state.clone()),
            state,
            root,
            fake,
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
    async fn events(&self, id: &str) -> Vec<Value> {
        self.request("GET", &format!("/api/v1/runs/{id}/events"), None)
            .await
            .1
            .as_array()
            .cloned()
            .unwrap_or_default()
    }
    /// Register the project; with `baseline`, run and wait for its baseline.
    async fn register(&self, repo: &Path, baseline: bool) {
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
                "profiles": ["python"], "execution": "native", "checks": [check(PASSING)]}],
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
        if !baseline {
            return;
        }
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
    async fn set_policy(&self, expected: u64, policy: Value) -> Value {
        let (status, view) = self
            .request(
                "PUT",
                "/api/v1/projects/fixture/approval-policy",
                Some(json!({"expected_revision": expected, "acknowledged_by": "Dana Developer", "policy": policy})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        view
    }
    /// A ticket and its plan, waiting for approval: (ticket, plan, run id).
    async fn plan(&self, paths: &[&str]) -> (Value, Value, String) {
        self.plan_for(
            paths,
            &["fixture:write_in_scope", "main prints the greeting"],
        )
        .await
    }
    /// [`Self::plan`] for a ticket with these acceptance criteria, which the
    /// plan's task takes as its own.
    async fn plan_for(&self, paths: &[&str], criteria: &[&str]) -> (Value, Value, String) {
        let (status, ticket) = self
            .request(
                "POST",
                "/api/v1/projects/fixture/tickets",
                Some(json!({
                    "idempotency_key": format!("key-{}", uuid::Uuid::new_v4()),
                    "title": "Implement the greeting",
                    "intent": "Make src/main.py print the greeting.",
                    "acceptance_criteria": criteria,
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
                    "task": {"repository_id": "app", "paths": paths, "operations": ["read", "write"]},
                    "budgets": {"max_attempts": 2},
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{opened}");
        let run = opened["run"]["id"].as_str().unwrap().to_owned();
        (ticket, opened["plan"].clone(), run)
    }
    async fn by_policy(&self, plan: &Value) -> (StatusCode, Value) {
        self.request(
            "POST",
            &format!(
                "/api/v1/plans/{}/approvals/policy",
                plan["id"].as_str().unwrap()
            ),
            Some(json!({})),
        )
        .await
    }
    async fn published(&self, id: &str) -> Value {
        for _ in 0..2400 {
            let (status, record) = self
                .request("GET", &format!("/api/v1/runs/{id}/publication"), None)
                .await;
            if status == StatusCode::OK && record["publication_state"] == "pr_open" {
                return record;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "never published: {} {:?}",
            self.run(id).await,
            self.events(id).await
        );
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.state.cancel_active();
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Every rule passes for a plan writing `src` with the default budgets.
fn passing_policy() -> Value {
    json!({
        "schema": "luuna-approval-policy/1",
        "repositories": ["app"],
        "allowed_paths": ["src/**"],
        "forbidden_paths": ["secrets/**"],
        "max_cost_usd": 5,
        "max_attempts": 3,
        "max_workers": 2,
        "max_repairs": 2,
        "forbid": ["dependencies", "lockfiles", "migrations", "ci", "secrets"],
        "require_passing_baseline": true,
        "expires_at": "2099-01-01T00:00:00Z",
    })
}

fn with(mut policy: Value, key: &str, value: Value) -> Value {
    policy[key] = value;
    policy
}

fn failing(outcome: &Value) -> Vec<String> {
    outcome["failing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn raised_plan_repairs_require_approval_and_cannot_bypass_standing_policy() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), true).await;
    harness
        .set_policy(0, with(passing_policy(), "max_attempts", json!(6)))
        .await;
    let (ticket, old, _) = harness.plan(&["src"]).await;
    let (status, opened) = harness
        .request(
            "POST",
            &format!("/api/v1/tickets/{}/plans", ticket["id"].as_str().unwrap()),
            Some(json!({
                "task": {"repository_id": "app", "paths": ["src"], "operations": ["read", "write"]},
                "budgets": {"max_attempts": 6},
                "max_task_repairs": 5,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{opened}");
    let plan = &opened["plan"];
    assert_eq!(plan["max_task_repairs"], 5);
    assert_ne!(old["hash"], plan["hash"]);
    let (status, outcome) = harness.by_policy(plan).await;
    assert_eq!(status, StatusCode::OK, "{outcome}");
    assert_eq!(outcome["approved"], false);
    assert!(failing(&outcome).contains(&"max_repairs".to_owned()));
    // No policy mutation: only explicit exact-plan human approval authorizes
    // this larger allowance. It is not an agent's standing-policy change.
    let (status, approved) = harness.request(
        "POST",
        &format!("/api/v1/plans/{}/approvals", plan["id"].as_str().unwrap()),
        Some(json!({"plan_revision": plan["revision"], "plan_hash": plan["hash"], "approved_by": "Dana Developer"})),
    ).await;
    assert_eq!(status, StatusCode::CREATED, "{approved}");
    let run_id = opened["run"]["id"].as_str().unwrap();
    let (status, candidate) = harness
        .request("GET", &format!("/api/v1/runs/{run_id}/candidate"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{candidate}");
    assert_eq!(candidate["usage"]["max_repairs"], 5);
    assert_eq!(candidate["usage"]["max_attempts"], 6);
}

#[tokio::test]
async fn exact_file_policy_and_writer_enforce_the_same_authority() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), true).await;
    harness
        .set_policy(
            0,
            with(passing_policy(), "allowed_paths", json!(["README.md"])),
        )
        .await;
    for outside in ["README.md/anything", "README.md.backup", "other.md", "."] {
        let (_, plan, _) = harness.plan(&[outside]).await;
        let (status, outcome) = harness.by_policy(&plan).await;
        assert_eq!(status, StatusCode::OK, "{outcome}");
        assert!(!outcome["approved"].as_bool().unwrap(), "{outcome}");
        assert!(failing(&outcome).contains(&"allowed_paths".to_owned()));
        assert!(outcome["approval"].is_null());
    }
    let (_, plan, _) = harness.plan(&["README.md"]).await;
    assert_eq!(plan["tasks"][0]["paths"], json!(["README.md"]));
    assert_eq!(
        plan["permissions"]["repositories"]["app"],
        json!(["README.md"])
    );
    let (status, outcome) = harness.by_policy(&plan).await;
    assert_eq!(status, StatusCode::CREATED, "{outcome}");
    assert!(outcome["approved"].as_bool().unwrap(), "{outcome}");
    let approval: luuna_domain::Approval =
        serde_json::from_value(outcome["approval"].clone()).unwrap();
    let plan: luuna_domain::PlanRevision = serde_json::from_value(plan).unwrap();
    approval.authorize(&plan).unwrap();
    assert!(approval
        .rules
        .iter()
        .any(|rule| rule.rule == "allowed_paths" && rule.passed));
    let exact_task = &plan.tasks[0];
    let mut whole_task = exact_task.clone();
    whole_task.paths = vec![".".into()];
    let mut whole_permissions = approval.permissions.clone();
    whole_permissions
        .repositories
        .insert("app".into(), vec![".".into()]);
    // Use the recorded policy permission, not a second hand-built authority.
    // Check task and repository boundaries independently, including rename/copy
    // sources. This is synthetic API evidence, not a real-provider run.
    for (task, permissions) in [
        (exact_task, &whole_permissions),
        (&whole_task, &approval.permissions),
    ] {
        let exact = luuna_domain::ChangedPath {
            path: "README.md".into(),
            status: "M".into(),
            original_path: None,
        };
        luuna_domain::check_scope(&[exact], task, permissions).unwrap();
        for status in ["A", "R", "C"] {
            for (path, original_path) in [
                ("README.md/anything", None),
                ("README.md/anything", Some("README.md")),
                ("README.md", Some("README.md/anything")),
            ] {
                let change = luuna_domain::ChangedPath {
                    path: path.into(),
                    status: status.into(),
                    original_path: original_path.map(str::to_owned),
                };
                assert!(luuna_domain::check_scope(&[change], task, permissions).is_err());
            }
        }
    }
}

#[tokio::test]
async fn capacity_deferral_is_not_a_policy_failure_and_retries_without_an_owner() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), true).await;
    harness.set_policy(0, passing_policy()).await;
    let mut admitted = Vec::new();
    // Default backlog is twice the project's one writer. Human approvals do
    // not bypass it, and these deliberately do not start implementations.
    for _ in 0..2 {
        let (_, plan, run) = harness.plan(&["src"]).await;
        let (status, response) = harness.request(
            "POST", &format!("/api/v1/plans/{}/approvals", plan["id"].as_str().unwrap()),
            Some(json!({"plan_revision": plan["revision"], "plan_hash": plan["hash"], "approved_by": "Dana Developer"})),
        ).await;
        assert_eq!(status, StatusCode::CREATED, "{response}");
        admitted.push(run);
    }
    let (_, plan, waiting) = harness.plan(&["src"]).await;
    let (status, outcome) = harness.by_policy(&plan).await;
    assert_eq!(status, StatusCode::OK, "{outcome}");
    assert_eq!(outcome["approved"], false);
    assert_eq!(outcome["deferred"], true);
    assert!(failing(&outcome).is_empty());
    assert_eq!(harness.run(&waiting).await["state"], "plan_ready");
    assert!(!harness
        .events(&waiting)
        .await
        .iter()
        .any(|event| event["type"] == "plan.approved"));
    let (status, response) = harness
        .request(
            "POST",
            &format!("/api/v1/runs/{}/cancel", admitted[0]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    harness.published(&waiting).await;
    let events = harness.events(&waiting).await;
    assert_eq!(
        events
            .iter()
            .filter(|event| event["type"] == "plan.approved")
            .count(),
        1
    );
    let hands_off = events
        .iter()
        .find(|event| event["type"] == "workflow.hands_off")
        .unwrap();
    assert_eq!(hands_off["payload"]["provider"], "test");
    assert_eq!(hands_off["payload"]["model"], "synthetic");
    assert_eq!(harness.run(&admitted[1]).await["state"], "approved");
}

#[tokio::test]
async fn a_passing_policy_approves_and_the_plan_runs_hands_off_to_a_pull_request() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), true).await;
    let view = harness.set_policy(0, passing_policy()).await;
    assert_eq!(view["revision"], 1);
    let first_hash = view["hash"].as_str().unwrap().to_owned();
    // The readable project file beside the project's other records.
    let file: Value = serde_json::from_slice(
        &fs::read(harness.root.join("projects/fixture/approval-policy.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(file["hash"], first_hash.as_str());
    assert_eq!(file["acknowledged_by"], "Dana Developer");

    let (_, plan, run) = harness.plan(&["src"]).await;
    let (status, outcome) = harness.by_policy(&plan).await;
    assert_eq!(status, StatusCode::CREATED, "{outcome}");
    let prefix = format!("policy:{}", &first_hash[7..19]);
    assert_eq!(outcome["approved"], true);
    assert_eq!(outcome["approved_by"], prefix.as_str());
    let approval = &outcome["approval"];
    assert_eq!(approval["approved_by"], prefix.as_str());
    assert_eq!(approval["approver_kind"], "policy");
    assert_eq!(approval["policy_hash"], first_hash.as_str());
    assert_eq!(approval["policy_id"], "fixture");
    assert_eq!(approval["plan_hash"], plan["hash"]);
    assert_eq!(approval["rules"].as_array().unwrap().len(), 11);
    assert!(approval["rules"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["passed"] == true));
    assert_eq!(outcome["run_id"], run.as_str());

    // A changed policy invalidates nothing already approved.
    let second = harness
        .set_policy(1, with(passing_policy(), "max_cost_usd", json!(7)))
        .await;
    let second_hash = second["hash"].as_str().unwrap().to_owned();
    assert_ne!(second_hash, first_hash);

    let record = harness.published(&run).await;
    assert_eq!(record["publication_state"], "pr_open");
    let events = harness.events(&run).await;
    let hands_off = events
        .iter()
        .find(|e| e["type"] == "workflow.hands_off")
        .expect("hands-off enabled");
    assert_eq!(hands_off["payload"]["approved_by"], prefix.as_str());
    assert_eq!(harness.fake.lock().unwrap().count("POST", "/pulls"), 1);
    assert_no_merge_requests(&harness.fake);

    // A new evaluation is judged against the new hash.
    let (_, next, _) = harness.plan(&["src"]).await;
    let (status, outcome) = harness.by_policy(&next).await;
    assert_eq!(status, StatusCode::CREATED, "{outcome}");
    assert_eq!(outcome["policy_hash"], second_hash.as_str());
    assert_eq!(outcome["policy_revision"], 2);
    assert_eq!(
        outcome["approved_by"],
        format!("policy:{}", &second_hash[7..19]).as_str()
    );
    // Approving again is refused: the workflow is no longer waiting.
    let (status, _) = harness.by_policy(&next).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn each_failing_rule_leaves_the_plan_for_a_person() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), false).await;
    let base = with(passing_policy(), "require_passing_baseline", json!(false));
    let (ticket, plan, run) = harness.plan(&["src"]).await;

    // No policy yet: the policy route does not approve.
    let (status, _) = harness.by_policy(&plan).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let cases = [
        (
            "repositories",
            with(base.clone(), "repositories", json!(["other"])),
        ),
        (
            "allowed_paths",
            with(base.clone(), "allowed_paths", json!(["docs/**"])),
        ),
        (
            "allowed_paths",
            with(base.clone(), "allowed_paths", json!(["src/*"])),
        ),
        (
            "forbidden_paths",
            with(base.clone(), "forbidden_paths", json!(["src/main.py"])),
        ),
        (
            "max_cost_usd",
            with(base.clone(), "max_cost_usd", json!(0.5)),
        ),
        ("max_attempts", with(base.clone(), "max_attempts", json!(1))),
        ("max_repairs", with(base.clone(), "max_repairs", json!(1))),
        (
            "baseline",
            with(base.clone(), "require_passing_baseline", json!(true)),
        ),
        (
            "expiry",
            with(base.clone(), "expires_at", json!("2000-01-01T00:00:00Z")),
        ),
    ];
    // A one-task plan has one worker and a policy allows at least one, so
    // max_workers fails only for a wider plan (the unit test in
    // src/approval_policy.rs); a zero maximum is refused as written.
    let (status, _) = harness
        .request(
            "PUT",
            "/api/v1/projects/fixture/approval-policy",
            Some(json!({"expected_revision": 0, "acknowledged_by": "Dana",
                "policy": with(base.clone(), "max_workers", json!(0))})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let mut revision = 0;
    for (rule, policy) in cases {
        harness.set_policy(revision, policy).await;
        revision += 1;
        let (status, outcome) = harness.by_policy(&plan).await;
        assert_eq!(status, StatusCode::OK, "{rule}: {outcome}");
        assert_eq!(outcome["approved"], false, "{rule}");
        assert_eq!(
            failing(&outcome),
            vec![rule.to_owned()],
            "{rule}: {outcome}"
        );
        assert!(outcome["approval"].is_null());
        assert_eq!(harness.run(&run).await["state"], "plan_ready", "{rule}");
    }

    // A writer path reaching a forbidden kind of change: the whole
    // repository holds pyproject.toml.
    let whole_repository = with(
        with(base.clone(), "allowed_paths", json!(["**"])),
        "forbidden_paths",
        json!([]),
    );
    harness.set_policy(revision, whole_repository).await;
    revision += 1;
    let (_, whole, _) = harness.plan(&["."]).await;
    let (_, outcome) = harness.by_policy(&whole).await;
    assert_eq!(failing(&outcome), vec!["forbid".to_owned()], "{outcome}");

    // The ticket moved past the plan's revision.
    harness.set_policy(revision, base.clone()).await;
    let (status, edited) = harness
        .request(
            "PUT",
            &format!("/api/v1/tickets/{}", ticket["id"].as_str().unwrap()),
            Some(json!({"expected_revision": ticket["revision"], "title": "Implement the new greeting"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    let (_, outcome) = harness.by_policy(&plan).await;
    assert_eq!(
        failing(&outcome),
        vec!["ticket_revision".to_owned()],
        "{outcome}"
    );
    assert_eq!(harness.run(&run).await["state"], "plan_ready");
}

/// luuna-15d2: a writer's folder holding a dependency file, or a source
/// file named `credentials`, is no forbidden change unless the plan's
/// criteria name the file.
#[tokio::test]
async fn a_folder_reaches_a_forbidden_kind_only_through_a_file_the_plan_names() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), false).await;
    fs::write(
        repo.path().join("src/requirements.txt"),
        "requests==2.31.0\n",
    )
    .unwrap();
    fs::write(
        repo.path().join("src/credentials.py"),
        "def load():\n    return None\n",
    )
    .unwrap();
    git(repo.path(), &["add", "."]);
    git(
        repo.path(),
        &["commit", "-q", "-m", "a dependency file and a module"],
    );
    harness
        .set_policy(
            0,
            with(passing_policy(), "require_passing_baseline", json!(false)),
        )
        .await;

    let (_, named, run) = harness
        .plan_for(
            &["src"],
            &[
                "fixture:write_in_scope",
                "pin requests in requirements.txt.",
            ],
        )
        .await;
    let (status, outcome) = harness.by_policy(&named).await;
    assert_eq!(status, StatusCode::OK, "{outcome}");
    assert_eq!(failing(&outcome), vec!["forbid".to_owned()], "{outcome}");
    let detail = outcome["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["rule"] == "forbid")
        .unwrap()["detail"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        detail.contains("src/requirements.txt, named in the plan's criteria"),
        "{detail}"
    );
    assert!(!detail.contains("credentials"), "{detail}");
    assert_eq!(harness.run(&run).await["state"], "plan_ready");

    let (_, plan, _) = harness.plan(&["src"]).await;
    let (status, outcome) = harness.by_policy(&plan).await;
    assert_eq!(status, StatusCode::CREATED, "{outcome}");
    assert_eq!(outcome["approved"], true, "{outcome}");
}

/// luuna-15d2: a writer may still edit any file in its folder, so a plan the
/// policy approved is held to the policy at the pre-push check.
#[tokio::test]
async fn a_policy_approved_candidate_that_edits_a_forbidden_file_is_never_pushed() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), true).await;
    harness.set_policy(0, passing_policy()).await;
    let (_, plan, run) = harness
        .plan_for(
            &["src"],
            &["fixture:write_dependency", "main prints the greeting"],
        )
        .await;
    let (status, outcome) = harness.by_policy(&plan).await;
    assert_eq!(status, StatusCode::CREATED, "{outcome}");
    assert_eq!(outcome["approved"], true, "{outcome}");
    let mut refusal = None;
    for _ in 0..2400 {
        refusal = harness
            .events(&run)
            .await
            .into_iter()
            .find(|e| e["type"] == "publication.refused" && e["payload"]["kind"] == "policy");
        if refusal.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let Some(refusal) = refusal else {
        panic!("never refused: {:?}", harness.events(&run).await);
    };
    let findings = refusal["payload"]["findings"].as_array().unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f["rule"] == "approval-policy" && f["path"] == "src/requirements.txt"),
        "{refusal}"
    );
    assert!(
        findings.iter().all(|f| f["path"] != "src/main.py"),
        "{refusal}"
    );
    assert_eq!(harness.fake.lock().unwrap().count("POST", "/pulls"), 0);
}

#[tokio::test]
async fn only_a_person_acknowledges_a_policy() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), false).await;
    for name in ["", "  ", "agent:claude", "Agent:pi", "policy:abc123"] {
        let (status, view) = harness
            .request(
                "PUT",
                "/api/v1/projects/fixture/approval-policy",
                Some(json!({"expected_revision": 0, "acknowledged_by": name, "policy": passing_policy()})),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{name}: {view}");
    }
    let (status, view) = harness
        .request("GET", "/api/v1/projects/fixture/approval-policy", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["revision"], 0);
    assert!(view["policy"].is_null());
    assert!(!harness
        .root
        .join("projects/fixture/approval-policy.json")
        .exists());

    // A stale revision and an unknown field are refused.
    harness.set_policy(0, passing_policy()).await;
    let (status, _) = harness
        .request(
            "PUT",
            "/api/v1/projects/fixture/approval-policy",
            Some(json!({"expected_revision": 0, "acknowledged_by": "Dana", "policy": passing_policy()})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = harness
        .request(
            "PUT",
            "/api/v1/projects/fixture/approval-policy",
            Some(json!({"expected_revision": 1, "acknowledged_by": "Dana",
                "policy": with(passing_policy(), "auto_merge", json!(true))})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // A person cannot sign as a policy through the ordinary approval route.
    let (_, plan, _) = harness.plan(&["src"]).await;
    let (status, _) = harness
        .request(
            "POST",
            &format!("/api/v1/plans/{}/approvals", plan["id"].as_str().unwrap()),
            Some(json!({"plan_revision": plan["revision"], "plan_hash": plan["hash"], "approved_by": "policy:000000000000"})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Clearing is a person's act too, and leaves the plan for a person.
    let view = harness
        .request(
            "PUT",
            "/api/v1/projects/fixture/approval-policy",
            Some(json!({"expected_revision": 1, "acknowledged_by": "Dana", "policy": null})),
        )
        .await
        .1;
    assert_eq!(view["revision"], 2);
    assert!(view["hash"].is_null());
    let (status, _) = harness.by_policy(&plan).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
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
