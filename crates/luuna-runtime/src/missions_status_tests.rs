//! Ticket status, closing and reopening through Missions, reconciling every ticket of a
//! project (ADR 0082), and reconciling before work and restoring an intent envelope (luuna-31d3). Native Missions on disposable private stores: no Bun, no network, no
//! developer checkout, synthetic records only.
use super::*;
use crate::RuntimeConfig;
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use luuna_domain::{DirtyState, RepositoryIdentity, RepositoryObservation, SCHEMA_VERSION};
use tower::ServiceExt;

const PROJECT: &str = "missions-fixture";

fn config(path: &std::path::Path) -> RuntimeConfig {
    RuntimeConfig {
        data_dir: path.join("private"),
        pi_program: "node".into(),
        git_program: "git".into(),
        pi_launcher_args: vec![],
        provider: None,
        model: None,
        token: "synthetic-missions-token-at-least-32-bytes".into(),
        max_run_seconds: 10,
    }
}

fn legacy(id: &str) -> Ticket {
    Ticket {
        schema_version: SCHEMA_VERSION.into(),
        id: id.into(),
        project_id: PROJECT.into(),
        revision: 1,
        source: TicketSource::LuunaSqliteTemporary,
        title: format!("Fixture {id}"),
        intent: "Implement the test feature".into(),
        acceptance_criteria: vec!["The isolated check passes".into()],
        repository_ids: vec!["app".into()],
        purpose: luuna_domain::TicketPurpose::Feature,
        ticket_type: Default::default(),
        priority: DEFAULT_TICKET_PRIORITY,
        labels: vec![],
        status: Default::default(),
        created_at: "2026-12-01T00:00:00.000Z".into(),
        updated_at: "2026-12-01T00:00:00.000Z".into(),
    }
}

/// A registered project, not yet enabled.
fn registered(directory: &tempfile::TempDir) -> AppState {
    let state = AppState::open(config(directory.path()))
        .unwrap()
        .without_components();
    let observation = RepositoryObservation {
        local_path: state
            .config
            .data_dir
            .join("unused-developer-root")
            .to_string_lossy()
            .into_owned(),
        identity: RepositoryIdentity {
            remote: Some("https://example.invalid/test.git".into()),
            push_remote: None,
            root_commits: vec!["1".repeat(40)],
            shallow: false,
        },
        head_commit: "1".repeat(40),
        branch: Some("main".into()),
        remote_default_branch: None,
        local_branches: vec!["main".into()],
        dirty: DirtyState::default(),
        git_version: "git version 2.43.0".into(),
        observed_at: "2026-12-01T00:00:00Z".into(),
    };
    state
        .store
        .lock()
        .unwrap()
        .register_project(PROJECT, "Fixture", &[("app".into(), observation)])
        .unwrap();
    state
}

/// A project with components enabled on a fresh private Missions store.
async fn enabled(directory: &tempfile::TempDir) -> AppState {
    let state = registered(directory);
    state
        .store
        .lock()
        .unwrap()
        .begin_component_enable(PROJECT)
        .unwrap();
    call(&state, PROJECT, &["init".into()]).await.unwrap();
    state
        .store
        .lock()
        .unwrap()
        .finish_component_enable(PROJECT)
        .unwrap();
    state
}

/// One ticket delivered to Missions, at revision 1.
async fn delivered(state: &AppState, id: &str) -> Ticket {
    let (ticket, created) = create_projection(state, &legacy(id), &format!("key-{id}"))
        .await
        .unwrap();
    assert!(created);
    assert_eq!(ticket.source, TicketSource::Missions);
    ticket
}

async fn run(state: &AppState, args: &[&str]) -> Value {
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    call(state, PROJECT, &args).await.unwrap()
}

