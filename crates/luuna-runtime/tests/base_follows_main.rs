//! Base follows main (ADR 0105 amendment): merging to the default branch
//! never strands an approved plan that has not started. A plan whose approved
//! base is an ancestor of the default branch's current base implements from
//! that current base in its own worktree, the candidate and every later gate
//! bind the actual base, and the pull request publishes it. A base that HEAD
//! no longer descends from (history rewritten) still refuses with the reason;
//! one that left the default branch, or a plan whose paths main changed, can
//! never implement, so its workflow is abandoned and frees its approval slot
//! (luuna-5971).
mod hands_off_harness;
mod support;

use axum::http::StatusCode;
use hands_off_harness::*;
use serde_json::json;
use std::fs;
use support::assert_no_merge_requests;

#[tokio::test]
async fn a_queued_plan_implements_on_the_new_base_after_a_docs_commit_and_publishes() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    let approved_base = git(repo.path(), &["rev-parse", "HEAD"]);
    // A holds the repository writer slot, so B is approved but not started.
    let a = harness
        .approve_hands_off("write_hold_3", json!({"max_attempts": 2}), true)
        .await;
    harness.wait_for_event(&a, "attempt.started").await;
    let b = harness
        .approve_hands_off("write_in_scope", json!({"max_attempts": 2}), true)
        .await;
    harness.wait_for_event(&b, "workflow.queued").await;
    // The developer merges a docs change to main while B waits.
    fs::create_dir_all(repo.path().join("docs")).unwrap();
    fs::write(repo.path().join("docs/notes.md"), "merged while queued\n").unwrap();
    git(repo.path(), &["add", "docs/notes.md"]);
    git(
        repo.path(),
        &["commit", "-q", "-m", "docs: merged while queued"],
    );
    let new_base = git(repo.path(), &["rev-parse", "HEAD"]);
    assert_ne!(new_base, approved_base);
    let before = snapshot(repo.path());

    let record = harness.published(&b).await;
    assert_eq!(record["publication_state"], "pr_open", "{record}");
    // The advance is recorded once, from the approved base to the new one.
    let (_, events) = harness
        .request("GET", &format!("/api/v1/runs/{b}/events"), None)
        .await;
    let advanced: Vec<_> = events
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "workflow.base_advanced")
        .collect();
    assert_eq!(advanced.len(), 1, "{events}");
    assert_eq!(advanced[0]["payload"]["repository_id"], "app");
    assert_eq!(advanced[0]["payload"]["from"], approved_base.as_str());
    assert_eq!(advanced[0]["payload"]["to"], new_base.as_str());
    // The candidate is built on, and its evidence binds, the actual base.
    let (status, diff) = harness
        .request("GET", &format!("/api/v1/runs/{b}/diff"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{diff}");
    assert_eq!(diff["base_commit"], new_base.as_str(), "{diff}");
    let commit = diff["commit"].as_str().unwrap();
    assert_eq!(
        git(repo.path(), &["rev-parse", &format!("{commit}~1")]),
        new_base
    );
    let (_, leases) = harness
        .request("GET", &format!("/api/v1/runs/{b}/worktrees"), None)
        .await;
    assert_eq!(leases[0]["base_commit"], new_base.as_str(), "{leases}");
    // The published branch carries the docs commit as its base.
    let branch = record["repositories"]["app"]["branch"].as_str().unwrap();
    let bare = bare_path(repo.path());
    assert_eq!(
        git(
            repo.path(),
            &["--git-dir", &bare, "rev-parse", &format!("{branch}~1")]
        ),
        new_base
    );
    // A, started before the merge, kept its own approved base.
    harness.published(&a).await;
    let (_, a_events) = harness
        .request("GET", &format!("/api/v1/runs/{a}/events"), None)
        .await;
    assert!(!a_events
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["type"] == "workflow.base_advanced"));
    // The developer's checkout was never touched.
    assert_eq!(snapshot(repo.path()), before);
    assert_eq!(harness.pull_requests(), 2);
    assert_no_merge_requests(&harness.fake);
}

