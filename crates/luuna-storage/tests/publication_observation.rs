//! Overlapping publication polls and a CI repair never overwrite each other:
//! a poll's observations are applied to the record as it stands when the
//! poll finishes, and only the fields it observed change.

use luuna_domain::PublicationState;
use luuna_storage::{
    CiObservation, CiState, MergeObservation, PublicationRecord, PullRequestRef,
    RepositoryPublication, StepState, Store,
};
use serde_json::json;
use std::collections::BTreeMap;

const RUN: &str = "run-1";
const HASH: &str = "sha256:candidate";

fn store() -> Store {
    let mut store = Store::open(":memory:").unwrap();
    store
        .create_workflow_run(RUN, "project", json!({}))
        .unwrap();
    let repository = RepositoryPublication {
        branch: "luuna/ticket".into(),
        commit: "c0ffee".into(),
        remote: "https://github.com/acme/app.git".into(),
        owner: "acme".into(),
        repo: "app".into(),
        base_branch: "main".into(),
        push: StepState::Done,
        pull_request_step: StepState::Done,
        pull_request: Some(PullRequestRef {
            number: 7,
            url: "https://github.com/acme/app/pull/7".into(),
        }),
        reason: None,
        ci: CiObservation::default(),
        merge: MergeObservation::default(),
    };
    let record = PublicationRecord {
        schema_version: "0.1".into(),
        run_id: RUN.into(),
        project_id: "project".into(),
        ticket_id: "ticket".into(),
        candidate_hash: HASH.into(),
        idempotency_key: "key".into(),
        publication_state: PublicationState::PrOpen,
        repositories: BTreeMap::from([("app".to_owned(), repository)]),
        reason: None,
        created_at: "2026-12-05T00:00:00.000Z".into(),
        updated_at: "2026-12-05T00:00:00.000Z".into(),
        observed_at: None,
        superseded_by_repair: false,
        superseded_reason: None,
        superseded_at: None,
    };
    store.create_publication(&record).unwrap();
    store
}

fn seen(
    at: &str,
    ci: CiState,
    merged: bool,
) -> BTreeMap<String, (CiObservation, MergeObservation)> {
    BTreeMap::from([(
        "app".to_owned(),
        (
            CiObservation {
                state: ci,
                observed_at: Some(at.into()),
                checks: Vec::new(),
                reason: None,
            },
            MergeObservation {
                merged,
                merged_at: merged.then(|| at.to_owned()),
                merged_by: merged.then(|| "dev".to_owned()),
                observed_at: Some(at.into()),
                reason: None,
                ..MergeObservation::default()
            },
        ),
    )])
}

fn integrated_events(store: &Store) -> usize {
    store
        .events_after(RUN, 0)
        .unwrap()
        .iter()
        .filter(|e| e.event_type == "publication.integrated")
        .count()
}

#[test]
fn a_poll_that_finishes_after_a_repair_keeps_the_superseded_mark() {
    let mut store = store();
    // The poll read the record before the repair marked it; it saves after.
    store
        .mark_publication_superseded(
            RUN,
            HASH,
            "CI failed",
            "2026-12-05T00:00:02.000Z",
            ("publication.repair_requested", json!({})),
        )
        .unwrap();
    let after = store
        .record_publication_observation(
            RUN,
            HASH,
            &seen("2026-12-05T00:00:01.000Z", CiState::Failure, false),
            "2026-12-05T00:00:01.000Z",
        )
        .unwrap();
    assert!(after.superseded_by_repair);
    assert_eq!(after.superseded_reason.as_deref(), Some("CI failed"));
    assert_eq!(after.repositories["app"].ci.state, CiState::Failure);
    let stored = store.latest_publication(RUN).unwrap().unwrap();
    assert_eq!(stored, after);
}

#[test]
fn two_polls_that_both_see_the_merge_record_it_once() {
    let mut store = store();
    for at in ["2026-12-05T00:00:01.000Z", "2026-12-05T00:00:02.000Z"] {
        let record = store
            .record_publication_observation(RUN, HASH, &seen(at, CiState::Success, true), at)
            .unwrap();
        assert_eq!(record.publication_state, PublicationState::Integrated);
    }
    assert_eq!(integrated_events(&store), 1);
}

#[test]
fn an_older_poll_saved_last_never_moves_the_record_back() {
    let mut store = store();
    // The newer poll saw the merge and saved first.
    store
        .record_publication_observation(
            RUN,
            HASH,
            &seen("2026-12-05T00:00:02.000Z", CiState::Success, true),
            "2026-12-05T00:00:02.000Z",
        )
        .unwrap();
    // The older poll, which saw the pull request still open, saves last.
    let after = store
        .record_publication_observation(
            RUN,
            HASH,
            &seen("2026-12-05T00:00:01.000Z", CiState::Pending, false),
            "2026-12-05T00:00:01.000Z",
        )
        .unwrap();
    assert_eq!(after.publication_state, PublicationState::Integrated);
    assert!(after.repositories["app"].merge.merged);
    assert_eq!(after.repositories["app"].ci.state, CiState::Success);
    assert_eq!(
        after.observed_at.as_deref(),
        Some("2026-12-05T00:00:02.000Z")
    );
    assert_eq!(integrated_events(&store), 1);
}

#[test]
fn a_failed_observation_never_unsets_a_merge() {
    let mut store = store();
    store
        .record_publication_observation(
            RUN,
            HASH,
            &seen("2026-12-05T00:00:01.000Z", CiState::Success, true),
            "2026-12-05T00:00:01.000Z",
        )
        .unwrap();
    let mut failed = seen("2026-12-05T00:00:02.000Z", CiState::Unknown, false);
    failed.get_mut("app").unwrap().1.reason = Some("GitHub timed out".into());
    let after = store
        .record_publication_observation(RUN, HASH, &failed, "2026-12-05T00:00:02.000Z")
        .unwrap();
    let merge = &after.repositories["app"].merge;
    assert!(merge.merged);
    assert_eq!(merge.merged_by.as_deref(), Some("dev"));
    assert_eq!(merge.reason.as_deref(), Some("GitHub timed out"));
    assert_eq!(after.publication_state, PublicationState::Integrated);
}