async fn issue_of(state: &AppState, ticket: &Ticket) -> String {
    source(state, ticket).await.unwrap()["source_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn show(state: &AppState, issue: &str) -> Value {
    run(state, &["show", issue]).await["issue"].clone()
}

/// The managed Missions issues file: what a write would change.
fn issues_file(state: &AppState) -> Vec<u8> {
    let path = integrations::workspace(state, PROJECT)
        .unwrap()
        .path()
        .join(".luuna/missions/issues.jsonl");
    std::fs::read(path).unwrap()
}

fn stored(state: &AppState, id: &str) -> Ticket {
    state.store.lock().unwrap().get_ticket(id).unwrap().unwrap()
}

fn events(state: &AppState, kind: &str) -> Vec<Value> {
    state
        .store
        .lock()
        .unwrap()
        .project_events_after(PROJECT, 0)
        .unwrap()
        .into_iter()
        .filter(|event| event.event_type == kind)
        .map(|event| event.payload)
        .collect()
}

fn integrated_publication(ticket: &Ticket) -> luuna_storage::PublicationRecord {
    serde_json::from_value(json!({
        "schema_version": SCHEMA_VERSION,
        "run_id": "publication-fixture",
        "project_id": ticket.project_id,
        "ticket_id": ticket.id,
        "candidate_hash": "sha256:fixture",
        "idempotency_key": "fixture",
        "publication_state": "integrated",
        "created_at": ticket.created_at,
        "updated_at": ticket.updated_at,
        "repositories": {"app": {
            "branch": "luuna/fixture",
            "commit": "1".repeat(40),
            "remote": "https://github.com/test/app.git",
            "owner": "test",
            "repo": "app",
            "base_branch": "main",
            "push": "done",
            "pull_request_step": "done",
            "pull_request": {"number": 139, "url": "https://github.com/test/app/pull/139"},
            "merge": {"merged": true}
        }}
    }))
    .unwrap()
}

#[tokio::test]
async fn integrated_publication_closes_once_across_overlapping_calls_and_restart() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    let publication = integrated_publication(&ticket);
    let close = crate::publication::close_integrated_ticket;
    let (first, second) = tokio::join!(close(&state, &publication), close(&state, &publication));
    first.unwrap();
    second.unwrap();
    let closed = stored(&state, &ticket.id);
    assert_eq!(closed.status, TicketStatus::Closed);
    assert_eq!(closed.revision, ticket.revision + 1);
    let source = show(&state, &issue).await;
    assert_eq!(
        source["closeReason"],
        "https://github.com/test/app/pull/139"
    );
    let bytes = issues_file(&state);
    assert_eq!(events(&state, "ticket.closed").len(), 1);
    assert_eq!(
        events(&state, "ticket.closed")[0]["reason"],
        source["closeReason"]
    );
    assert!(ensure_current(&state, &closed).await.is_err());
    drop(state);
    let restarted = AppState::open(config(directory.path()))
        .unwrap()
        .without_components();
    close(&restarted, &publication).await.unwrap();
    assert_eq!(stored(&restarted, &ticket.id), closed);
    assert_eq!(show(&restarted, &issue).await, source);
    assert_eq!(issues_file(&restarted), bytes);
    assert_eq!(events(&restarted, "ticket.closed").len(), 1);
}

#[tokio::test]
async fn integration_close_recovers_when_the_source_was_already_written() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    let publication = integrated_publication(&ticket);
    // A crash after Missions close but before runtime reconciliation.
    run(&state, &["close", &issue, "--reason=Human reason"]).await;
    let source = show(&state, &issue).await;
    let bytes = issues_file(&state);
    crate::publication::close_integrated_ticket(&state, &publication)
        .await
        .unwrap();
    assert_eq!(issues_file(&state), bytes);
    assert_eq!(show(&state, &issue).await, source);
    assert_eq!(stored(&state, &ticket.id).status, TicketStatus::Closed);
    assert_eq!(stored(&state, &ticket.id).revision, 2);
    assert_eq!(events(&state, "ticket.closed").len(), 1);
}

