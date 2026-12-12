//! A restart is a recorded runtime action (luuna-fe51). `POST
//! /api/v1/runtime/restart` records who asked, why, the build that is
//! stopping and the runs in flight as `runtime.restart_requested`, then stops
//! the runtime in the orderly way (the writer drain of luuna-6adb included).
//! The next start records `runtime.started` with the build it runs and a link
//! to the request, so a restart leaves a pair with the reason and the build
//! hashes before and after. A baseline running in the developer checkout
//! refuses the restart unless it is forced.
mod hands_off_harness;
mod support;

use axum::http::StatusCode;
use hands_off_harness::*;
use serde_json::{json, Value};
use std::time::Duration;

async fn runtime_events(harness: &Harness) -> Vec<Value> {
    let (status, body) = harness.request("GET", "/api/v1/runtime/events", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.as_array().cloned().unwrap_or_default()
}

async fn build_identity(harness: &Harness) -> String {
    let (_, health) = harness.request("GET", "/api/v1/health", None).await;
    health["build_identity"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_restart_leaves_a_requested_and_started_pair_with_the_reason_and_build_hashes() {
    let mut harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    let build = build_identity(&harness).await;
    // A workflow is implementing when the restart is asked for; it is in
    // flight and resumes after the restart (ADR 0105).
    let id = harness
        .approve_hands_off(
            "write_hold_3",
            json!({"max_attempts": 1, "timeout_seconds": 120}),
            true,
        )
        .await;
    harness.wait_for_event(&id, "pi.agent_start").await;
    let (status, answer) = harness
        .request(
            "POST",
            "/api/v1/runtime/restart",
            Some(json!({"reason": "load the new build", "requested_by": "Ada"})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    assert_eq!(answer["status"], "restarting", "{answer}");
    let request_id = answer["event_id"].as_str().unwrap().to_owned();
    assert!(
        answer["in_flight"]
            .as_array()
            .unwrap()
            .iter()
            .any(|run| run["run_id"] == id.as_str()),
        "{answer}"
    );
    // The stop has begun: a second restart and new work are refused.
    let (status, again) = harness
        .request(
            "POST",
            "/api/v1/runtime/restart",
            Some(json!({"reason": "again"})),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{again}");
    harness
        .restart_with_writer_drain(Duration::from_secs(60))
        .await;
    let events = runtime_events(&harness).await;
    let requested = events
        .iter()
        .find(|e| e["type"] == "runtime.restart_requested")
        .unwrap_or_else(|| panic!("{events:?}"));
    assert_eq!(requested["event_id"], request_id.as_str());
    assert_eq!(requested["payload"]["reason"], "load the new build");
    assert_eq!(requested["payload"]["requested_by"], "Ada");
    assert_eq!(requested["payload"]["build_identity"], build.as_str());
    assert_eq!(requested["payload"]["force"], false);
    let started = events.last().unwrap();
    assert_eq!(started["type"], "runtime.started", "{events:?}");
    assert_eq!(started["payload"]["restart_of"], request_id.as_str());
    assert_eq!(started["payload"]["reason"], "load the new build");
    assert_eq!(started["payload"]["requested_by"], "Ada");
    assert_eq!(started["payload"]["build_identity_before"], build.as_str());
    assert_eq!(started["payload"]["build_identity"], build.as_str());
    assert_eq!(started["payload"]["build_changed"], false);
    assert!(
        started["payload"]["in_flight"]
            .as_array()
            .unwrap()
            .iter()
            .any(|run| run["run_id"] == id.as_str()),
        "{started}"
    );
    // The writer was allowed to finish and the workflow went on to publish.
    let record = harness.published(&id).await;
    assert_eq!(record["publication_state"], "pr_open", "{record}");
}

#[tokio::test]
async fn a_restart_names_its_reason() {
    let harness = Harness::new().await;
    for body in [json!({}), json!({"reason": "  "})] {
        let (status, answer) = harness
            .request("POST", "/api/v1/runtime/restart", Some(body))
            .await;
        assert!(
            status == StatusCode::UNPROCESSABLE_ENTITY,
            "{status} {answer}"
        );
    }
    // Nothing was recorded and the runtime keeps serving.
    let events = runtime_events(&harness).await;
    assert!(
        events
            .iter()
            .all(|e| e["type"] != "runtime.restart_requested"),
        "{events:?}"
    );
    let (_, health) = harness.request("GET", "/api/v1/health", None).await;
    assert_ne!(health["status"], "shutting_down", "{health}");
}

#[tokio::test]
async fn a_start_without_a_recorded_request_still_records_the_build_change() {
    let mut harness = Harness::new().await;
    let build = build_identity(&harness).await;
    // A plain stop (lu shutdown, a signal, a launcher) is not a recorded restart.
    harness.restart().await;
    let events = runtime_events(&harness).await;
    let starts: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == "runtime.started")
        .collect();
    assert_eq!(starts.len(), 2, "{events:?}");
    let latest = starts[1];
    assert_eq!(latest["payload"]["restart_of"], Value::Null, "{latest}");
    assert_eq!(latest["payload"]["build_identity"], build.as_str());
    assert_eq!(latest["payload"]["previous_build_identity"], build.as_str());
    assert_eq!(latest["payload"]["build_changed"], false);
    // Each start names its data folder, so `lu restart` can reopen it.
    let folder = latest["payload"]["data_dir"].as_str().unwrap_or_default();
    assert!(std::path::Path::new(folder).is_absolute(), "{latest}");
    assert_eq!(starts[0]["payload"]["data_dir"], folder);
    assert!(
        latest["payload"]["writer_drain_seconds"].is_u64(),
        "{latest}"
    );
    // And its writer limit, so `lu restart` keeps it (luuna-553b).
    assert_eq!(latest["payload"]["writers_per_repository"], 1, "{latest}");
}

#[tokio::test]
async fn a_baseline_in_the_checkout_refuses_a_restart_unless_it_is_forced() {
    let mut harness = Harness::new().await;
    let repo = Repo::new();
    // A check slow enough to be running when the restart is asked for.
    let slow = "import time; time.sleep(4); print('running 1 tests'); print('test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured')";
    harness.register(repo.path(), vec![check(slow)]).await;
    let (status, run) = harness
        .request(
            "POST",
            "/api/v1/projects/fixture/baselines",
            Some(json!({"repository_id": "app"})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{run}");
    let baseline = run["id"].as_str().unwrap().to_owned();
    harness.wait_for_event(&baseline, "baseline.started").await;
    let (status, refused) = harness
        .request(
            "POST",
            "/api/v1/runtime/restart",
            Some(json!({"reason": "load the new build"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let error = refused["error"].as_str().unwrap();
    assert!(error.contains(&baseline), "{error}");
    assert!(error.contains("force"), "{error}");
    // Refused means nothing was recorded and the runtime keeps serving.
    let (_, health) = harness.request("GET", "/api/v1/health", None).await;
    assert_ne!(health["status"], "shutting_down", "{health}");
    let (status, answer) = harness
        .request(
            "POST",
            "/api/v1/runtime/restart",
            Some(json!({"reason": "load the new build", "force": true})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    harness.restart().await;
    let events = runtime_events(&harness).await;
    let requested: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == "runtime.restart_requested")
        .collect();
    assert_eq!(requested.len(), 1, "{events:?}");
    assert_eq!(requested[0]["payload"]["force"], true);
    assert_eq!(
        requested[0]["payload"]["checkout_baselines"],
        json!([baseline]),
        "{events:?}"
    );
    assert_eq!(harness.run(&baseline).await["state"], "interrupted");
}
