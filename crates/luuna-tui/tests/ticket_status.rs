//! Closing, reopening and reconciling every ticket from the command line, and Home and the board
//! leaving closed tickets out unless `--closed` is given (ADR 0082). Against a loopback mock
//! runtime only.
mod support;
use serde_json::{json, Value};
use support::{json, run_client, serve, Reply, Request};

const TOKEN: &str = "test-token-0123456789";

fn ticket(id: &str, status: Option<&str>) -> Value {
    let mut ticket = json!({"schema_version":"0.1","id":id,"project_id":"p","revision":4,"source":"missions","title":format!("Ticket {id}"),"intent":"i","acceptance_criteria":["c"],"repository_ids":["app"],"created_at":"","updated_at":""});
    if let Some(status) = status {
        ticket["status"] = json!(status);
    }
    ticket
}

/// A runtime with one project, an open ticket, a blocked one and a closed one whose workflow failed.
fn runtime(request: &Request) -> Reply {
    let parts: Vec<&str> = request
        .path
        .trim_start_matches("/api/v1/")
        .split('/')
        .collect();
    match (request.method.as_str(), parts.as_slice()) {
        ("GET", ["health"]) => json(json!({"status":"ok"})),
        ("GET", ["projects"]) => json(json!([{"id":"p","name":"P","revision":1}])),
        ("GET", ["projects", "p"]) => json(
            json!({"project":{"id":"p","name":"P","revision":1},"repositories":[],"manifest":null}),
        ),
        ("GET", ["projects", "p", "baselines"]) => json(json!([])),
        ("GET", ["projects", "p", "tickets"]) => json(json!([
            ticket("ticket-a", None),
            ticket("ticket-b", Some("blocked")),
            ticket("ticket-c", Some("closed"))
        ])),
        ("GET", ["runs"]) => json(json!([{
            "id":"workflow-1","project_id":"p","state":"failed","revision":2,"created_at":"","updated_at":"1",
            "metadata":{"kind":"workflow","ticket_id":"ticket-c","plan_revision":1}
        }])),
        ("GET", ["runs", _, "events"]) => json(json!([])),
        ("GET", ["tickets", id]) => json(ticket(id, None)),
        ("POST", ["tickets", id, "close"]) => json(ticket(id, Some("closed"))),
        ("POST", ["tickets", id, "reopen"]) => json(ticket(id, None)),
        ("POST", ["tickets", id, "reconcile"]) => json(ticket(id, None)),
        ("POST", ["projects", "p", "tickets", "reconcile"]) => json(json!({
            "project_id":"p",
            "reconciled":[{"ticket_id":"ticket-c","previous_revision":3,"revision":4,"status":"closed"}],
            "unchanged":2,
            "failed":[{"ticket_id":"ticket-d","revision":1,"reason":"Missions ticket metadata is invalid"}]
        })),
        _ => support::status(404, r#"{"error":"not found"}"#),
    }
}

fn client(argv: &[&str], mock: &support::Mock) -> (i32, String, String) {
    let directory = tempfile::tempdir().unwrap();
    run_client(argv, &mock.url(), Some(TOKEN), "", directory.path())
}

#[test]
fn health_and_empty_home_use_the_running_runtimes_readiness() {
    for ready in [false, true] {
        let readiness = if ready {
            "ok"
        } else {
            "no default provider/model: set provider and model in runtime.json under LUUNA_DATA_DIR, or set LUUNA_PI_PROVIDER and LUUNA_PI_MODEL, then restart the runtime"
        };
        let mock = serve(move |request| match request.path.as_str() {
            "/health" | "/api/v1/health" => json(json!({"status":readiness})),
            "/api/v1/projects" | "/api/v1/runs" => json(json!([])),
            _ => support::status(404, r#"{"error":"not found"}"#),
        });
        let (code, out, err) = client(&["health", "--json"], &mock);
        assert_eq!(code, 0, "{err}");
        let health: Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(health["status"], readiness);

        let (code, out, err) = client(&["home", "--json"], &mock);
        assert_eq!(code, 0, "{err}");
        let home: Value = serde_json::from_str(out.trim()).unwrap();
        let blockers = home["blockers"].as_array().unwrap();
        if ready {
            assert!(blockers.is_empty(), "{home}");
        } else {
            assert_eq!(blockers.len(), 1, "{home}");
            assert_eq!(blockers[0]["kind"], "runtime");
            assert_eq!(blockers[0]["detail"], readiness);
        }
        assert!(mock
            .take()
            .iter()
            .any(|request| request.path.ends_with("/health")));
    }
}

#[test]
fn close_and_reopen_send_the_revision_and_a_reason_only_when_given() {
    let mock = serve(runtime);
    let (code, out, err) = client(
        &[
            "close-ticket",
            "ticket-a",
            "--revision",
            "4",
            "--reason",
            "  Shipped  ",
            "--json",
        ],
        &mock,
    );
    assert_eq!(code, 0, "{err}");
    let requests = mock.take();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("POST", "/api/v1/tickets/ticket-a/close")
    );
    assert_eq!(
        requests[0].json(),
        json!({"expected_revision":4,"reason":"Shipped"})
    );
    assert_eq!(
        serde_json::from_str::<Value>(out.trim()).unwrap()["status"],
        "closed"
    );
    // Without --revision the ticket is read first; a blank reason is not sent.
    let (code, out, err) = client(
        &["tickets", "reopen-ticket", "ticket-a", "--reason", "   "],
        &mock,
    );
    assert_eq!(code, 0, "{err}");
    let requests = mock.take();
    assert_eq!(
        requests
            .iter()
            .map(|r| format!("{} {}", r.method, r.path))
            .collect::<Vec<_>>(),
        [
            "GET /api/v1/tickets/ticket-a",
            "POST /api/v1/tickets/ticket-a/reopen"
        ]
    );
    assert_eq!(requests[1].json(), json!({"expected_revision":4}));
    assert!(out.contains("Ticket ticket-a"), "{out}");
    let (code, out, _) = client(&["close-ticket", "ticket-a", "--revision", "4"], &mock);
    assert_eq!(code, 0);
    assert!(
        out.contains("[closed]"),
        "the status leads the triage: {out}"
    );
    mock.take();
}

#[test]
fn an_over_long_reason_is_refused_before_anything_is_sent() {
    let mock = serve(runtime);
    let reason = "x".repeat(1001);
    for verb in ["close-ticket", "reopen-ticket"] {
        let (code, _, err) = client(&[verb, "ticket-a", "--reason", &reason], &mock);
        assert_ne!(code, 0, "{verb}");
        assert!(err.contains("at most 1000"), "{verb}: {err}");
    }
    assert!(mock.take().is_empty());
    let (code, _, err) = client(
        &[
            "close-ticket",
            "ticket-a",
            "--revision",
            "4",
            "--reason",
            &"é".repeat(500),
        ],
        &mock,
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(mock.take().len(), 1);
}

/// luuna-31d3: `lu tickets reconcile <ticket> --restore-envelope` is the repair an invalid
/// envelope names; the flag is sent only when given.
#[test]
fn reconcile_sends_restore_envelope_only_when_asked() {
    let mock = serve(runtime);
    let (code, _, err) = client(
        &[
            "tickets",
            "reconcile",
            "ticket-a",
            "--revision",
            "4",
            "--restore-envelope",
        ],
        &mock,
    );
    assert_eq!(code, 0, "{err}");
    let requests = mock.take();
    assert_eq!(
        (requests.len(), requests[0].path.as_str()),
        (1, "/api/v1/tickets/ticket-a/reconcile")
    );
    assert_eq!(
        requests[0].json(),
        json!({"expected_revision":4,"restore_envelope":true})
    );
    let (code, _, err) = client(&["reconcile-ticket", "ticket-a", "--revision", "4"], &mock);
    assert_eq!(code, 0, "{err}");
    assert_eq!(mock.take()[0].json(), json!({"expected_revision":4}));
}

#[test]
fn reconcile_all_posts_once_for_the_project_and_lists_what_changed() {
    let mock = serve(runtime);
    let (code, out, err) = client(&["reconcile-tickets", "p", "--json"], &mock);
    assert_eq!(code, 0, "{err}");
    let requests = mock.take();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("POST", "/api/v1/projects/p/tickets/reconcile")
    );
    assert_eq!(
        serde_json::from_str::<Value>(out.trim()).unwrap()["unchanged"],
        2
    );
    let (code, out, err) = client(&["tickets", "reconcile-all", "p"], &mock);
    assert_eq!(code, 0, "{err}");
    assert_eq!(mock.take().len(), 1);
    assert!(
        out.starts_with("p: 1 ticket(s) reconciled, 2 unchanged, 1 failed"),
        "{out}"
    );
    assert!(out.contains("r3 -> r4  closed"), "{out}");
    assert!(
        out.contains("failed: Missions ticket metadata is invalid"),
        "{out}"
    );
}

fn board(argv: &[&str]) -> Vec<Value> {
    let mock = serve(runtime);
    let (code, out, err) = client(argv, &mock);
    assert_eq!(code, 0, "{err}");
    let board: Value = serde_json::from_str(out.trim()).unwrap();
    board["columns"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|column| column["cards"].as_array().unwrap().clone())
        .collect()
}

#[test]
fn the_board_leaves_closed_tickets_out_unless_asked() {
    let cards = board(&["board", "--json"]);
    let ids: Vec<&str> = cards
        .iter()
        .map(|card| card["ticket_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["ticket-a", "ticket-b"]);
    assert!(cards[0].get("status").is_none());
    assert_eq!(cards[1]["status"], "blocked");
    let all = board(&["board", "--closed", "--json"]);
    let closed = all
        .iter()
        .find(|card| card["ticket_id"] == "ticket-c")
        .expect("--closed shows the closed ticket");
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["state"], "failed");
    assert_eq!(
        luuna_tui::projections::next_step(closed),
        "Closed: reopen first"
    );
}

fn home(argv: &[&str]) -> Value {
    let mock = serve(runtime);
    let (code, out, err) = client(argv, &mock);
    assert_eq!(code, 0, "{err}");
    serde_json::from_str(out.trim()).unwrap()
}

#[test]
fn home_counts_only_tickets_that_are_not_closed_unless_asked() {
    let summary = home(&["home", "--json"]);
    assert_eq!(summary["projects"][0]["tickets"], 2);
    assert_eq!(summary["blockers"], json!([]));
    let all = home(&["home", "--closed", "--json"]);
    assert_eq!(all["projects"][0]["tickets"], 3);
    assert_eq!(all["blockers"][0]["ticket_id"], "ticket-c");
}
