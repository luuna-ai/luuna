//! A restart while a writer is implementing (luuna-6adb). An orderly stop
//! waits, for a bounded time, for every writer that is implementing to
//! finish, so its candidate is recorded and the workflow continues after the
//! restart under the same approved plan. A writer still running when the
//! wait ends is interrupted as before, and a second shutdown request ends
//! the wait at once.
mod hands_off_harness;
mod support;

use axum::http::StatusCode;
use hands_off_harness::*;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

async fn attempts(harness: &Harness, id: &str) -> Vec<Value> {
    harness
        .request("GET", &format!("/api/v1/runs/{id}/attempts"), None)
        .await
        .1
        .as_array()
        .cloned()
        .unwrap_or_default()
}

#[tokio::test]
async fn a_restart_during_implementation_waits_for_the_writer_and_the_workflow_publishes() {
    let mut harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    // The writer writes its change after three seconds; one attempt only, so
    // an interrupted attempt could never be retried under this plan.
    let id = harness
        .approve_hands_off(
            "write_hold_3",
            json!({"max_attempts": 1, "timeout_seconds": 120}),
            true,
        )
        .await;
    harness.wait_for_event(&id, "pi.agent_start").await;
    harness
        .restart_with_writer_drain(Duration::from_secs(60))
        .await;
    let record = harness.published(&id).await;
    assert_eq!(record["publication_state"], "pr_open", "{record}");
    let attempts = attempts(&harness, &id).await;
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert_eq!(attempts[0]["state"], "completed", "{attempts:?}");
    let events = harness.events(&id).await;
    assert!(
        events.iter().any(|e| e == "workflow.shutdown_waiting"),
        "{events:?}"
    );
    assert!(
        !events.iter().any(|e| e == "workflow.hands_off_stopped"),
        "{events:?}"
    );
    assert!(
        events.iter().any(|e| e == "workflow.hands_off_resumed"),
        "{events:?}"
    );
    assert_eq!(harness.pull_requests(), 1);
}

#[tokio::test]
async fn a_writer_still_running_when_the_wait_ends_is_interrupted() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    let id = harness
        .approve_hands_off("slow", json!({"timeout_seconds": 120}), false)
        .await;
    let (status, body) = harness
        .request(
            "POST",
            &format!("/api/v1/runs/{id}/implement"),
            Some(json!({"provider": "test", "model": "synthetic"})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    harness.wait_for_event(&id, "pi.agent_start").await;
    let state = harness
        .state
        .clone()
        .unwrap()
        .with_writer_drain(Duration::from_secs(1));
    let started = Instant::now();
    state.shutdown().await;
    let took = started.elapsed();
    assert!(took >= Duration::from_secs(1), "{took:?}");
    assert!(took < Duration::from_secs(20), "{took:?}");
    let run = harness.run(&id).await;
    assert_eq!(run["state"], "interrupted", "{run}");
    let attempts = attempts(&harness, &id).await;
    assert_eq!(attempts[0]["state"], "interrupted", "{attempts:?}");
}

#[tokio::test]
async fn a_second_shutdown_request_ends_the_wait_for_writers() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    let id = harness
        .approve_hands_off("slow", json!({"timeout_seconds": 120}), false)
        .await;
    let (status, body) = harness
        .request(
            "POST",
            &format!("/api/v1/runs/{id}/implement"),
            Some(json!({"provider": "test", "model": "synthetic"})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    harness.wait_for_event(&id, "pi.agent_start").await;
    let state = harness
        .state
        .clone()
        .unwrap()
        .with_writer_drain(Duration::from_secs(120));
    let started = Instant::now();
    let stopping = tokio::spawn(async move { state.shutdown().await });
    harness
        .wait_for_event(&id, "workflow.shutdown_waiting")
        .await;
    // While it waits, health says the runtime is stopping and for which writer.
    let (_, health) = harness.request("GET", "/api/v1/health", None).await;
    assert_eq!(health["status"], "shutting_down", "{health}");
    assert_eq!(health["waiting_for_writers"], json!([id]), "{health}");
    let (status, answer) = harness.request("POST", "/api/v1/shutdown", None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    tokio::time::timeout(Duration::from_secs(30), stopping)
        .await
        .expect("the second request ends the wait")
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(60));
    let run = harness.run(&id).await;
    assert_eq!(run["state"], "interrupted", "{run}");
}

#[tokio::test]
async fn without_a_wait_a_restart_interrupts_the_writer_at_once() {
    // The in-process default (and LUUNA_WRITER_DRAIN_SECONDS=0) keeps the
    // previous behaviour: writers are signalled when shutdown begins.
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    let id = harness
        .approve_hands_off("slow", json!({"timeout_seconds": 120}), false)
        .await;
    let (status, body) = harness
        .request(
            "POST",
            &format!("/api/v1/runs/{id}/implement"),
            Some(json!({"provider": "test", "model": "synthetic"})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    harness.wait_for_event(&id, "pi.agent_start").await;
    let started = Instant::now();
    harness.state.clone().unwrap().shutdown().await;
    assert!(started.elapsed() < Duration::from_secs(15));
    assert_eq!(harness.run(&id).await["state"], "interrupted");
    assert!(!harness
        .events(&id)
        .await
        .iter()
        .any(|e| e == "workflow.shutdown_waiting"));
}
