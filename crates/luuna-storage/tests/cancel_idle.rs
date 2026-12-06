use luuna_domain::{Approval, PlanRevision, RunState};
use luuna_storage::{RunRecord, StorageError, Store};
use serde_json::json;

fn plan() -> PlanRevision {
    serde_json::from_str(include_str!("../../../fixtures/domain/plan.valid.json")).unwrap()
}
fn approval(plan: &PlanRevision) -> Approval {
    Approval {
        schema_version: "0.1".into(),
        id: "approval-1".into(),
        plan_id: plan.id.clone(),
        plan_revision: plan.revision,
        plan_hash: plan.hash.clone(),
        approved_by: "human".into(),
        approved_at: "2026-10-16T00:00:00Z".into(),
        permissions: plan.permissions.clone(),
        approver_kind: None,
        policy_id: None,
        policy_hash: None,
        rules: Vec::new(),
    }
}
fn plan_ready(store: &mut Store, id: &str) -> RunRecord {
    let run = store.create_workflow_run(id, "project", json!({})).unwrap();
    let run = store
        .transition_run(
            &run.id,
            run.revision,
            RunState::Exploring,
            "run.exploring",
            json!({}),
        )
        .unwrap();
    let current = plan();
    store.save_plan(&current).unwrap();
    store
        .bind_plan(&run.id, run.revision, &current.id, current.revision)
        .unwrap()
}

fn assert_settled(store: &mut Store, run: &RunRecord, previous: &str) {
    let before = store.events_after(&run.id, 0).unwrap().len();
    let cancelled = store.cancel_idle_run(&run.id).unwrap();
    assert_eq!(cancelled.state, RunState::Cancelled);
    assert_eq!(cancelled.revision, run.revision + 1);
    let events = store.events_after(&run.id, 0).unwrap();
    assert_eq!(events.len(), before + 1);
    let last = events.last().unwrap();
    assert_eq!(last.event_type, "run.cancelled");
    assert_eq!(last.payload["previous_state"], previous);
    assert_eq!(last.payload["state"], "cancelled");
    assert!(last.payload["reason"]
        .as_str()
        .unwrap()
        .contains("no work was running"));
    // Repeating it returns the settled run and writes nothing.
    let again = store.cancel_idle_run(&run.id).unwrap();
    assert_eq!(again.state, RunState::Cancelled);
    assert_eq!(again.revision, cancelled.revision);
    assert_eq!(store.events_after(&run.id, 0).unwrap().len(), before + 1);
}

#[test]
fn cancelling_an_idle_workflow_settles_it_once_and_refuses_working_runs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite3");
    {
        let mut store = Store::open(&path).unwrap();
        let ready = plan_ready(&mut store, "ready");
        assert_eq!(ready.state, RunState::PlanReady);
        assert_settled(&mut store, &ready, "plan_ready");
    }
    {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("approved.sqlite3")).unwrap();
        let ready = plan_ready(&mut store, "approved");
        let approved = store
            .approve_plan(&ready.id, ready.revision, &approval(&plan()))
            .unwrap();
        assert_eq!(approved.state, RunState::Approved);
        assert_settled(&mut store, &approved, "approved");
    }
    {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("paused.sqlite3")).unwrap();
        let mut run = store
            .create_workflow_run("paused", "project", json!({}))
            .unwrap();
        for next in [
            RunState::Exploring,
            RunState::TestingBlocked,
            RunState::Paused,
        ] {
            run = store
                .transition_run(&run.id, run.revision, next, "run.moved", json!({}))
                .unwrap();
        }
        assert_eq!(run.state, RunState::Paused);
        assert_settled(&mut store, &run, "paused");
    }
    {
        let mut store = Store::open(":memory:").unwrap();
        let run = store.create_run("working", "project", json!({})).unwrap();
        let run = store
            .transition_run(
                &run.id,
                run.revision,
                RunState::Running,
                "run.started",
                json!({}),
            )
            .unwrap();
        let before = store.events_after(&run.id, 0).unwrap().len();
        let refused = store.cancel_idle_run(&run.id).unwrap_err();
        assert!(
            matches!(&refused, StorageError::Invalid(detail) if detail.contains("this run is running")),
            "{refused:?}"
        );
        let after = store.get_run(&run.id).unwrap().unwrap();
        assert_eq!(after.state, RunState::Running);
        assert_eq!(store.events_after(&run.id, 0).unwrap().len(), before);
        assert!(matches!(
            store.cancel_idle_run("no-such-run"),
            Err(StorageError::NotFound(_))
        ));
    }
    // The cancelled state is durable across a reopen.
    let store = Store::open(&path).unwrap();
    assert_eq!(
        store.get_run("ready").unwrap().unwrap().state,
        RunState::Cancelled
    );
}