#[tokio::test]
async fn failed_integration_close_can_be_retried() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let publication = integrated_publication(&ticket);
    let path = integrations::workspace(&state, PROJECT)
        .unwrap()
        .path()
        .join(".luuna/missions/issues.jsonl");
    let backup = path.with_extension("backup");
    std::fs::rename(&path, &backup).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(
        crate::publication::close_integrated_ticket(&state, &publication)
            .await
            .is_err()
    );
    assert_eq!(stored(&state, &ticket.id), ticket);
    assert!(events(&state, "ticket.closed").is_empty());
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&backup, &path).unwrap();
    crate::publication::close_integrated_ticket(&state, &publication)
        .await
        .unwrap();
    assert_eq!(stored(&state, &ticket.id).status, TicketStatus::Closed);
    assert_eq!(events(&state, "ticket.closed").len(), 1);
}

#[tokio::test]
async fn incomplete_or_unmerged_publications_do_not_close() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let bytes = issues_file(&state);
    let mut publication = integrated_publication(&ticket);
    publication.publication_state = luuna_domain::PublicationState::PrOpen;
    // CI success is not merge evidence; nor is a partial multi-repo merge.
    let mut other = publication.repositories["app"].clone();
    other.merge.merged = false;
    other.ci.state = luuna_storage::CiState::Success;
    publication.repositories.insert("other".into(), other);
    crate::publication::close_integrated_ticket(&state, &publication)
        .await
        .unwrap();
    publication.publication_state = luuna_domain::PublicationState::Integrated;
    publication
        .repositories
        .get_mut("app")
        .unwrap()
        .pull_request = None;
    crate::publication::close_integrated_ticket(&state, &publication)
        .await
        .unwrap();
    assert_eq!(stored(&state, &ticket.id), ticket);
    assert_eq!(issues_file(&state), bytes);
    assert!(events(&state, "ticket.closed").is_empty());
}

#[tokio::test]
async fn an_external_close_is_projected_and_planning_stays_refused() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    assert_eq!(ticket.status, TicketStatus::Open);
    ensure_current(&state, &ticket).await.unwrap();
    let issue = issue_of(&state, &ticket).await;
    run(&state, &["update", &issue, "--status=closed"]).await;
    let closed = reconcile(&state, &ticket, 1).await.unwrap();
    assert_eq!(closed.status, TicketStatus::Closed);
    assert_eq!(closed.revision, 2);
    assert_eq!(
        ensure_current(&state, &closed).await.unwrap_err().0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn a_ticket_reconciled_before_the_status_existed_advances_once() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    run(&state, &["close", &issue]).await;
    // What a runtime without ADR 0082 stored: the current fingerprint, no status.
    let (binding, _, _, hash) = current(&state, &ticket).await.unwrap();
    let old = state
        .store
        .lock()
        .unwrap()
        .reconcile_missions_ticket(&ticket, 1, binding.source_id.as_deref().unwrap(), &hash)
        .unwrap();
    assert_eq!((old.revision, old.status), (2, TicketStatus::Open));
    let backfilled = reconcile(&state, &old, 2).await.unwrap();
    assert_eq!(backfilled.revision, 3);
    assert_eq!(backfilled.status, TicketStatus::Closed);
    let again = reconcile(&state, &backfilled, 3).await.unwrap();
    assert_eq!(again, backfilled);
}

#[tokio::test]
async fn in_progress_and_blocked_are_projected_from_the_source() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    // Not --claim, which reads the user's name.
    run(&state, &["update", &issue, "--status=in_progress"]).await;
    let working = reconcile(&state, &ticket, 1).await.unwrap();
    assert_eq!(working.status, TicketStatus::InProgress);
    let blocker = run(&state, &["create", "--title=External dependency"]).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    run(&state, &["block", &issue, "--by", &blocker]).await;
    let blocked = reconcile(&state, &working, 2).await.unwrap();
    assert_eq!(blocked.status, TicketStatus::Blocked);
    assert_eq!(blocked.revision, 3);
    run(&state, &["update", &blocker, "--status=closed"]).await;
    let unblocked = reconcile(&state, &blocked, 3).await.unwrap();
    assert_eq!(unblocked.status, TicketStatus::InProgress);
    assert_eq!(unblocked.revision, 4);
    ensure_current(&state, &unblocked).await.unwrap();
}