#[tokio::test]
async fn a_plan_whose_base_was_rewritten_out_of_history_refuses_and_is_abandoned() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    let approved_base = git(repo.path(), &["rev-parse", "HEAD"]);
    let id = harness
        .approve_hands_off("write_in_scope", json!({"max_attempts": 2}), false)
        .await;
    let implement = || async {
        harness
            .request(
                "POST",
                &format!("/api/v1/runs/{id}/implement"),
                Some(json!({"provider": "test", "model": "synthetic"})),
            )
            .await
    };
    // Another line of work is checked out: its HEAD does not descend from
    // the base, but main still does, so the workflow waits for main.
    git(repo.path(), &["checkout", "-q", "-b", "other"]);
    fs::write(repo.path().join("README.md"), "other line of work\n").unwrap();
    git(
        repo.path(),
        &["commit", "-q", "--amend", "-am", "other line of work"],
    );
    let (status, body) = implement().await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let reason = body["error"].as_str().unwrap();
    assert!(
        reason.contains("does not descend from the approved base") && reason.contains("plan again"),
        "{reason}"
    );
    assert_eq!(harness.run(&id).await["state"], "approved");
    // The approved base commit itself is rewritten on main: main no longer
    // descends from it. (A local branch keeps the registered root reachable,
    // so the repository's identity still holds and the base gate decides.)
    git(repo.path(), &["checkout", "-q", "main"]);
    git(repo.path(), &["branch", "-q", "before-rewrite"]);
    fs::write(repo.path().join("README.md"), "rewritten\n").unwrap();
    git(
        repo.path(),
        &["commit", "-q", "--amend", "-am", "rewritten history"],
    );
    assert_ne!(git(repo.path(), &["rev-parse", "HEAD"]), approved_base);
    let (status, body) = implement().await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let reason = body["error"].as_str().unwrap();
    assert!(
        reason.contains("is no longer on the default branch main") && reason.contains("plan again"),
        "{reason}"
    );
    // It can never implement, so it is abandoned (luuna-5971).
    assert_eq!(harness.run(&id).await["state"], "cancelled");
    let events = harness.events(&id).await;
    assert!(
        events.iter().any(|e| e == "workflow.abandoned"),
        "{events:?}"
    );
    assert!(!events.iter().any(|e| e == "workflow.base_advanced"));
}

#[tokio::test]
async fn a_queued_plan_whose_writer_paths_changed_on_main_refuses_with_the_paths() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    let approved_base = git(repo.path(), &["rev-parse", "HEAD"]);
    // The plan writes `src`; it is approved but not started.
    let id = harness
        .approve_hands_off("write_in_scope", json!({"max_attempts": 2}), false)
        .await;
    // The developer merges a change inside `src` (and one outside it) to main.
    fs::create_dir_all(repo.path().join("src")).unwrap();
    fs::write(repo.path().join("src/helper.py"), "VALUE = 1\n").unwrap();
    fs::create_dir_all(repo.path().join("docs")).unwrap();
    fs::write(repo.path().join("docs/notes.md"), "merged while queued\n").unwrap();
    git(repo.path(), &["add", "src/helper.py", "docs/notes.md"]);
    git(repo.path(), &["commit", "-q", "-m", "feat: helper"]);
    assert_ne!(git(repo.path(), &["rev-parse", "HEAD"]), approved_base);
    let before = snapshot(repo.path());

    let (status, body) = harness
        .request(
            "POST",
            &format!("/api/v1/runs/{id}/implement"),
            Some(json!({"provider": "test", "model": "synthetic"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let reason = body["error"].as_str().unwrap();
    assert!(
        reason.contains("src/helper.py")
            && !reason.contains("docs/notes.md")
            && reason.contains("plan again"),
        "{reason}"
    );
    // Nothing advanced and nothing started; the checkout is untouched. The
    // stale plan can never implement, so its workflow is abandoned and frees
    // its approval slot (luuna-5971).
    assert_eq!(harness.run(&id).await["state"], "cancelled");
    assert!(harness
        .events(&id)
        .await
        .iter()
        .any(|e| e == "workflow.abandoned"));
    assert!(!harness
        .events(&id)
        .await
        .iter()
        .any(|e| e == "workflow.base_advanced"));
    assert_eq!(snapshot(repo.path()), before);
}

#[tokio::test]
async fn a_hands_off_plan_stops_with_the_replan_reason_when_main_changed_its_writer_paths() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    // A holds the repository writer slot, so B is approved but not started.
    let a = harness
        .approve_hands_off("write_hold_3", json!({"max_attempts": 2}), true)
        .await;
    harness.wait_for_event(&a, "attempt.started").await;
    let b = harness
        .approve_hands_off("write_in_scope", json!({"max_attempts": 2}), true)
        .await;
    harness.wait_for_event(&b, "workflow.queued").await;
    fs::create_dir_all(repo.path().join("src")).unwrap();
    fs::write(repo.path().join("src/helper.py"), "VALUE = 1\n").unwrap();
    git(repo.path(), &["add", "src/helper.py"]);
    git(repo.path(), &["commit", "-q", "-m", "feat: helper"]);

    harness
        .wait_for_event(&b, "workflow.hands_off_stopped")
        .await;
    let (_, events) = harness
        .request("GET", &format!("/api/v1/runs/{b}/events"), None)
        .await;
    let stopped = events
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "workflow.hands_off_stopped")
        .unwrap();
    let reason = stopped["payload"]["reason"].as_str().unwrap();
    assert!(
        reason.contains("src/helper.py") && reason.contains("plan again"),
        "{reason}"
    );
    assert!(!events
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["type"] == "workflow.base_advanced"));
    harness.published(&a).await;
}

