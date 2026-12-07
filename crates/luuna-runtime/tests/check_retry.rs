//! Bounded retry of a failed required check (luuna-b871): a check that fails
//! once then passes is recorded as passed with a flake, a check that fails on
//! every attempt fails as before, and a blocked check is never retried. Every
//! attempt keeps its own readable artifacts. The default limit (one retry) is
//! used; `LUUNA_CHECK_RETRIES` is not set here so parallel tests agree.
#![allow(dead_code)]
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
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/pi-rpc/mock_pi.py")
            .canonicalize()
            .unwrap();
        let root =
            std::env::temp_dir().join(format!("luuna-validation-test-{}", uuid::Uuid::new_v4()));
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
        let (status, bytes) = self.raw(method, path, body).await;
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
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

    async fn run(&self, id: &str) -> Value {
        self.request("GET", &format!("/api/v1/runs/{id}"), None)
            .await
            .1
    }

    async fn settled(&self, id: &str) -> Value {
        for _ in 0..600 {
            let run = self.run(id).await;
            if matches!(
                run["state"].as_str(),
                Some("validating" | "completed" | "failed" | "cancelled" | "interrupted")
            ) {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("run did not settle: {}", self.run(id).await);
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
        for _ in 0..600 {
            if self.events(id).await.iter().any(|e| e["type"] == kind) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{kind} never appeared for {id}");
    }

    async fn register(&self, dir: &Path, checks: Vec<Value>) {
        let (status, view) = self
            .request(
                "POST",
                "/api/v1/projects",
                Some(json!({"id":"fixture","name":"Fixture","repositories":[{"id":"app","path":dir.to_string_lossy()}]})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{view}");
        let manifest = json!({
            "schema_version": "0.1", "id": "fixture", "name": "Fixture", "revision": 1,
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
        let run = self.settled(run["id"].as_str().unwrap()).await;
        assert_eq!(run["state"], "completed", "{run}");
    }

    /// Ticket, plan and exact-hash approval: an approved workflow run.
    async fn approved(&self, scenario: &str, budgets: Value) -> String {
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
        let plan = &opened["plan"];
        let (status, approved) = self
            .request(
                "POST",
                &format!("/api/v1/plans/{}/approvals", plan["id"].as_str().unwrap()),
                Some(json!({"plan_revision": plan["revision"], "plan_hash": plan["hash"], "approved_by": "developer"})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{approved}");
        opened["run"]["id"].as_str().unwrap().to_owned()
    }

    /// An approved workflow whose writer settled with a pending candidate and whose
    /// workflow the runtime has released (the candidate view reports `active: false`),
    /// so the next action is admitted.
    async fn pending(&self, scenario: &str, budgets: Value) -> (String, Value) {
        let id = self.approved(scenario, budgets).await;
        let (status, run) = self
            .request(
                "POST",
                &format!("/api/v1/runs/{id}/implement"),
                Some(json!({"provider": "test", "model": "synthetic"})),
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{run}");
        let run = self.settled(&id).await;
        assert_eq!(
            run["state"],
            "validating",
            "run did not reach validating: run {run}; run.failed payloads {:?}; attempts {}",
            self.events(&id)
                .await
                .iter()
                .filter(|e| e["type"] == "run.failed")
                .map(|e| e["payload"].clone())
                .collect::<Vec<_>>(),
            self.request("GET", &format!("/api/v1/runs/{id}/attempts"), None)
                .await
                .1
        );
        let mut view = Value::Null;
        for _ in 0..600 {
            view = self.candidate(&id).await;
            if view["active"] == false {
                let hash = view["evidence"]["candidate"]["hash"].clone();
                return (id, hash);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("workflow {id} still active after the writer settled: {view}");
    }

    async fn candidate(&self, id: &str) -> Value {
        let (status, body) = self
            .request("GET", &format!("/api/v1/runs/{id}/candidate"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn action(&self, id: &str, action: &str, hash: &Value) -> (StatusCode, Value) {
        self.request(
            "POST",
            &format!("/api/v1/runs/{id}/{action}"),
            Some(json!({"candidate_hash":hash,"provider":"test","model":"synthetic"})),
        )
        .await
    }

    async fn candidate_settled(&self, id: &str) -> Value {
        for _ in 0..600 {
            let candidate = self.candidate(id).await;
            if candidate["active"] == false
                && !matches!(
                    candidate["evidence"]["status"].as_str(),
                    Some("pending" | "validating" | "reviewing")
                )
            {
                return candidate;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("candidate did not settle: {}", self.candidate(id).await);
    }

    async fn validated(&self, id: &str, hash: &Value) -> Value {
        let (status, response) = self.action(id, "validate", hash).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{response}");
        self.candidate_settled(id).await
    }

    async fn worktree(&self, id: &str) -> PathBuf {
        let (_, leases) = self
            .request("GET", &format!("/api/v1/runs/{id}/worktrees"), None)
            .await;
        PathBuf::from(
            leases.as_array().unwrap().last().unwrap()["path"]
                .as_str()
                .unwrap(),
        )
    }

    /// The candidate view must report exactly what the validate route does.
    async fn assert_validate_decision_matches(&self, id: &str, hash: &Value) {
        let view = self.candidate(id).await;
        let reason = view["decision_reasons"]["validate"].clone();
        assert_eq!(view["validate_allowed"], reason.is_null(), "{view}");
        assert!(
            view["validate_allowed"] == false,
            "only refusals are probed: {view}"
        );
        let (status, refused) = self.action(id, "validate", hash).await;
        assert_ne!(status, StatusCode::ACCEPTED, "{refused}");
        assert_eq!(refused["error"], reason, "{view}");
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

/// A committed fixture repository; `extra` files join the base commit.
fn repository(dir: &Path, extra: &[(&str, &str)]) {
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
    for (path, content) in extra {
        fs::write(dir.join(path), content).unwrap();
    }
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

fn reported(review: &Value, key: &str) -> Value {
    let prefix = format!("{key}=");
    let entry = review["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .find_map(|e| e.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("{key} missing from {review}"));
    serde_json::from_str(entry).unwrap()
}

/// A fixture recipe that counts its runs in `counter` (outside every
/// worktree, so it is not drift) and exits 3 while the count is below
/// `fail_runs`; with `candidate_only` the base just passes, and only the
/// candidate (whose `src/main.py` the writer changed) counts and fails.
/// It then reports `mode`: one passing test, or an empty suite.
fn counting(id: &str, counter: &Path, fail_runs: u32, candidate_only: bool, mode: &str) -> Value {
    let script = counter.with_extension("py");
    fs::write(
        &script,
        r#"import os, sys
counter, fail_runs, candidate_only, mode = sys.argv[1], int(sys.argv[2]), sys.argv[3] == '1', sys.argv[4]
if not candidate_only or 'implemented by' in open('src/main.py').read():
    n = int(open(counter).read()) if os.path.exists(counter) else 0
    open(counter, 'w').write(str(n + 1))
    if n < fail_runs:
        print('flaky failure', n)
        sys.exit(3)
else:
    mode = 'pass'
if mode == 'pass':
    print('running 1 tests')
    print('test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured')
else:
    print('test result: ok. 0 passed; 0 failed; 0 ignored')
"#,
    )
    .unwrap();
    let mut recipe = check(id, "");
    recipe["args"] = json!([
        script.to_string_lossy(),
        counter.to_string_lossy(),
        fail_runs.to_string(),
        if candidate_only { "1" } else { "0" },
        mode,
    ]);
    recipe
}

const PASS: &str = "pass";
const EMPTY: &str = "empty";

fn of_type(events: &[Value], kind: &str) -> Vec<Value> {
    events
        .iter()
        .filter(|e| e["type"] == kind)
        .map(|e| e["payload"].clone())
        .collect()
}

fn runs(counter: &Path) -> u32 {
    fs::read_to_string(counter)
        .map(|s| s.trim().parse().unwrap())
        .unwrap_or(0)
}

async fn readable(harness: &Harness, id: &str, reference: &str) -> String {
    let (status, body) = harness
        .raw(
            "GET",
            &format!("/api/v1/runs/{id}/artifacts/{reference}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reference}");
    String::from_utf8_lossy(&body).into_owned()
}

#[tokio::test]
async fn a_candidate_check_that_fails_once_then_passes_is_passed_with_a_flake() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let counter = scratch.path().join("runs");
    repository(repo.path(), &[]);
    harness
        .register(repo.path(), vec![counting("unit", &counter, 1, true, PASS)])
        .await;
    let (id, hash) = harness.pending("write_in_scope", json!({})).await;
    let settled = harness.validated(&id, &hash).await;
    let evidence = &settled["evidence"];
    assert_ne!(evidence["status"], "failed", "{settled}");
    assert_eq!(runs(&counter), 2);
    let results = evidence["results"].as_array().unwrap();
    assert_eq!(
        results.len(),
        1,
        "only the effective attempt is the result: {evidence}"
    );
    assert_eq!(results[0]["status"], "passed");
    let events = harness.events(&id).await;
    let failed = of_type(&events, "candidate.check_attempt_failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0]["result"]["exit_code"], 3);
    let flaky = of_type(&events, "candidate.check_flaky");
    assert_eq!(flaky.len(), 1, "{events:?}");
    assert_eq!(flaky[0]["recipe_id"], "unit");
    assert_eq!(flaky[0]["exit_codes"], json!([3, 0]));
    let first = failed[0]["result"]["artifact_refs"][0]
        .as_str()
        .unwrap()
        .to_owned();
    let second = results[0]["artifact_refs"][0].as_str().unwrap().to_owned();
    assert!(second.ends_with(".r1.stdout"), "{second}");
    assert_ne!(first, second);
    assert!(readable(&harness, &id, &first)
        .await
        .contains("flaky failure"));
    assert!(readable(&harness, &id, &second).await.contains("1 passed"));
}

#[tokio::test]
async fn a_candidate_check_that_fails_on_every_attempt_fails_as_before() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let counter = scratch.path().join("runs");
    repository(repo.path(), &[]);
    harness
        .register(
            repo.path(),
            vec![counting("unit", &counter, 99, true, PASS)],
        )
        .await;
    let (id, hash) = harness.pending("write_in_scope", json!({})).await;
    let settled = harness.validated(&id, &hash).await;
    let evidence = &settled["evidence"];
    assert_eq!(evidence["status"], "failed", "{settled}");
    assert_eq!(evidence["results"][0]["status"], "failed");
    assert_eq!(runs(&counter), 2, "one retry by default");
    let events = harness.events(&id).await;
    assert_eq!(of_type(&events, "candidate.check_attempt_failed").len(), 1);
    assert!(of_type(&events, "candidate.check_flaky").is_empty());
}

#[tokio::test]
async fn a_blocked_candidate_check_is_never_retried() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let counter = scratch.path().join("runs");
    repository(repo.path(), &[]);
    // The base passes; the candidate counts one run and reports an empty suite.
    harness
        .register(
            repo.path(),
            vec![counting("unit", &counter, 0, true, EMPTY)],
        )
        .await;
    let (id, hash) = harness.pending("write_in_scope", json!({})).await;
    let settled = harness.validated(&id, &hash).await;
    assert_eq!(
        settled["evidence"]["status"], "testing_blocked",
        "{settled}"
    );
    assert_eq!(runs(&counter), 1);
    assert!(of_type(&harness.events(&id).await, "candidate.check_attempt_failed").is_empty());
}

/// Register the project with `checks` and run one baseline to its end.
async fn baseline(harness: &Harness, dir: &Path, checks: Vec<Value>) -> (String, Value) {
    let (status, view) = harness
        .request(
            "POST",
            "/api/v1/projects",
            Some(json!({"id":"fixture","name":"Fixture","repositories":[{"id":"app","path":dir.to_string_lossy()}]})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{view}");
    let manifest = json!({
        "schema_version": "0.1", "id": "fixture", "name": "Fixture", "revision": 1,
        "repositories": [{"id": "app", "remote": "https://example.invalid/fixture.git", "default_branch": "main",
            "profiles": ["python"], "execution": "native", "checks": checks}],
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
    let (status, run) = harness
        .request(
            "POST",
            "/api/v1/projects/fixture/baselines",
            Some(json!({"repository_id": "app"})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{run}");
    let id = run["id"].as_str().unwrap().to_owned();
    let run = harness.settled(&id).await;
    let (_, baselines) = harness
        .request("GET", "/api/v1/projects/fixture/baselines", None)
        .await;
    assert!(run["state"].as_str().is_some());
    (id, baselines[0].clone())
}

#[tokio::test]
async fn a_baseline_check_that_fails_once_then_passes_is_passed_with_a_flake() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let counter = scratch.path().join("runs");
    repository(repo.path(), &[]);
    let (id, recorded) = baseline(
        &harness,
        repo.path(),
        vec![counting("unit", &counter, 1, false, PASS)],
    )
    .await;
    assert_eq!(recorded["status"], "passed", "{recorded}");
    assert_eq!(runs(&counter), 2);
    let results = recorded["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "{recorded}");
    assert_eq!(
        results[0]["artifact_refs"],
        json!(["unit.r1.stdout", "unit.r1.stderr"])
    );
    let events = harness.events(&id).await;
    let failed = of_type(&events, "check.attempt_failed");
    assert_eq!(failed.len(), 1, "{events:?}");
    assert_eq!(
        failed[0]["result"]["artifact_refs"],
        json!(["unit.stdout", "unit.stderr"])
    );
    let flaky = of_type(&events, "baseline.check_flaky");
    assert_eq!(flaky.len(), 1, "{events:?}");
    assert_eq!(flaky[0]["exit_codes"], json!([3, 0]));
    assert!(readable(&harness, &id, "unit.stdout")
        .await
        .contains("flaky failure"));
    assert!(readable(&harness, &id, "unit.r1.stdout")
        .await
        .contains("1 passed"));
}

#[tokio::test]
async fn a_baseline_check_that_fails_on_every_attempt_fails_and_blocked_is_not_retried() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let failing = scratch.path().join("failing");
    let blocked = scratch.path().join("blocked");
    repository(repo.path(), &[]);
    let (id, recorded) = baseline(
        &harness,
        repo.path(),
        vec![
            counting("unit", &failing, 99, false, PASS),
            counting("empty", &blocked, 0, false, EMPTY),
        ],
    )
    .await;
    assert_eq!(
        recorded["status"], "blocked",
        "blocked outranks failed: {recorded}"
    );
    assert_eq!(runs(&failing), 2, "one retry by default");
    assert_eq!(runs(&blocked), 1, "blocked is never retried");
    let statuses: Vec<_> = recorded["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["recipe_id"].clone(), r["status"].clone()))
        .collect();
    assert!(
        statuses.contains(&(json!("unit"), json!("failed"))),
        "{statuses:?}"
    );
    assert!(
        statuses.contains(&(json!("empty"), json!("blocked"))),
        "{statuses:?}"
    );
    let events = harness.events(&id).await;
    assert_eq!(of_type(&events, "check.attempt_failed").len(), 1);
    assert!(of_type(&events, "baseline.check_flaky").is_empty());
}