#[tokio::test]
async fn closing_and_reopening_go_through_missions_with_the_reason() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    let closed = change_status(&state, &ticket, 1, StatusChange::Close, Some(" Shipped "))
        .await
        .unwrap();
    assert_eq!(closed.status, TicketStatus::Closed);
    assert_eq!(closed.revision, 2);
    assert_eq!(stored(&state, "ticket-a"), closed);
    let record = show(&state, &issue).await;
    assert_eq!(record["status"], "closed");
    assert_eq!(record["closeReason"], "Shipped");
    assert_eq!(
        events(&state, "ticket.closed"),
        vec![json!({
            "ticket_id": "ticket-a", "previous_revision": 1, "revision": 2,
            "source_id": issue, "status": "closed", "reason": "Shipped"
        })]
    );
    assert_eq!(
        ensure_current(&state, &closed).await.unwrap_err().0,
        StatusCode::CONFLICT
    );
    let reopened = change_status(&state, &closed, 2, StatusChange::Reopen, None)
        .await
        .unwrap();
    assert_eq!(reopened.status, TicketStatus::Open);
    assert_eq!(reopened.revision, 3);
    let record = show(&state, &issue).await;
    assert_eq!(record["status"], "open");
    assert!(record.get("closeReason").is_none_or(|reason| reason == ""));
    assert_eq!(
        events(&state, "ticket.reopened"),
        vec![json!({
            "ticket_id": "ticket-a", "previous_revision": 2, "revision": 3,
            "source_id": issue, "status": "open"
        })]
    );
    ensure_current(&state, &reopened).await.unwrap();
}

#[tokio::test]
async fn reopening_a_closed_ticket_with_an_open_blocker_projects_blocked() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    let blocker = run(&state, &["create", "--title=External dependency"]).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    run(&state, &["block", &issue, "--by", &blocker]).await;
    let blocked = reconcile(&state, &ticket, 1).await.unwrap();
    assert_eq!(
        (blocked.revision, blocked.status),
        (2, TicketStatus::Blocked)
    );
    let closed = change_status(&state, &blocked, 2, StatusChange::Close, Some("Paused"))
        .await
        .unwrap();
    assert_eq!((closed.revision, closed.status), (3, TicketStatus::Closed));
    // Missions close clears its dependents' blockers, never its own.
    let reopened = change_status(&state, &closed, 3, StatusChange::Reopen, None)
        .await
        .unwrap();
    assert_eq!(reopened.status, TicketStatus::Blocked);
    assert_eq!(reopened.revision, 4);
    let record = show(&state, &issue).await;
    assert_eq!(record["status"], "open");
    assert_eq!(record["blockedBy"], json!([blocker]));
    let reopened_events = events(&state, "ticket.reopened");
    assert_eq!(reopened_events.len(), 1);
    assert_eq!(reopened_events[0]["status"], "blocked");
    assert!(reopened_events[0].get("reason").is_none());
}

#[tokio::test]
async fn reopening_an_in_progress_source_writes_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    run(&state, &["update", &issue, "--status=in_progress"]).await;
    let working = reconcile(&state, &ticket, 1).await.unwrap();
    let before = issues_file(&state);
    let updated_at = show(&state, &issue).await["updatedAt"].clone();
    let same = change_status(&state, &working, 2, StatusChange::Reopen, Some("Again"))
        .await
        .unwrap();
    assert_eq!(same, working);
    assert_eq!(same.status, TicketStatus::InProgress);
    assert_eq!(issues_file(&state), before);
    assert_eq!(show(&state, &issue).await["updatedAt"], updated_at);
    assert!(events(&state, "ticket.reopened").is_empty());
}

