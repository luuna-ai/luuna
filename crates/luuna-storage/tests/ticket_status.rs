//! The Missions status of a ticket projection (ADR 0082). Private synthetic temporary
//! databases and files only; no git, Missions store, model or environment mutation.
use luuna_domain::{
    DirtyState, RepositoryIdentity, RepositoryObservation, Ticket, TicketPurpose, TicketSource,
    TicketStatus, SCHEMA_VERSION,
};
use luuna_storage::Store;
use rusqlite::Connection;
use serde_json::Value;
use std::path::{Path, PathBuf};

const SOURCE: &str = "app-abc1";
const TICKETS: &str = "project-records/app/tickets.json";

fn database(root: &Path) -> PathBuf {
    root.join("luuna.sqlite3")
}

fn observation(root: &Path) -> RepositoryObservation {
    RepositoryObservation {
        local_path: root.join("checkout").to_string_lossy().into_owned(),
        identity: RepositoryIdentity {
            remote: Some("https://example.invalid/app.git".into()),
            push_remote: None,
            root_commits: vec!["1".repeat(40)],
            shallow: false,
        },
        head_commit: "2".repeat(40),
        branch: Some("main".into()),
        remote_default_branch: None,
        local_branches: vec!["main".into()],
        dirty: DirtyState::default(),
        git_version: "git version 2.43.0".into(),
        observed_at: "2026-12-01T00:00:00.000Z".into(),
    }
}

fn ticket() -> Ticket {
    Ticket {
        schema_version: SCHEMA_VERSION.into(),
        id: "t-1".into(),
        project_id: "app".into(),
        revision: 1,
        source: TicketSource::LuunaSqliteTemporary,
        title: "Delivered".into(),
        intent: "Implement the fixture feature.".into(),
        acceptance_criteria: vec!["The fixture test passes.".into()],
        repository_ids: vec!["api".into()],
        purpose: TicketPurpose::Feature,
        ticket_type: Default::default(),
        priority: luuna_domain::DEFAULT_TICKET_PRIORITY,
        labels: vec![],
        status: Default::default(),
        created_at: "2026-12-01T00:00:00.000Z".into(),
        updated_at: "2026-12-01T00:00:00.000Z".into(),
    }
}

/// A registered project with one ticket delivered to Missions at source fingerprint `a…`.
fn delivered(root: &Path) -> (Store, Ticket) {
    let mut store = Store::open(database(root)).unwrap();
    store
        .register_project("app", "App", &[("api".into(), observation(root))])
        .unwrap();
    store.create_ticket(&ticket(), "key-1").unwrap();
    store.reserve_missions_delivery("t-1").unwrap();
    store.begin_missions_delivery("t-1").unwrap();
    let bound = store
        .complete_missions_delivery("t-1", 1, SOURCE, &"a".repeat(64))
        .unwrap();
    (store, bound)
}

fn payload(root: &Path) -> Value {
    let connection = Connection::open(database(root)).unwrap();
    let text: String = connection
        .query_row("SELECT payload FROM tickets WHERE id='t-1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

fn reconciled_events(store: &Store) -> Vec<Value> {
    store
        .project_events_after("app", 0)
        .unwrap()
        .into_iter()
        .filter(|event| event.event_type == "ticket.reconciled")
        .map(|event| event.payload)
        .collect()
}

#[test]
fn an_open_ticket_keeps_its_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let (store, bound) = delivered(dir.path());
    assert_eq!(bound.status, TicketStatus::Open);
    assert!(payload(dir.path()).get("status").is_none());
    let file: Value =
        serde_json::from_slice(&std::fs::read(dir.path().join(TICKETS)).unwrap()).unwrap();
    assert!(file["tickets"][0]["ticket"].get("status").is_none());
    drop(store);
}

#[test]
fn a_status_learned_from_an_unchanged_source_advances_the_revision_once() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, bound) = delivered(dir.path());
    // Same fingerprint, same content: nothing to record.
    let same = store
        .reconcile_missions_ticket(&bound, 1, SOURCE, &"a".repeat(64))
        .unwrap();
    assert_eq!(same, bound);
    assert!(reconciled_events(&store).is_empty());
    // Same fingerprint, a status the stored projection lacks (a ticket reconciled
    // before ADR 0082): one new revision, recorded like any reconciliation.
    let mut closed = bound.clone();
    closed.status = TicketStatus::Closed;
    let backfilled = store
        .reconcile_missions_ticket(&closed, 1, SOURCE, &"a".repeat(64))
        .unwrap();
    assert_eq!(backfilled.revision, 2);
    assert_eq!(backfilled.status, TicketStatus::Closed);
    assert_eq!(backfilled.created_at, bound.created_at);
    assert_eq!(payload(dir.path())["status"], "closed");
    let events = reconciled_events(&store);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["ticket_id"], "t-1");
    assert_eq!(events[0]["revision"], 2);
    assert_eq!(events[0]["source_revision"], "a".repeat(64));
    // Repeating it changes nothing.
    let repeated = store
        .reconcile_missions_ticket(&closed, 2, SOURCE, &"a".repeat(64))
        .unwrap();
    assert_eq!(repeated, backfilled);
    assert_eq!(reconciled_events(&store).len(), 1);
    // Reopened from the same source, the status changes back at the next revision.
    let reopened = store
        .reconcile_missions_ticket(&bound, 2, SOURCE, &"b".repeat(64))
        .unwrap();
    assert_eq!(reopened.revision, 3);
    assert_eq!(reopened.status, TicketStatus::Open);
    assert!(payload(dir.path()).get("status").is_none());
}

#[test]
fn the_status_survives_a_reopen_and_a_rebuild_from_the_ticket_file() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, bound) = delivered(dir.path());
    let mut blocked = bound;
    blocked.status = TicketStatus::Blocked;
    store
        .reconcile_missions_ticket(&blocked, 1, SOURCE, &"c".repeat(64))
        .unwrap();
    drop(store);
    let file: Value =
        serde_json::from_slice(&std::fs::read(dir.path().join(TICKETS)).unwrap()).unwrap();
    assert_eq!(file["tickets"][0]["ticket"]["status"], "blocked");
    let store = Store::open(database(dir.path())).unwrap();
    let reopened = store.get_ticket("t-1").unwrap().unwrap();
    assert_eq!(reopened.status, TicketStatus::Blocked);
    assert_eq!(reopened.revision, 2);
    drop(store);
    // Losing SQLite rebuilds the projection, status included, from the ticket file.
    for suffix in ["", "-wal", "-shm"] {
        let mut name = database(dir.path()).into_os_string();
        name.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(name));
    }
    let rebuilt = Store::open(database(dir.path())).unwrap();
    let ticket = rebuilt.get_ticket("t-1").unwrap().unwrap();
    assert_eq!(ticket.status, TicketStatus::Blocked);
    assert_eq!(ticket.revision, 2);
    assert_eq!(
        rebuilt.tickets("app").unwrap()[0].status,
        TicketStatus::Blocked
    );
}
