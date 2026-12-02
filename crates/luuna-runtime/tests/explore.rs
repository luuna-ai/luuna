//! `lu explore` (ADR 0088) through the authenticated API with the synthetic
//! Pi fixture's explorer branch: one sandboxed, read-only explorer per
//! (repository, area), validated structured output, deterministic proposals,
//! cancellation, budgets and the max_explorers bound. No model is involved
//! and the developer checkout is never written.
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use luuna_runtime::{router, AppState, RuntimeConfig};
use serde_json::{json, Value};
use std::{fs, path::Path, path::PathBuf, process::Command, time::Duration};
use tower::ServiceExt;

const TOKEN: &str = "synthetic-explore-token-with-at-least-32-bytes";
const MODEL: (&str, &str) = ("test", "synthetic");

struct Harness {
    app: Router,
    state: AppState,
    root: PathBuf,
}

impl Harness {
    fn new() -> Self {
        Self::open(false)
    }
    /// With the native Missions, Atlas and Beacon libraries, for memory.
    fn with_components() -> Self {
        Self::open(true)
    }
    fn open(components: bool) -> Self {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/pi-rpc/mock_pi.py")
            .canonicalize()
            .unwrap();
        let root =
            std::env::temp_dir().join(format!("luuna-explore-test-{}", uuid::Uuid::new_v4()));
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
    fn sandboxed(mut self) -> Self {
        self.state = self.state.clone().with_agent_sandbox(true);
        self.app = router(self.state.clone());
        self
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
    async fn ready(&self, repo: &Path, max_explorers: u32) {
        clean_repository(repo);
        let (status, view) = self
            .request(
                "POST",
                "/api/v1/projects",
                Some(json!({"id":"fixture","name":"Fixture","repositories":[{"id":"app","path":repo.to_string_lossy()}]})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{view}");
        self.confirm(0, max_explorers).await;
    }
    async fn confirm(&self, revision: u64, max_explorers: u32) {
        let manifest = json!({
            "schema_version": "0.1", "id": "fixture", "name": "Fixture", "revision": revision + 1,
            "repositories": [{"id": "app", "remote": "https://example.invalid/fixture.git", "default_branch": "main",
                "profiles": ["python"], "execution": "native", "checks": [passing_check()]}],
            "relationships": [],
            "policy": {"approval": "plan", "testing_prerequisite": true, "publish": "automatic_pr", "merge": "human",
                "max_explorers": max_explorers, "max_implementers": 1, "max_task_repairs": 2},
        });
        let (status, view) = self
            .request(
                "PUT",
                "/api/v1/projects/fixture/manifest",
                Some(json!({"expected_revision": revision, "manifest": manifest})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{view}");
    }
    async fn start(&self, body: Value) -> (StatusCode, Value) {
        let mut body = body;
        if body.get("provider").is_none() {
            body["provider"] = json!(MODEL.0);
            body["model"] = json!(MODEL.1);
        }
        self.request("POST", "/api/v1/projects/fixture/explorations", Some(body))
            .await
    }
    async fn started(&self, body: Value) -> String {
        let (status, view) = self.start(body).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{view}");
        view["id"].as_str().unwrap().to_owned()
    }
    async fn show(&self, id: &str) -> Value {
        let (status, view) = self
            .request(
                "GET",
                &format!("/api/v1/projects/fixture/explorations/{id}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        view
    }
    /// Wait until the exploration settled and the runtime let its worker go.
    async fn settled(&self, id: &str) -> Value {
        for _ in 0..2400 {
            let view = self.show(id).await;
            if matches!(
                view["state"].as_str(),
                Some("completed" | "failed" | "cancelled" | "interrupted")
            ) && view["active"] == false
            {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("exploration did not settle: {}", self.show(id).await);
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
    async fn proposals(&self, id: &str) -> Vec<Value> {
        let (status, proposals) = self
            .request(
                "GET",
                &format!("/api/v1/projects/fixture/explorations/{id}/proposals"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{proposals}");
        proposals.as_array().cloned().unwrap()
    }
    async fn project_events(&self) -> Vec<Value> {
        self.request("GET", "/api/v1/projects/fixture/events", None)
            .await
            .1
            .as_array()
            .cloned()
            .unwrap_or_default()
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
    fs::write(
        dir.join("pyproject.toml"),
        "[project]\nname = \"fixture\"\n",
    )
    .unwrap();
    fs::write(dir.join("explore-fixture.json"), "{}\n").unwrap();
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
/// Commit the explorer scenarios (area to scenario) the fixture reads.
fn scenarios(dir: &Path, value: Value) {
    fs::write(dir.join("explore-fixture.json"), value.to_string()).unwrap();
    git(dir, &["add", "explore-fixture.json"]);
    git(dir, &["commit", "-q", "-m", "scenarios"]);
}
/// Working files and git index of the developer checkout; the shared object store may grow.
fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let key = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if key == ".git/worktrees" || key == ".git/objects" || key == ".git/logs" {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push((key, fs::read(&path).unwrap()));
            }
        }
    }
    walk(dir, dir, &mut out);
    out.sort();
    out
}
fn of_type<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["type"] == kind).collect()
}
fn worktrees(dir: &Path) -> usize {
    git(dir, &["worktree", "list", "--porcelain"])
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count()
}
fn explorer<'a>(view: &'a Value, area: &str) -> &'a Value {
    view["explorers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["area"] == area)
        .unwrap_or_else(|| panic!("no {area} explorer: {view}"))
}

#[tokio::test]
async fn an_exploration_runs_one_explorer_per_area_and_records_proposals() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    harness.ready(repo.path(), 2).await;
    let before = snapshot(repo.path());
    let id = harness.started(json!({})).await;
    assert!(id.starts_with("exploration-"), "{id}");
    let view = harness.settled(&id).await;
    assert_eq!(view["state"], "completed", "{view}");
    assert_eq!(view["policy"]["source"], "confirmed_manifest");
    assert_eq!(view["budgets"]["max_explorers"], 2);
    let explorers = view["explorers"].as_array().unwrap();
    assert_eq!(explorers.len(), 6);
    assert!(explorers.iter().all(|e| e["outcome"] == "valid"), "{view}");
    let events = harness.events(&id).await;
    let started = of_type(&events, "explorer.started");
    let mut areas: Vec<&str> = started
        .iter()
        .map(|e| e["payload"]["area"].as_str().unwrap())
        .collect();
    areas.sort_unstable();
    assert_eq!(
        areas,
        [
            "apis",
            "architecture",
            "config",
            "dependencies",
            "implicit",
            "testing"
        ]
    );
    // Proposals: the testing recipe (renamed past the confirmed `unit`), the
    // merged layout memory and the others, then the apis ticket.
    let proposals = harness.proposals(&id).await;
    let ids: Vec<&str> = proposals
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["check-1", "memory-1", "memory-2", "memory-3", "memory-4", "ticket-1"],
        "{proposals:?}"
    );
    assert_eq!(proposals[0]["check"]["id"], "unit-2");
    assert_eq!(proposals[0]["evidence"][0]["path"], "tests/test_main.py");
    assert!(proposals.iter().all(|p| p["status"] == "open"));
    let layout = proposals
        .iter()
        .find(|p| p["areas"] == json!(["architecture", "implicit"]))
        .expect("the layout memory of architecture and implicit is merged");
    assert_eq!(layout["memory"]["classification"], "foundational");
    assert_eq!(
        layout["memory"]["files"],
        json!(["src/main.py", "tests/test_main.py"])
    );
    // The record file is the authority, private and human-readable.
    let file = harness
        .root
        .join("project-records/fixture/explorations")
        .join(format!("{id}.json"));
    let recorded: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(recorded["proposals"].as_array().unwrap().len(), 6);
    // Events replay through the run, and tool use is recorded by path only.
    let tools = of_type(&events, "explorer.tool_call");
    assert!(tools.iter().any(|e| e["payload"]["path"] == "src/main.py"));
    let text = serde_json::to_string(&events).unwrap();
    assert!(!text.contains("fixture-secret-pattern"), "pattern recorded");
    assert!(!text.contains("fixture-file-contents"), "contents recorded");
    assert!(of_type(&events, "exploration.synthesized").len() == 1);
    assert_eq!(events.last().unwrap()["type"], "run.completed");
    let (_, run) = harness
        .request("GET", &format!("/api/v1/runs/{id}"), None)
        .await;
    assert_eq!(run["metadata"]["kind"], "exploration");
    // The checkout is untouched and only its own worktree remains.
    assert_eq!(snapshot(repo.path()), before);
    assert_eq!(worktrees(repo.path()), 1);
    assert!(!harness.root.join("worktrees").join(&id).exists());
    let project = harness.project_events().await;
    for kind in ["exploration.started", "exploration.finished"] {
        assert_eq!(of_type(&project, kind).len(), 1, "{kind}");
    }
    let (status, listed) = harness
        .request("GET", "/api/v1/projects/fixture/explorations", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed[0]["id"], id);
    // A repeated idempotency key returns the exploration it made.
    let keyed = harness
        .started(json!({"idempotency_key": "explore-once", "areas": ["apis"]}))
        .await;
    harness.settled(&keyed).await;
    let (status, again) = harness
        .start(json!({"idempotency_key": "explore-once", "areas": ["apis"]}))
        .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["id"], keyed);
}

#[tokio::test]
async fn invalid_explorer_output_is_recorded_and_dropped() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    harness.ready(repo.path(), 4).await;
    scenarios(
        repo.path(),
        json!({"architecture": "explore_invalid", "dependencies": "explore_bad_path",
               "config": "explore_missing_file", "apis": "explore_wrong_area", "implicit": "explore_secret"}),
    );
    let id = harness.started(json!({})).await;
    let view = harness.settled(&id).await;
    assert_eq!(view["state"], "completed", "{view}");
    assert_eq!(explorer(&view, "testing")["outcome"], "valid");
    let events = harness.events(&id).await;
    let rejected = of_type(&events, "explorer.output_rejected");
    assert_eq!(rejected.len(), 5, "{events:?}");
    for (area, reason) in [
        ("architecture", "holds no luuna-explorer-result/1"),
        (
            "dependencies",
            "memory_records[0].files[0] is not a repository-relative path",
        ),
        (
            "config",
            "memory_records[0].evidence[0].path is not a regular file",
        ),
        ("apis", "area is not the assigned area"),
        (
            "implicit",
            "memory_records[0].content carries a GitHub personal access token",
        ),
    ] {
        let record = explorer(&view, area);
        assert_eq!(record["outcome"], "invalid", "{area}");
        assert!(
            record["reason"].as_str().unwrap().contains(reason),
            "{area}: {record}"
        );
        let artifact = record["rejected_output"]["artifact"].as_str().unwrap();
        assert_eq!(artifact, format!("explorer-app-{area}.stdout"));
        assert!(record["rejected_output"]["digest"]
            .as_str()
            .unwrap()
            .starts_with("sha256:"));
        let (status, body) = harness
            .request(
                "GET",
                &format!("/api/v1/runs/{id}/artifacts/{artifact}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{area}");
        assert!(body.as_str().unwrap().contains("Exploration result:"));
        // The private artifact never holds the credential its rejection names.
        assert!(!body.as_str().unwrap().contains("ghp_"), "{area}: {body}");
        if area == "implicit" {
            assert!(
                body.as_str()
                    .unwrap()
                    .contains("[redacted line: credential-token]"),
                "{body}"
            );
        }
    }
    // No reason or event quotes the secret the explorer returned.
    assert!(!serde_json::to_string(&events).unwrap().contains("ghp_"));
    assert!(!serde_json::to_string(&view).unwrap().contains("ghp_"));
    // Proposals come only from the valid explorer.
    let proposals = harness.proposals(&id).await;
    assert_eq!(proposals.len(), 2, "{proposals:?}");
    assert!(proposals.iter().all(|p| p["areas"] == json!(["testing"])));
    // Every explorer invalid: the exploration failed and proposes nothing.
    scenarios(repo.path(), json!({"*": "explore_invalid"}));
    let id = harness
        .started(json!({"areas": ["testing", "config"]}))
        .await;
    let view = harness.settled(&id).await;
    assert_eq!(view["state"], "failed", "{view}");
    assert!(
        view["reason"].as_str().unwrap().contains("2 invalid"),
        "{view}"
    );
    assert!(harness.proposals(&id).await.is_empty());
}

#[tokio::test]
async fn cancel_stops_the_explorers_and_records_no_proposals() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    harness.ready(repo.path(), 1).await;
    scenarios(repo.path(), json!({"*": "explore_hold_60"}));
    let id = harness
        .started(json!({"areas": ["testing", "config"]}))
        .await;
    harness.wait_for_event(&id, "explorer.started").await;
    assert_eq!(worktrees(repo.path()), 2);
    let (status, view) = harness
        .request(
            "POST",
            &format!("/api/v1/projects/fixture/explorations/{id}/cancel"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{view}");
    let view = harness.settled(&id).await;
    assert_eq!(view["state"], "cancelled", "{view}");
    assert_eq!(explorer(&view, "testing")["outcome"], "cancelled");
    assert_eq!(explorer(&view, "config")["outcome"], "cancelled");
    assert!(harness.proposals(&id).await.is_empty());
    assert!(view.get("synthesis").is_none() || view["synthesis"].is_null());
    assert_eq!(worktrees(repo.path()), 1);
    // A repeated cancel answers with the settled state.
    let (status, again) = harness
        .request(
            "POST",
            &format!("/api/v1/projects/fixture/explorations/{id}/cancel"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["state"], "cancelled");
    // The generic run cancel reaches an exploration too.
    let id = harness.started(json!({"areas": ["testing"]})).await;
    harness.wait_for_event(&id, "explorer.started").await;
    let (status, _) = harness
        .request("POST", &format!("/api/v1/runs/{id}/cancel"), None)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let view = harness.settled(&id).await;
    assert_eq!(view["state"], "cancelled", "{view}");
    assert_eq!(worktrees(repo.path()), 1);
}

#[tokio::test]
async fn budgets_stop_explorers_and_name_the_budget() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    harness.ready(repo.path(), 1).await;
    // Cost: the expensive explorer is stopped and the next one is skipped.
    scenarios(repo.path(), json!({"testing": "explore_expensive"}));
    let id = harness
        .started(json!({"areas": ["testing", "config"]}))
        .await;
    let view = harness.settled(&id).await;
    let testing = explorer(&view, "testing");
    assert_eq!(testing["outcome"], "budget_exceeded", "{view}");
    assert_eq!(testing["budget"], "cost_usd_micros");
    assert!(testing["reason"]
        .as_str()
        .unwrap()
        .contains("cost_usd_micros"));
    let config = explorer(&view, "config");
    assert_eq!(config["outcome"], "skipped", "{view}");
    assert_eq!(config["reason"], "the exploration's cost budget is spent");
    assert_eq!(view["state"], "failed");
    // Tokens.
    scenarios(repo.path(), json!({"testing": "explore_tokens"}));
    let id = harness
        .started(json!({"areas": ["testing"], "budgets": {"max_tokens": 1000}}))
        .await;
    let view = harness.settled(&id).await;
    assert_eq!(explorer(&view, "testing")["budget"], "max_tokens", "{view}");
    assert!(
        explorer(&view, "testing")["usage"]["tokens"]
            .as_u64()
            .unwrap()
            > 1000
    );
    // Time.
    scenarios(repo.path(), json!({"testing": "explore_hold_60"}));
    let id = harness
        .started(json!({"areas": ["testing"], "budgets": {"timeout_seconds": 1}}))
        .await;
    let view = harness.settled(&id).await;
    assert_eq!(
        explorer(&view, "testing")["budget"],
        "timeout_seconds",
        "{view}"
    );
    assert_eq!(worktrees(repo.path()), 1);
    // A crash mid-turn reserves the rest of the cost budget.
    scenarios(repo.path(), json!({"testing": "explore_crash"}));
    let id = harness
        .started(json!({"areas": ["testing", "config"], "budgets": {"cost_usd_micros": 2000000}}))
        .await;
    let view = harness.settled(&id).await;
    let testing = explorer(&view, "testing");
    assert_eq!(testing["outcome"], "failed", "{view}");
    assert!(testing["reason"].as_str().unwrap().contains("reserved"));
    assert_eq!(testing["usage"]["cost_usd_micros"], 2000000);
    assert_eq!(explorer(&view, "config")["outcome"], "skipped");
    assert_eq!(view["usage"]["cost_usd_micros"], 2000000);
}

#[tokio::test]
async fn max_explorers_bounds_how_many_run_at_once() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    harness.ready(repo.path(), 1).await;
    let (status, refused) = harness
        .start(json!({"budgets": {"max_explorers": 2}}))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert!(refused["error"].as_str().unwrap().contains("policy"));
    scenarios(repo.path(), json!({"*": "explore_hold_1"}));
    let id = harness
        .started(json!({"areas": ["testing", "config", "apis"]}))
        .await;
    // One exploration of a project at a time.
    let (status, busy) = harness.start(json!({"areas": ["testing"]})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{busy}");
    let view = harness.settled(&id).await;
    assert_eq!(view["state"], "completed", "{view}");
    let events = harness.events(&id).await;
    let sequence = |kind: &str, area: &str| {
        events
            .iter()
            .find(|e| e["type"] == kind && e["payload"]["area"] == area)
            .unwrap_or_else(|| panic!("{kind} {area}"))["sequence"]
            .as_u64()
            .unwrap()
    };
    // In the fixed area order (testing, apis, config), each explorer started
    // after the previous one finished.
    assert!(sequence("explorer.started", "apis") > sequence("explorer.finished", "testing"));
    assert!(sequence("explorer.started", "config") > sequence("explorer.finished", "apis"));
}

#[tokio::test]
async fn explorers_are_sandboxed_read_only_sessions() {
    let harness = Harness::new().sandboxed();
    let repo = tempfile::tempdir().unwrap();
    harness.ready(repo.path(), 1).await;
    scenarios(repo.path(), json!({"testing": "explore_report"}));
    let id = harness.started(json!({"areas": ["testing"]})).await;
    let view = harness.settled(&id).await;
    let testing = explorer(&view, "testing");
    assert_eq!(testing["outcome"], "valid", "{view}");
    let findings: Vec<&str> = testing["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap())
        .collect();
    let read_only = ["read", "grep", "find", "ls"];
    let tools = findings[0].strip_prefix("tools=").unwrap();
    assert!(
        !tools.is_empty() && tools.split(',').all(|t| read_only.contains(&t)),
        "{tools}"
    );
    assert_eq!(findings[1], "no_tools=false");
    assert_eq!(findings[2], "scope_operations=[\"read\"]");
    assert_eq!(findings[3], "scope_root_is_cwd=true");
    assert_eq!(findings[4], "extensions=1");
    let events = harness.events(&id).await;
    let started = of_type(&events, "explorer.started");
    assert!(started[0]["payload"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| read_only.contains(&t.as_str().unwrap())));
    assert_eq!(
        started[0]["payload"]["scope"]["operations"],
        json!(["read"])
    );
    let sandbox = of_type(&events, "agent.sandbox");
    assert_eq!(sandbox.len(), 1);
    assert_eq!(sandbox[0]["payload"]["agent"], "explorer");
    assert_eq!(sandbox[0]["payload"]["explorer_id"], "explorer-app-testing");
    match luuna_sandbox::launch::probe(luuna_sandbox::host_backend()) {
        Ok(()) => assert_eq!(sandbox[0]["payload"]["status"], "on", "{sandbox:?}"),
        Err(reason) => {
            assert_eq!(sandbox[0]["payload"]["status"], "unavailable");
            assert_eq!(sandbox[0]["payload"]["reason"], reason.as_str());
        }
    }
    assert_eq!(
        testing["sandbox"]["status"],
        sandbox[0]["payload"]["status"]
    );
}

#[tokio::test]
async fn requests_are_refused_before_any_run_exists() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    harness.ready(repo.path(), 2).await;
    for (body, status, reason) in [
        (
            json!({"areas": ["testing", "bogus"]}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "unknown area",
        ),
        (
            json!({"areas": []}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "at least one area",
        ),
        (
            json!({"repositories": ["web"]}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "not registered",
        ),
        (
            json!({"budgets": {"timeout_seconds": 0}}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "timeout_seconds",
        ),
        (
            json!({"budgets": {"timeout_seconds": 3601}}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "timeout_seconds",
        ),
        (
            json!({"budgets": {"cost_usd_micros": 0}}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "cost_usd_micros",
        ),
        (
            json!({"budgets": {"max_tokens": 10000001}}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "max_tokens",
        ),
        (
            json!({"budgets": {"max_explorers": 0}}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "max_explorers",
        ),
        (
            json!({"idempotency_key": ""}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "idempotency_key",
        ),
        (
            json!({"provider": "", "model": ""}),
            StatusCode::BAD_REQUEST,
            "provider and model",
        ),
        (
            json!({"surprise": true}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "surprise",
        ),
    ] {
        let (got, body) = harness.start(body.clone()).await;
        assert_eq!(got, status, "{body}");
        assert!(body["error"].as_str().unwrap().contains(reason), "{body}");
    }
    let (status, _) = harness
        .request(
            "POST",
            "/api/v1/projects/nowhere/explorations",
            Some(json!({"provider": "test", "model": "synthetic"})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = harness
        .request(
            "GET",
            "/api/v1/projects/fixture/explorations/exploration-00000000-0000-4000-8000-000000000000",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, runs) = harness.request("GET", "/api/v1/runs", None).await;
    assert_eq!(runs, json!([]));
    let (_, listed) = harness
        .request("GET", "/api/v1/projects/fixture/explorations", None)
        .await;
    assert_eq!(listed, json!([]));
}

async fn decide(
    harness: &Harness,
    id: &str,
    proposal: &str,
    verb: &str,
    body: Value,
) -> (StatusCode, Value) {
    harness
        .request(
            "POST",
            &format!("/api/v1/projects/fixture/explorations/{id}/proposals/{proposal}/{verb}"),
            Some(body),
        )
        .await
}

#[tokio::test]
async fn accepting_a_check_records_a_discovery_proposal_that_is_not_confirmed() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    harness.ready(repo.path(), 1).await;
    let id = harness.started(json!({"areas": ["testing"]})).await;
    assert_eq!(harness.settled(&id).await["state"], "completed");
    // The name is explicit and human: missing, agent and invalid names are refused.
    let (status, _) = decide(&harness, &id, "check-1", "accept", json!({})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = decide(&harness, &id, "check-1", "accept", json!({"by": "agent:x"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = decide(
        &harness,
        &id,
        "check-1",
        "accept",
        json!({"by": "not a name!"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = decide(&harness, &id, "check-9", "accept", json!({"by": "alice"})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, accepted) =
        decide(&harness, &id, "check-1", "accept", json!({"by": "alice"})).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    assert_eq!(accepted["status"], "accepted");
    assert_eq!(accepted["decision"]["by"], "human:alice");
    let discovery_id = accepted["decision"]["result"]["discovery_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let uuid = id.strip_prefix("exploration-").unwrap();
    assert_eq!(discovery_id, format!("explore-{uuid}-check-1"));
    let (_, project) = harness
        .request("GET", "/api/v1/projects/fixture", None)
        .await;
    // Nothing is confirmed: the manifest revision and its checks are unchanged.
    assert_eq!(project["project"]["revision"], 1);
    let confirmed: Vec<&str> = project["manifest"]["manifest"]["repositories"][0]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(confirmed, ["unit"]);
    let discovery = &project["discovery"];
    assert_eq!(discovery["id"], discovery_id);
    assert_eq!(discovery["proposed_manifest"]["revision"], 2);
    let proposed = &discovery["proposed_manifest"]["repositories"][0]["checks"];
    assert_eq!(proposed[1]["id"], "unit-2");
    assert_eq!(
        proposed[1]["args"],
        json!(["-m", "unittest", "discover", "-s", "tests"])
    );
    assert_eq!(discovery["manifest_problems"], json!([]));
    let added = &discovery["repositories"][0]["proposed_checks"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(added["confidence"], "inferred");
    assert!(added["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e.as_str().unwrap().contains(&format!(
            "accepted from exploration {id} proposal check-1 by human:alice"
        ))));
    assert!(added["evidence"][0]
        .as_str()
        .unwrap()
        .starts_with("tests/test_main.py:1"));
    // A repeat returns the stored decision with no second discovery.
    let (status, again) = decide(&harness, &id, "check-1", "accept", json!({"by": "alice"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["decision"], accepted["decision"]);
    let events = harness.project_events().await;
    assert_eq!(of_type(&events, "discovery.proposed").len(), 1);
    assert_eq!(of_type(&events, "exploration.proposal_accepted").len(), 1);
    // The opposite decision is refused.
    let (status, _) = decide(&harness, &id, "check-1", "reject", json!({"by": "alice"})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    // The developer confirms the proposed manifest the ordinary way.
    let (status, view) = harness
        .request(
            "PUT",
            "/api/v1/projects/fixture/manifest",
            Some(json!({"expected_revision": 1, "manifest": discovery["proposed_manifest"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["project"]["revision"], 2);
}

#[tokio::test]
async fn accepting_a_memory_records_an_atlas_memory_through_the_memory_route() {
    let harness = Harness::with_components();
    let repo = tempfile::tempdir().unwrap();
    harness.ready(repo.path(), 2).await;
    let id = harness
        .started(json!({"areas": ["architecture", "implicit"]}))
        .await;
    assert_eq!(harness.settled(&id).await["state"], "completed");
    let proposals = harness.proposals(&id).await;
    assert_eq!(proposals.len(), 1, "{proposals:?}");
    assert_eq!(proposals[0]["id"], "memory-1");
    // Components must be enabled first, as for any memory.
    let (status, refused) =
        decide(&harness, &id, "memory-1", "accept", json!({"by": "alice"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let (status, body) = harness
        .request("POST", "/api/v1/projects/fixture/components", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, accepted) =
        decide(&harness, &id, "memory-1", "accept", json!({"by": "alice"})).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    let memory_id = accepted["decision"]["result"]["memory_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, memory) = harness
        .request("GET", "/api/v1/projects/fixture/memory", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{memory}");
    let record = memory
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == memory_id.as_str())
        .unwrap_or_else(|| panic!("{memory}"));
    assert_eq!(record["scope"], "project");
    assert_eq!(
        record["content"],
        "Source code lives in src/ and its tests in tests/; keep that split."
    );
    let provenance = record["provenance"].as_str().unwrap();
    assert!(provenance.starts_with(&format!("Luuna exploration {id}, architecture and implicit explorer of app (convention, foundational; files ")), "{provenance}");
    let (status, again) = decide(&harness, &id, "memory-1", "accept", json!({"by": "alice"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["decision"]["result"]["memory_id"], memory_id.as_str());
}

#[tokio::test]
async fn rejecting_records_the_decision_and_tickets_are_accepted_through_tickets_create() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    harness.ready(repo.path(), 2).await;
    let id = harness.started(json!({"areas": ["testing", "apis"]})).await;
    assert_eq!(harness.settled(&id).await["state"], "completed");
    let (status, rejected) = decide(
        &harness,
        &id,
        "memory-1",
        "reject",
        json!({"by": "bob", "reason": "already documented"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rejected}");
    assert_eq!(rejected["status"], "rejected");
    assert_eq!(rejected["decision"]["by"], "human:bob");
    assert_eq!(rejected["decision"]["reason"], "already documented");
    let (status, _) = decide(&harness, &id, "memory-1", "accept", json!({"by": "bob"})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, again) = decide(&harness, &id, "memory-1", "reject", json!({"by": "bob"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["decision"]["reason"], "already documented");
    let (status, accepted) =
        decide(&harness, &id, "ticket-1", "accept", json!({"by": "bob"})).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    let ticket_id = accepted["decision"]["result"]["ticket_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_, tickets) = harness
        .request("GET", "/api/v1/projects/fixture/tickets", None)
        .await;
    let ticket = tickets
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == ticket_id.as_str())
        .unwrap_or_else(|| panic!("{tickets}"));
    assert_eq!(ticket["title"], "Document the command-line entry point");
    assert_eq!(ticket["repository_ids"], json!(["app"]));
    let events = harness.project_events().await;
    assert_eq!(of_type(&events, "exploration.proposal_rejected").len(), 1);
    // The file records every decision.
    let view = harness.show(&id).await;
    let statuses: Vec<&str> = view["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, ["open", "rejected", "accepted"]);
    // A running exploration's proposals cannot be decided yet.
    scenarios(repo.path(), json!({"*": "explore_hold_60"}));
    let running = harness.started(json!({"areas": ["testing"]})).await;
    let (status, refused) = decide(
        &harness,
        &running,
        "check-1",
        "accept",
        json!({"by": "bob"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    harness
        .request(
            "POST",
            &format!("/api/v1/projects/fixture/explorations/{running}/cancel"),
            None,
        )
        .await;
    harness.settled(&running).await;
}

#[tokio::test]
async fn a_replayed_key_finds_its_exploration_beyond_the_listing_bound() {
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    harness.ready(repo.path(), 1).await;
    let body = json!({"idempotency_key": "explore-once", "areas": ["testing"]});
    let first = harness.started(body.clone()).await;
    assert_eq!(harness.settled(&first).await["state"], "completed");
    // More explorations than one listing returns, every one newer than the first.
    let original = luuna_storage::read_exploration_file(&harness.root, "fixture", &first)
        .unwrap()
        .unwrap();
    for index in 0..luuna_storage::MAX_LISTED_EXPLORATIONS {
        let id = format!("exploration-00000000-0000-4000-8000-{index:012x}");
        let mut later = original.clone();
        later["id"] = json!(id);
        later["created_at"] = json!(format!("2999-01-01T00:00:00.{index:03}Z"));
        later["request"]["idempotency_key"] = json!(format!("other-{index}"));
        later["repositories"] = json!([]);
        fs::write(
            luuna_storage::exploration_file_path(&harness.root, "fixture", &id).unwrap(),
            serde_json::to_vec_pretty(&later).unwrap(),
        )
        .unwrap();
    }
    let (status, listed) = harness
        .request("GET", "/api/v1/projects/fixture/explorations", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let listed = listed.as_array().unwrap();
    assert_eq!(listed.len(), luuna_storage::MAX_LISTED_EXPLORATIONS);
    assert!(listed.iter().all(|view| view["id"] != first.as_str()));
    // The replayed key returns the first exploration and starts nothing.
    let (status, replayed) = harness.start(body).await;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(replayed["id"], first.as_str());
    let (_, runs) = harness.request("GET", "/api/v1/runs", None).await;
    assert_eq!(runs.as_array().unwrap().len(), 1, "{runs}");
}

#[tokio::test]
async fn a_retried_check_acceptance_finds_its_discovery_after_a_later_one() {
    let harness = Harness::new();
    let app = tempfile::tempdir().unwrap();
    let web = tempfile::tempdir().unwrap();
    clean_repository(app.path());
    // A second repository with its own history and remote.
    fs::write(web.path().join("web.txt"), "web\n").unwrap();
    clean_repository(web.path());
    git(
        web.path(),
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/web.git",
        ],
    );
    let (status, view) = harness
        .request(
            "POST",
            "/api/v1/projects",
            Some(json!({"id": "fixture", "name": "Fixture", "repositories": [
                {"id": "app", "path": app.path().to_string_lossy()},
                {"id": "web", "path": web.path().to_string_lossy()}]})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{view}");
    let repository = |id: &str| {
        json!({"id": id, "remote": format!("https://example.invalid/{}.git", if id == "app" { "fixture" } else { id }),
            "default_branch": "main", "profiles": ["python"], "execution": "native", "checks": [passing_check()]})
    };
    let manifest = json!({
        "schema_version": "0.1", "id": "fixture", "name": "Fixture", "revision": 1,
        "repositories": [repository("app"), repository("web")],
        "relationships": [],
        "policy": {"approval": "plan", "testing_prerequisite": true, "publish": "automatic_pr", "merge": "human",
            "max_explorers": 2, "max_implementers": 1, "max_task_repairs": 2},
    });
    let (status, view) = harness
        .request(
            "PUT",
            "/api/v1/projects/fixture/manifest",
            Some(json!({"expected_revision": 0, "manifest": manifest})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let id = harness.started(json!({"areas": ["testing"]})).await;
    assert_eq!(harness.settled(&id).await["state"], "completed");
    let proposals = harness.proposals(&id).await;
    let checks: Vec<(&str, &str)> = proposals
        .iter()
        .filter(|p| p["kind"] == "check")
        .map(|p| {
            (
                p["id"].as_str().unwrap(),
                p["repository_id"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(checks, [("check-1", "app"), ("check-2", "web")]);
    let (status, accepted) =
        decide(&harness, &id, "check-1", "accept", json!({"by": "alice"})).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    let first = accepted["decision"]["result"]["discovery_id"].clone();
    // The discovery was recorded but the decision was never saved (a failed
    // save, a runtime stopped in between): the file still says open.
    let mut file = luuna_storage::read_exploration_file(&harness.root, "fixture", &id)
        .unwrap()
        .unwrap();
    assert_eq!(file["proposals"][0]["id"], "check-1");
    file["proposals"][0]["status"] = json!("open");
    file["proposals"][0]
        .as_object_mut()
        .unwrap()
        .remove("decision");
    luuna_storage::write_exploration_file(&harness.root, "fixture", &file).unwrap();
    // Another acceptance makes a newer discovery, which carries both recipes.
    let (status, second) = decide(&harness, &id, "check-2", "accept", json!({"by": "alice"})).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let (_, project) = harness
        .request("GET", "/api/v1/projects/fixture", None)
        .await;
    assert_eq!(
        project["discovery"]["id"],
        second["decision"]["result"]["discovery_id"]
    );
    // The retry records the delivery that already happened, with no new discovery.
    let (status, retried) =
        decide(&harness, &id, "check-1", "accept", json!({"by": "alice"})).await;
    assert_eq!(status, StatusCode::OK, "{retried}");
    assert_eq!(retried["status"], "accepted");
    assert_eq!(retried["decision"]["result"]["discovery_id"], first);
    let events = harness.project_events().await;
    assert_eq!(of_type(&events, "discovery.proposed").len(), 2);
    let shown = harness.show(&id).await;
    let statuses: Vec<&str> = shown["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["kind"] == "check")
        .map(|p| p["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, ["accepted", "accepted"]);
}