#[tokio::test]
async fn closing_a_closed_source_writes_nothing_and_reconciles() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    run(&state, &["close", &issue, "--reason=Done elsewhere"]).await;
    let before = issues_file(&state);
    let closed_at = show(&state, &issue).await["closedAt"].clone();
    let closed = change_status(&state, &ticket, 1, StatusChange::Close, Some("Shipped"))
        .await
        .unwrap();
    assert_eq!((closed.revision, closed.status), (2, TicketStatus::Closed));
    assert_eq!(issues_file(&state), before);
    let record = show(&state, &issue).await;
    assert_eq!(record["closedAt"], closed_at);
    assert_eq!(record["closeReason"], "Done elsewhere");
    // Luuna's projection moved into closed here, so the close is recorded once.
    assert_eq!(events(&state, "ticket.closed").len(), 1);
    let again = change_status(&state, &closed, 2, StatusChange::Close, None)
        .await
        .unwrap();
    assert_eq!(again, closed);
    assert_eq!(issues_file(&state), before);
    assert_eq!(events(&state, "ticket.closed").len(), 1);
}

#[tokio::test]
async fn stale_revisions_and_legacy_projects_are_refused() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let before = issues_file(&state);
    for change in [StatusChange::Close, StatusChange::Reopen] {
        assert_eq!(
            change_status(&state, &ticket, 2, change, None)
                .await
                .unwrap_err()
                .0,
            StatusCode::CONFLICT
        );
    }
    assert_eq!(issues_file(&state), before);
    let legacy_directory = tempfile::tempdir().unwrap();
    let legacy_state = registered(&legacy_directory);
    let (local, _) = legacy_state
        .store
        .lock()
        .unwrap()
        .create_ticket(&legacy("ticket-l"), "key-l")
        .unwrap();
    for change in [StatusChange::Close, StatusChange::Reopen] {
        let refusal = change_status(&legacy_state, &local, 1, change, None)
            .await
            .unwrap_err();
        assert_eq!(refusal.0, StatusCode::CONFLICT);
        assert!(refusal.1.contains("enable components"), "{}", refusal.1);
    }
    assert_eq!(
        reconcile_all(&legacy_state, PROJECT).await.unwrap_err().0,
        StatusCode::CONFLICT
    );
    assert_eq!(stored(&legacy_state, "ticket-l"), local);
}

#[tokio::test]
async fn reasons_are_refused_before_any_write() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let before = issues_file(&state);
    for reason in [
        "x".repeat(luuna_domain::MAX_TICKET_STATUS_REASON_BYTES + 1),
        "a\nb".into(),
        "a\u{7}".into(),
    ] {
        let refusal = change_status(&state, &ticket, 1, StatusChange::Close, Some(&reason))
            .await
            .unwrap_err();
        assert_eq!(refusal.0, StatusCode::UNPROCESSABLE_ENTITY, "{reason:?}");
        assert_eq!(issues_file(&state), before);
        assert_eq!(stored(&state, "ticket-a").revision, 1);
    }
    // The reason is checked first, even where the change itself would be refused.
    let legacy_directory = tempfile::tempdir().unwrap();
    let legacy_state = registered(&legacy_directory);
    let (local, _) = legacy_state
        .store
        .lock()
        .unwrap()
        .create_ticket(&legacy("ticket-l"), "key-l")
        .unwrap();
    assert_eq!(
        change_status(&legacy_state, &local, 1, StatusChange::Close, Some("a\nb"))
            .await
            .unwrap_err()
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test]
async fn reconcile_all_reports_each_ticket_and_goes_past_a_failure() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let closed = delivered(&state, "ticket-a").await;
    let _unchanged = delivered(&state, "ticket-b").await;
    let broken = delivered(&state, "ticket-c").await;
    run(&state, &["close", &issue_of(&state, &closed).await]).await;
    let broken_issue = issue_of(&state, &broken).await;
    run(
        &state,
        &[
            "update",
            &broken_issue,
            "--description=not a Luuna envelope",
        ],
    )
    .await;
    let summary = reconcile_all(&state, PROJECT).await.unwrap();
    assert_eq!(summary["project_id"], PROJECT);
    assert_eq!(
        summary["reconciled"],
        json!([{"ticket_id": "ticket-a", "previous_revision": 1, "revision": 2, "status": "closed"}])
    );
    assert_eq!(summary["unchanged"], 1);
    let failed = summary["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["ticket_id"], "ticket-c");
    assert_eq!(failed[0]["revision"], 1);
    assert!(failed[0]["reason"].as_str().is_some_and(|r| !r.is_empty()));
    assert_eq!(stored(&state, "ticket-a").status, TicketStatus::Closed);
    // A second run finds nothing new; the broken envelope still fails on its own.
    let again = reconcile_all(&state, PROJECT).await.unwrap();
    assert_eq!(again["reconciled"], json!([]));
    assert_eq!(again["unchanged"], 2);
    assert_eq!(again["failed"].as_array().unwrap().len(), 1);
}

