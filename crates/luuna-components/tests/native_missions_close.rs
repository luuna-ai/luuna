//! The managed Missions protocol closes a ticket through the source with its reason (ADR 0082),
//! and still refuses every command outside its finite list. Disposable stores only.
use luuna_components::{call_missions_native, ComponentError};
use serde_json::Value;
fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| (*s).into()).collect()
}
async fn call(root: &std::path::Path, values: &[&str]) -> Value {
    call_missions_native(root, &args(values)).await.unwrap()
}
#[tokio::test]
async fn managed_close_records_the_reason_and_sync_stays_refused() {
    let temp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let root = temp.path();
    call(root, &["init"]).await;
    let id = call(root, &["create", "--title=Ship the greeting"]).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let closed = call(root, &["close", &id, "--reason=Shipped"]).await;
    assert_eq!(closed["closed"], serde_json::json!([id]));
    let issue = &call(root, &["show", &id]).await["issue"];
    assert_eq!(issue["status"], "closed");
    assert_eq!(issue["closeReason"], "Shipped");
    assert!(issue["closedAt"].as_str().is_some_and(|at| !at.is_empty()));
    // Reopening through update clears what close recorded.
    call(root, &["update", &id, "--status=open"]).await;
    let issue = &call(root, &["show", &id]).await["issue"];
    assert_eq!(issue["status"], "open");
    assert!(issue.get("closeReason").is_none_or(|reason| reason == ""));
    let file = root.join(".luuna/missions/issues.jsonl");
    let before = std::fs::read(&file).unwrap();
    assert!(matches!(
        call_missions_native(root, &args(&["sync"])).await,
        Err(ComponentError::Protocol)
    ));
    assert_eq!(std::fs::read(&file).unwrap(), before);
}
