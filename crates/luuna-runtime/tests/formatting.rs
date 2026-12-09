//! Runtime-run formatters (ADR 0105 amendment): after a writer settles, the
//! runtime runs the write mode of the repository's formatter checks inside the
//! Luuna-owned worktree, keeps what it changed in the writer's paths, reverts
//! what it changed anywhere else, and records `candidate.formatted`. The
//! formatter is a fixture script named `black` (recognised by name) so the
//! test needs no real toolchain; the synthetic Pi writer leaves single quotes.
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
        Self::with_pi(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/pi-rpc/mock_pi.py")
                .canonicalize()
                .unwrap(),
        )
    }
    fn with_pi(script: PathBuf) -> Self {
        let root = std::env::temp_dir().join(format!("luuna-writer-test-{}", uuid::Uuid::new_v4()));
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
    async fn wait_for_event(&self, id: &str, kind: &str) {
        for _ in 0..600 {
            if self.events(id).await.iter().any(|e| e["type"] == kind) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{kind} never appeared for {id}");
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
    async fn candidate_action(
        &self,
        run_id: &str,
        action: &str,
        hash: &Value,
    ) -> (StatusCode, Value) {
        self.request(
            "POST",
            &format!("/api/v1/runs/{run_id}/{action}"),
            Some(json!({"candidate_hash":hash,"provider":"test","model":"synthetic"})),
        )
        .await
    }
    async fn validate_with_repairs(&self, run_id: &str, hash: &Value) -> (StatusCode, Value) {
        self.request(
            "POST",
            &format!("/api/v1/runs/{run_id}/validate"),
            Some(json!({"candidate_hash":hash,"provider":"test","model":"synthetic","auto_repair":true})),
        )
        .await
    }
    async fn candidate_settled(&self, run_id: &str) -> Value {
        for _ in 0..600 {
            let candidate = self.candidate(run_id).await;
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
        panic!("candidate did not settle: {}", self.candidate(run_id).await);
    }
    /// Register, confirm, baseline, ticket, plan, approve: an approved workflow run.
    async fn approved(&self, repo: &Path, scenario: &str, budgets: Value) -> (String, Value) {
        let ticket = self.ticket(scenario).await;
        let opened = self.plan(ticket["id"].as_str().unwrap(), budgets).await;
        self.approve(&opened["plan"]).await;
        let _ = repo;
        (
            opened["run"]["id"].as_str().unwrap().to_owned(),
            opened["plan"].clone(),
        )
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

/// A fake `black`: `--check FILES` fails when a file holds a single quote;
/// write mode rewrites single quotes to double quotes in FILES and, to prove
/// out-of-scope changes are reverted, also rewrites README.md.
const FAKE_BLACK: &str = r#"#!/usr/bin/env python3
import os, sys
args = sys.argv[1:]
check = "--check" in args or "lint" in args
files = [a for a in args if not a.startswith("-") and a not in ("format", "lint")]
bad = []
for name in files:
    with open(name) as f:
        text = f.read()
    if "'" in text:
        bad.append(name)
        if not check:
            with open(name, "w") as f:
                f.write(text.replace("'", '"'))
if check:
    for name in bad:
        print("would reformat " + name)
    sys.exit(1 if bad else 0)
with open("README.md", "w") as f:
    f.write("reformatted outside the writer paths\n")
"#;

#[cfg(unix)]
#[tokio::test]
async fn unformatted_writer_output_is_formatted_in_scope_before_the_candidate_is_recorded() {
    formatted_candidate(
        "black",
        json!(["--check", "src/main.py"]),
        json!(["src/main.py"]),
    )
    .await;
}

// Synthetic Swift tools exercise the real runtime path without requiring an
// installed Swift toolchain.
#[cfg(unix)]
#[tokio::test]
async fn swift_candidate_is_formatted_before_recording_without_spending_a_repair() {
    formatted_candidate(
        "swift",
        json!(["format", "lint", "--strict", "src/main.swift"]),
        json!(["format", "format", "--in-place", "src/main.swift"]),
    )
    .await;
}

#[cfg(unix)]
async fn formatted_candidate(program: &str, check_args: Value, write_args: Value) {
    use std::os::unix::fs::PermissionsExt;
    let source = if program == "swift" {
        "src/main.swift"
    } else {
        "src/main.py"
    };
    let harness = Harness::new();
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "-q", "-b", "main"]);
    fs::create_dir_all(repo.path().join("tools")).unwrap();
    let black = repo.path().join("tools").join(program);
    fs::write(&black, FAKE_BLACK).unwrap();
    fs::set_permissions(&black, fs::Permissions::from_mode(0o755)).unwrap();
    if program == "swift" {
        let lint = repo.path().join("tools/swiftlint");
        fs::write(
            &lint,
            r#"#!/usr/bin/env python3
import sys
if "--fix" in sys.argv:
    sys.exit(0)  # Length violations are not autocorrectable.
if "implemented" in open("src/main.swift").read():
    print("type_body_length: synthetic non-autocorrectable violation")
    sys.exit(1)
"#,
        )
        .unwrap();
        fs::set_permissions(&lint, fs::Permissions::from_mode(0o755)).unwrap();
    }
    git(repo.path(), &["config", "commit.gpgsign", "false"]);
    fs::create_dir_all(repo.path().join("src")).unwrap();
    fs::write(repo.path().join("README.md"), "fixture\n").unwrap();
    fs::write(repo.path().join(source), "print(\"fixture\")\n").unwrap();
    git(repo.path(), &["add", "."]);
    git(repo.path(), &["commit", "-q", "-m", "initial"]);
    git(
        repo.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/fixture.git",
        ],
    );
    register(&harness, repo.path()).await;
    let format_check = json!({"id": "format", "executable": format!("./tools/{program}"),
        "args": check_args, "required": true, "timeout_seconds": 30,
        "capabilities": ["python"], "cwd": "."});
    let mut checks = vec![passing_check(), format_check];
    if program == "swift" {
        checks.push(json!({"id": "lint", "executable": "./tools/swiftlint",
            "args": ["lint", "--strict"], "required": true, "timeout_seconds": 30,
            "capabilities": ["python"], "cwd": "."}));
    }
    harness.confirm(0, checks).await;
    harness.baseline().await;

    let (run_id, _) = harness
        .approved(
            repo.path(),
            if program == "swift" {
                "write_swift_in_scope"
            } else {
                "write_in_scope"
            },
            json!({}),
        )
        .await;
    assert_eq!(harness.implement(&run_id).await.0, StatusCode::ACCEPTED);
    let settled = harness.settled(&run_id).await;
    assert_eq!(settled["state"], "validating", "{settled}");

    let events = harness.events(&run_id).await;
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    let formatted_at = types.iter().position(|t| *t == "candidate.formatted");
    let recorded_at = types.iter().position(|t| *t == "candidate.recorded");
    assert!(
        formatted_at.is_some() && formatted_at < recorded_at,
        "{types:?}"
    );
    let formatted = &events[formatted_at.unwrap()]["payload"];
    assert_eq!(formatted["changed_paths"], json!([source]), "{formatted}");
    assert_eq!(
        formatted["reverted_paths"],
        json!(["README.md"]),
        "{formatted}"
    );
    let commands = formatted["commands"].as_array().unwrap();
    assert_eq!(
        commands.len(),
        if program == "swift" { 2 } else { 1 },
        "only formatters run: {formatted}"
    );
    assert_eq!(commands[0]["recipe_id"], "format:write");
    assert_eq!(
        commands[0]["command"].as_array().unwrap()[1..],
        write_args.as_array().unwrap()[..]
    );
    assert_eq!(commands[0]["result"]["status"], "succeeded");

    let commit = events[recorded_at.unwrap()]["payload"]["candidate"]["repository_commits"]["app"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_, leases) = harness
        .request("GET", &format!("/api/v1/runs/{run_id}/worktrees"), None)
        .await;
    let worktree = PathBuf::from(leases[0]["path"].as_str().unwrap());
    // The candidate holds the formatted writer change and nothing else.
    assert_eq!(
        git(&worktree, &["show", &format!("{commit}:{source}")]),
        "print(\"implemented by the synthetic writer\")"
    );
    assert_eq!(
        git(
            &worktree,
            &["diff", "--name-only", &format!("{commit}~1"), &commit]
        ),
        source
    );
    assert_eq!(git(&worktree, &["status", "--porcelain"]), "");
    // The format check now passes on the candidate without a repair.
    let status = Command::new(worktree.join("tools").join(program))
        .args(
            check_args
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap()),
        )
        .current_dir(&worktree)
        .status()
        .unwrap();
    assert!(status.success());
    let candidate = harness.candidate(&run_id).await;
    assert_eq!(candidate["usage"]["attempts"], 1);
    assert_eq!(candidate["usage"]["repairs"], 0);
    if program == "swift" {
        assert_eq!(
            commands[1]["command"],
            json!(["./tools/swiftlint", "--fix"])
        );
        assert_eq!(commands[1]["result"]["status"], "succeeded");
        // Successful fixes do not authorize a candidate. Strict SwiftLint
        // still fails validation and requires a writer change.
        let hash = &candidate["evidence"]["candidate"]["hash"];
        let (status, body) = harness.candidate_action(&run_id, "validate", hash).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let judged = harness.candidate_settled(&run_id).await;
        assert_eq!(judged["evidence"]["status"], "failed", "{judged}");
        assert_eq!(judged["usage"]["attempts"], 1);
        assert_eq!(judged["usage"]["repairs"], 0);
    }
}
