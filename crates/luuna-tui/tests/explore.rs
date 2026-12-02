//! `lu explore` (ADR 0088) against a loopback mock runtime, with a private temporary HOME,
//! config and cwd: the group page, the default verb, the start body of the shared builder,
//! project inference, following the run, `latest` resolution and the local refusal of agent
//! names.
mod support;
use serde_json::{json, Value};
use std::{
    path::Path,
    process::{Command, Output, Stdio},
};

const TOKEN: &str = "synthetic-explore-token-at-least-32-bytes";
const ID: &str = "exploration-3f2a91c0-1b2c-4d5e-8f90-0123456789ab";

fn run(cwd: &Path, args: &[&str], url: &str) -> Output {
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_luuna-tui"));
    command
        .env_clear()
        .current_dir(cwd)
        .args(args)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("NO_COLOR", "1")
        .env("LUUNA_URL", url)
        .env("LUUNA_API_TOKEN", TOKEN)
        .stdin(Stdio::null());
    for name in ["PATH", "SystemRoot", "WINDIR", "PATHEXT"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command.output().unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn view(state: &str) -> Value {
    json!({
        "id": ID, "run_id": ID, "project_id": "walkthrough", "state": state, "active": false,
        "created_at": "2026-12-01T10:00:00.000Z",
        "budgets": {"max_explorers": 1, "timeout_seconds": 300, "cost_usd_micros": 1000000, "max_tokens": 500000},
        "usage": {"elapsed_seconds": 3, "cost_usd_micros": 1000, "tokens": 220},
        "explorers": [{"id": "explorer-app-testing", "repository_id": "app", "area": "testing", "outcome": "valid"}],
        "proposals": [{"id": "check-1", "kind": "check", "repository_id": "app", "status": "open",
            "areas": ["testing"], "evidence": [{"path": "tests/test_main.py", "line": 1}],
            "check": {"id": "unit", "executable": "python3", "args": ["-m", "unittest"], "required": true, "profile": "python"}}]
    })
}

#[test]
fn a_bare_explore_prints_its_page_and_sends_nothing() {
    let cwd = tempfile::tempdir().unwrap();
    let mock = support::serve(|_| support::json(json!({})));
    for args in [
        vec!["explore"],
        vec!["explore", "--help"],
        vec!["help", "explore"],
    ] {
        let out = run(cwd.path(), &args, &mock.url());
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        let page = stdout(&out);
        for verb in [
            "start",
            "list",
            "show",
            "proposals",
            "accept",
            "reject",
            "cancel",
        ] {
            assert!(
                page.contains(&format!("luuna-tui explore {verb}")),
                "{page}"
            );
        }
    }
    assert!(mock.take().is_empty());
}

#[test]
fn explore_sends_the_shared_builders_body_once() {
    let cwd = tempfile::tempdir().unwrap();
    let mock = support::serve(|_| support::json(view("queued")));
    let out = run(
        cwd.path(),
        &[
            "explore",
            "walkthrough",
            "--area",
            "testing,config",
            "--repository",
            "app",
            "--no-follow",
            "--json",
        ],
        &mock.url(),
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let sent = mock.take();
    assert_eq!(
        sent.len(),
        1,
        "{:?}",
        sent.iter().map(|r| &r.path).collect::<Vec<_>>()
    );
    assert_eq!(sent[0].method, "POST");
    assert_eq!(sent[0].path, "/api/v1/projects/walkthrough/explorations");
    // The same literal packages/api-client/test/explore.test.ts asserts for explorationRequest.
    assert_eq!(
        sent[0].json(),
        json!({"areas": ["testing", "config"], "repositories": ["app"]})
    );
    assert_eq!(
        serde_json::from_str::<Value>(stdout(&out).trim()).unwrap()["id"],
        ID
    );
    // Budgets go through the same builder, and an unknown area is refused before any request.
    let out = run(
        cwd.path(),
        &[
            "explore",
            "start",
            "walkthrough",
            "--timeout",
            "120",
            "--max-explorers",
            "2",
            "--cost",
            "500000",
            "--max-tokens",
            "1000",
            "--key",
            "k-1",
            "--no-follow",
            "--json",
        ],
        &mock.url(),
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        mock.take()[0].json(),
        json!({"idempotency_key": "k-1", "budgets": {"max_explorers": 2, "timeout_seconds": 120, "cost_usd_micros": 500000, "max_tokens": 1000}})
    );
    let out = run(
        cwd.path(),
        &["explore", "walkthrough", "--area", "bogus", "--json"],
        &mock.url(),
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Unknown area bogus"));
    assert!(mock.take().is_empty());
}

#[test]
fn a_flag_after_explore_starts_on_the_current_folders_project() {
    let cwd = tempfile::tempdir().unwrap();
    let folder = cwd.path().canonicalize().unwrap();
    let checkout = folder.to_string_lossy().into_owned();
    let mock = support::serve(
        move |request| match request.path.trim_start_matches("/api/v1") {
            "/projects" if request.method == "GET" => support::json(json!([{"id": "here"}])),
            "/projects/here" => support::json(
                json!({"project": {"id": "here"}, "repositories": [{"repository_id": "app", "local_path": checkout}]}),
            ),
            _ => support::json(view("queued")),
        },
    );
    let out = run(
        &folder,
        &["explore", "--area", "testing", "--no-follow", "--json"],
        &mock.url(),
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let sent = mock.take();
    let post = sent.iter().find(|r| r.method == "POST").unwrap();
    assert_eq!(post.path, "/api/v1/projects/here/explorations");
    assert_eq!(post.json(), json!({"areas": ["testing"]}));
}

#[test]
fn following_stops_when_the_run_settles_and_prints_the_exploration() {
    let cwd = tempfile::tempdir().unwrap();
    let mock = support::serve(|request| {
        if request.path.ends_with("/stream") {
            let event = json!({"schema_version": "0.1", "event_id": "e1", "sequence": 1,
                "timestamp": "2026-12-01T10:00:00Z", "project_id": "walkthrough", "run_id": ID,
                "type": "run.completed", "payload": {}});
            return support::Reply {
                status: 200,
                content_type: "text/event-stream",
                body: format!("event: run_event\nid: 1\ndata: {event}\n\n"),
            };
        }
        if request.method == "POST" {
            return support::json(view("queued"));
        }
        support::json(view("completed"))
    });
    let out = run(
        cwd.path(),
        &["explore", "walkthrough", "--area", "testing"],
        &mock.url(),
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    assert!(
        text.contains(&format!("Exploration {ID} (completed)")),
        "{text}"
    );
    assert!(text.contains("check-1  check  app  open  python3 -m unittest (required, profile python) as check unit"), "{text}");
    assert!(text.contains("evidence: tests/test_main.py:1"), "{text}");
    assert!(
        text.contains("lu explore accept|reject walkthrough 3f2a91c0 <proposal>"),
        "{text}"
    );
    let paths: Vec<String> = mock
        .take()
        .iter()
        .map(|r| format!("{} {}", r.method, r.path))
        .collect();
    assert!(
        paths.contains(&format!("GET /api/v1/runs/{ID}/stream")),
        "{paths:?}"
    );
    assert_eq!(
        paths.last().unwrap(),
        &format!("GET /api/v1/projects/walkthrough/explorations/{ID}")
    );
}

#[test]
fn decisions_resolve_latest_and_refuse_agent_names_locally() {
    let cwd = tempfile::tempdir().unwrap();
    let mock = support::serve(|request| {
        if request.path.ends_with("/explorations") {
            let mut older = view("completed");
            older["id"] = json!("exploration-00000000-0000-4000-8000-000000000000");
            older["created_at"] = json!("2026-11-30T10:00:00.000Z");
            return support::json(json!([view("completed"), older]));
        }
        support::json(
            json!({"id": "check-1", "kind": "check", "status": "accepted",
            "decision": {"decision": "accepted", "by": "human:alice", "at": "t", "result": {"discovery_id": "explore-x-check-1"}}}),
        )
    });
    let out = run(
        cwd.path(),
        &[
            "explore",
            "accept",
            "walkthrough",
            "latest",
            "check-1",
            "--by",
            "alice",
            "--json",
        ],
        &mock.url(),
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let sent = mock.take();
    let post = sent.iter().find(|r| r.method == "POST").unwrap();
    assert_eq!(
        post.path,
        format!("/api/v1/projects/walkthrough/explorations/{ID}/proposals/check-1/accept")
    );
    assert_eq!(post.json(), json!({"by": "alice"}));
    // A short id names the same exploration; the default name is `developer`.
    let out = run(
        cwd.path(),
        &[
            "explore",
            "reject",
            "walkthrough",
            "3f2a91c0",
            "check-1",
            "--reason",
            "no",
        ],
        &mock.url(),
    );
    assert_eq!(out.status.code(), Some(0));
    let sent = mock.take();
    let post = sent.iter().find(|r| r.method == "POST").unwrap();
    assert!(post
        .path
        .ends_with(&format!("{ID}/proposals/check-1/reject")));
    assert_eq!(post.json(), json!({"by": "developer", "reason": "no"}));
    // An agent identity is refused before any request.
    let out = run(
        cwd.path(),
        &[
            "explore",
            "accept",
            "walkthrough",
            ID,
            "check-1",
            "--by",
            "agent:x",
        ],
        &mock.url(),
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("explicit human name"));
    assert!(mock.take().is_empty());
}