async fn send(
    state: &AppState,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {}", state.config.token));
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let body = body.map_or_else(Body::empty, |value| Body::from(value.to_string()));
    let response = crate::router(state.clone())
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 256 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn the_routes_close_reopen_and_reconcile_every_ticket() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    delivered(&state, "ticket-a").await;
    let unauthenticated = crate::router(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/tickets/ticket-a/close")
                .header("content-type", "application/json")
                .body(Body::from(json!({"expected_revision": 1}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
    let close = "/api/v1/tickets/ticket-a/close";
    let (status, _) = send(
        &state,
        "POST",
        close,
        Some(json!({"expected_revision": 1, "unknown": true})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, body) = send(
        &state,
        "POST",
        close,
        Some(json!({"expected_revision": 1, "reason": "x".repeat(1001)})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["error"].as_str().unwrap().contains("1000 bytes"));
    assert_eq!(stored(&state, "ticket-a").revision, 1);
    let (status, closed) = send(
        &state,
        "POST",
        close,
        Some(json!({"expected_revision": 1, "reason": "Shipped"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (closed["status"].clone(), closed["revision"].clone()),
        (json!("closed"), json!(2))
    );
    let (status, listed) = send(
        &state,
        "GET",
        &format!("/api/v1/projects/{PROJECT}/tickets"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed[0]["status"], "closed");
    let (status, reopened) = send(
        &state,
        "POST",
        "/api/v1/tickets/ticket-a/reopen",
        Some(json!({"expected_revision": 2})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        reopened.get("status").is_none(),
        "open is omitted: {reopened}"
    );
    assert_eq!(reopened["revision"], 3);
    let (status, missing) = send(
        &state,
        "POST",
        "/api/v1/tickets/ticket-missing/reopen",
        Some(json!({"expected_revision": 1})),
    )
    .await;
    assert_eq!(
        (status, missing["error"].clone()),
        (StatusCode::NOT_FOUND, json!("ticket not found"))
    );
    let (status, summary) = send(
        &state,
        "POST",
        &format!("/api/v1/projects/{PROJECT}/tickets/reconcile"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        summary,
        json!({"project_id": PROJECT, "reconciled": [], "unchanged": 1, "failed": []})
    );
    let (status, _) = send(
        &state,
        "POST",
        "/api/v1/projects/no-such-project/tickets/reconcile",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[test]
fn a_close_is_a_store_write() {
    assert!(crate::stores::WRITES.contains(&"close"));
}

/// luuna-31d3: work reconciles an outside edit first instead of refusing it after it ran.
#[tokio::test]
async fn work_reconciles_an_outside_edit_first_and_refuses_a_closed_ticket_before_running() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    // Nothing changed: the ticket stays at its revision.
    assert_eq!(
        reconcile_before_work(&state, &ticket).await.unwrap(),
        ticket
    );
    run(&state, &["update", &issue, "--status=in_progress"]).await;
    assert_eq!(
        ensure_current(&state, &ticket).await.unwrap_err().0,
        StatusCode::CONFLICT,
        "the outside edit is what work used to refuse"
    );
    let current = reconcile_before_work(&state, &ticket).await.unwrap();
    assert_eq!(current.revision, 2);
    assert!(current.same_content(&ticket));
    assert_eq!(stored(&state, &ticket.id), current);
    ensure_current(&state, &current).await.unwrap();
    run(
        &state,
        &["update", &issue, "--title=Fixture renamed outside"],
    )
    .await;
    let renamed = reconcile_before_work(&state, &current).await.unwrap();
    assert_eq!(
        (renamed.revision, renamed.title.as_str()),
        (3, "Fixture renamed outside")
    );
    run(&state, &["update", &issue, "--status=closed"]).await;
    let ApiError(status, reason) = reconcile_before_work(&state, &renamed).await.unwrap_err();
    assert_eq!(status, StatusCode::CONFLICT, "{reason}");
    assert!(reason.contains("closed"), "{reason}");
}

/// luuna-31d3: an invalid envelope names its repair, and the repair restores it.
#[tokio::test]
async fn a_rewritten_description_is_restored_as_the_tickets_envelope() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    run(
        &state,
        &[
            "update",
            &issue,
            "--description=Print the greeting in French.",
        ],
    )
    .await;
    let ApiError(status, reason) = reconcile(&state, &ticket, 1).await.unwrap_err();
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        reason.contains("lu tickets reconcile ticket-a --restore-envelope"),
        "{reason}"
    );
    let ApiError(status, _) = restore_envelope(&state, &ticket, 2).await.unwrap_err();
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a stale revision writes nothing"
    );
    let restored = restore_envelope(&state, &ticket, 1).await.unwrap();
    assert_eq!(restored.revision, 2);
    assert_eq!(restored.intent, "Print the greeting in French.");
    assert_eq!(restored.acceptance_criteria, ticket.acceptance_criteria);
    assert_eq!(restored.repository_ids, ticket.repository_ids);
    let envelope: Value =
        serde_json::from_str(show(&state, &issue).await["description"].as_str().unwrap()).unwrap();
    assert_eq!(envelope["ticket_id"], "ticket-a");
    assert_eq!(envelope["intent"], "Print the greeting in French.");
    ensure_current(&state, &restored).await.unwrap();
    // A valid envelope is left alone: the repair only reconciles.
    let bytes = issues_file(&state);
    assert_eq!(
        restore_envelope(&state, &restored, 2).await.unwrap(),
        restored
    );
    assert_eq!(issues_file(&state), bytes);
}

#[tokio::test]
async fn a_damaged_envelope_is_rewritten_from_the_last_projection() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    run(
        &state,
        &[
            "update",
            &issue,
            r#"--description={"luuna_ticket_schema":1,"ticket_id":"ticket-a"}"#,
        ],
    )
    .await;
    let restored = restore_envelope(&state, &ticket, 1).await.unwrap();
    assert_eq!(restored.revision, 2);
    assert!(restored.same_content(&ticket), "{restored:?}");
}

#[tokio::test]
async fn an_envelope_that_no_longer_parses_keeps_the_projected_intent() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    let envelope = json!({"luuna_ticket_schema": 1, "ticket_id": "ticket-a", "project_id": PROJECT,
        "intent": ticket.intent, "acceptance_criteria": ticket.acceptance_criteria,
        "repository_ids": ticket.repository_ids})
    .to_string();
    for damaged in [
        envelope.trim_end_matches('}').to_owned(),
        format!("{},}}", envelope.trim_end_matches('}')),
    ] {
        run(
            &state,
            &["update", &issue, &format!("--description={damaged}")],
        )
        .await;
        let current = stored(&state, "ticket-a");
        let restored = restore_envelope(&state, &current, current.revision)
            .await
            .unwrap();
        assert_eq!(restored.intent, ticket.intent, "{damaged}");
        assert!(restored.same_content(&ticket), "{restored:?}");
    }
    let foreign = envelope.replace("ticket-a", "ticket-b");
    run(
        &state,
        &[
            "update",
            &issue,
            &format!("--description={}", foreign.trim_end_matches('}')),
        ],
    )
    .await;
    let bytes = issues_file(&state);
    let current = stored(&state, "ticket-a");
    let ApiError(status, reason) = restore_envelope(&state, &current, current.revision)
        .await
        .unwrap_err();
    assert_eq!(status, StatusCode::CONFLICT, "{reason}");
    assert!(reason.contains("bound elsewhere"), "{reason}");
    assert_eq!(issues_file(&state), bytes);
}

#[tokio::test]
async fn an_intact_envelope_is_never_rewritten_when_other_metadata_fails() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    let edited = json!({"luuna_ticket_schema": 1, "ticket_id": "ticket-a", "project_id": PROJECT,
        "intent": "An intent edited outside Luuna", "acceptance_criteria": ticket.acceptance_criteria,
        "repository_ids": ticket.repository_ids});
    run(
        &state,
        &["update", &issue, &format!("--description={edited}")],
    )
    .await;
    // Missions' CLI caps labels itself, so the edit Luuna refuses is written
    // straight into the store, as a hand edit or a sync would.
    let path = integrations::workspace(&state, PROJECT)
        .unwrap()
        .path()
        .join(".luuna/missions/issues.jsonl");
    let lines = std::fs::read_to_string(&path).unwrap();
    let lines = lines
        .lines()
        .map(|line| {
            let mut record: Value = serde_json::from_str(line).unwrap();
            if record["id"] == issue.as_str() {
                let labels = record["labels"].as_array_mut().unwrap();
                labels.extend((0..17).map(|n| json!(format!("l{n}"))));
            }
            record.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&path, format!("{lines}\n")).unwrap();
    let bytes = issues_file(&state);
    let error = restore_envelope(&state, &ticket, 1).await.unwrap_err();
    assert_ne!(error.0, StatusCode::OK, "{}", error.1);
    assert_eq!(
        issues_file(&state),
        bytes,
        "the edited envelope was rewritten"
    );
    assert_eq!(stored(&state, "ticket-a").revision, 1);
}

#[tokio::test]
async fn an_envelope_of_another_ticket_is_never_overwritten() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    let foreign = json!({"luuna_ticket_schema": 1, "ticket_id": "ticket-b", "project_id": PROJECT,
        "intent": "Another ticket", "acceptance_criteria": ["x"], "repository_ids": ["app"]});
    run(
        &state,
        &["update", &issue, &format!("--description={foreign}")],
    )
    .await;
    let bytes = issues_file(&state);
    let ApiError(status, reason) = restore_envelope(&state, &ticket, 1).await.unwrap_err();
    assert_eq!(status, StatusCode::CONFLICT, "{reason}");
    assert!(reason.contains("bound elsewhere"), "{reason}");
    assert_eq!(issues_file(&state), bytes);
    assert_eq!(stored(&state, "ticket-a").revision, 1);
}

#[tokio::test]
async fn the_reconcile_route_restores_an_envelope_when_asked() {
    let directory = tempfile::tempdir().unwrap();
    let state = enabled(&directory).await;
    let ticket = delivered(&state, "ticket-a").await;
    let issue = issue_of(&state, &ticket).await;
    run(&state, &["update", &issue, "--description=Plain words."]).await;
    let (status, refused) = send(
        &state,
        "POST",
        "/api/v1/tickets/ticket-a/reconcile",
        Some(json!({"expected_revision": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    let (status, restored) = send(
        &state,
        "POST",
        "/api/v1/tickets/ticket-a/reconcile",
        Some(json!({"expected_revision": 1, "restore_envelope": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(
        (restored["revision"].clone(), restored["intent"].clone()),
        (json!(2), json!("Plain words."))
    );
}