/// luuna-5971: approved workflows that can never implement held the project's
/// approved-but-unstarted slots forever, so every new plan was deferred. A
/// first implementation refused because the approved base left the default
/// branch (a squash merge replaced it) abandons the workflow with an event,
/// and the deferred approval waiting behind it goes through.
#[tokio::test]
async fn an_approved_plan_whose_base_left_main_is_abandoned_and_frees_its_slot() {
    let harness = Harness::new().await;
    let repo = Repo::new();
    harness.register(repo.path(), vec![check(PASSING)]).await;
    let confirmed = git(repo.path(), &["rev-parse", "HEAD"]);
    // A local commit on main, not yet pushed, is the plans' base.
    fs::create_dir_all(repo.path().join("docs")).unwrap();
    fs::write(repo.path().join("docs/notes.md"), "local commit\n").unwrap();
    git(repo.path(), &["add", "docs/notes.md"]);
    git(repo.path(), &["commit", "-q", "-m", "docs: local commit"]);
    // max_implementers 1: two approved, unstarted workflows fill the project.
    let a = harness
        .approve_hands_off("write_in_scope", json!({"max_attempts": 2}), false)
        .await;
    let b = harness
        .approve_hands_off("write_in_scope", json!({"max_attempts": 2}), false)
        .await;
    // The commit reaches main as a squash merge: local main follows it, and
    // the plans' base is no longer on main (a branch keeps it reachable).
    git(repo.path(), &["branch", "-q", "before-squash"]);
    git(repo.path(), &["reset", "-q", "--hard", &confirmed]);
    fs::create_dir_all(repo.path().join("docs")).unwrap();
    fs::write(repo.path().join("docs/notes.md"), "local commit\n").unwrap();
    git(repo.path(), &["add", "docs/notes.md"]);
    git(
        repo.path(),
        &["commit", "-q", "-m", "docs: squash merge (#1)"],
    );
    // A new plan, on the new main, is deferred: both slots are held.
    let (plan, c) = harness
        .open_plan("write_in_scope", json!({"max_attempts": 2}))
        .await;
    let (status, body) = harness
        .request(
            "POST",
            &format!("/api/v1/plans/{}/approvals", plan["id"].as_str().unwrap()),
            Some(
                json!({"plan_revision": plan["revision"], "plan_hash": plan["hash"],
                "approved_by": "developer"}),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .starts_with("approval_capacity:"),
        "{body}"
    );
    for id in [&a, &b] {
        let (status, body) = harness
            .request(
                "POST",
                &format!("/api/v1/runs/{id}/implement"),
                Some(json!({"provider": "test", "model": "synthetic"})),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let reason = body["error"].as_str().unwrap();
        assert!(
            reason.contains("default branch main") && reason.contains("plan again"),
            "{reason}"
        );
        assert_eq!(harness.run(id).await["state"], "cancelled");
        let (_, events) = harness
            .request("GET", &format!("/api/v1/runs/{id}/events"), None)
            .await;
        let abandoned = events
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["type"] == "workflow.abandoned")
            .unwrap_or_else(|| panic!("no workflow.abandoned event: {events}"));
        assert!(
            abandoned["payload"]["reason"]
                .as_str()
                .unwrap()
                .contains("default branch main"),
            "{abandoned}"
        );
    }
    // The deferred approval is retried once a slot frees.
    for _ in 0..400 {
        if harness.run(&c).await["state"] == "approved" {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let (_, events) = harness
        .request("GET", &format!("/api/v1/runs/{c}/events"), None)
        .await;
    panic!(
        "the deferred approval never went through: {} {events}",
        harness.run(&c).await
    );
}
