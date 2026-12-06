//! A writer attempt that changes no file is one failed attempt, not a failed
//! workflow: the runtime retries within the plan's attempt budget with a
//! follow-up that says no file changed and restates the acceptance criteria,
//! and fails the workflow only once the budget is spent.
mod hands_off_harness;
mod support;

use hands_off_harness::*;
use serde_json::{json, Value};
use std::time::Duration;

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
async fn a_no_change_attempt_is_retried_with_a_follow_up_and_the_workflow_publishes() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    // The fixture writes only when the prompt carries the no-change follow-up.
    let id = harness
        .approve_hands_off("no_change_once", json!({"max_attempts": 3}), true)
        .await;
    let record = harness.published(&id).await;
    assert_eq!(record["publication_state"], "pr_open", "{record}");
    let attempts = attempts(&harness, &id).await;
    assert_eq!(attempts.len(), 2, "{attempts:?}");
    assert_eq!(attempts[0]["state"], "failed");
    assert!(attempts[0]["payload"]["reason"]
        .as_str()
        .unwrap_or_default()
        .contains("without changing any file"));
    assert_eq!(attempts[1]["state"], "completed");
    assert_eq!(attempts[1]["payload"]["trigger"], "no_change_retry");
    assert_eq!(attempts[1]["payload"]["retry_of"], attempts[0]["id"]);
    let events = harness.events(&id).await;
    assert_eq!(
        events.iter().filter(|e| *e == "attempt.retrying").count(),
        1,
        "{events:?}"
    );
    assert!(!events.iter().any(|e| e == "run.failed"), "{events:?}");
}

#[tokio::test]
async fn no_change_on_every_attempt_fails_the_workflow_once_the_budget_is_spent() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    let id = harness
        .approve_hands_off("no_change", json!({"max_attempts": 2}), true)
        .await;
    for _ in 0..1200 {
        if harness.run(&id).await["state"] == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let run = harness.run(&id).await;
    assert_eq!(run["state"], "failed", "{run}");
    let attempts = attempts(&harness, &id).await;
    assert_eq!(attempts.len(), 2, "{attempts:?}");
    assert!(attempts.iter().all(|a| a["state"] == "failed"));
    let events = harness.events(&id).await;
    assert_eq!(
        events.iter().filter(|e| *e == "attempt.retrying").count(),
        1,
        "{events:?}"
    );
    assert_eq!(
        events.iter().filter(|e| *e == "run.failed").count(),
        1,
        "{events:?}"
    );
}
