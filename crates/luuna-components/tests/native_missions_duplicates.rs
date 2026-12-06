//! luuna-6c77: a union merge that leaves a ticket twice must not hide why
//! every rewrite refuses, and the managed writer must write the CLI's bytes.
use luuna_components::{call_missions_native, ComponentError};
use std::fs;

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| (*s).into()).collect()
}

#[tokio::test]
async fn managed_writes_use_the_cli_key_order() {
    let temp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let root = temp.path();
    call_missions_native(root, &args(&["init"])).await.unwrap();
    call_missions_native(
        root,
        &args(&["create", "--title=T", "--description=d", "--labels=a"]),
    )
    .await
    .unwrap();
    let raw = fs::read_to_string(root.join(".luuna/missions/issues.jsonl")).unwrap();
    let line = raw.lines().next().unwrap();
    assert!(
        line.starts_with(r#"{"id":""#) && line.contains(r#""priority":2,"createdAt":"#),
        "{line}"
    );
}

#[tokio::test]
async fn a_duplicate_ticket_refusal_keeps_its_reason_and_fix() {
    let temp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let root = temp.path();
    call_missions_native(root, &args(&["init"])).await.unwrap();
    let created = call_missions_native(root, &args(&["create", "--title=T"]))
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    let path = root.join(".luuna/missions/issues.jsonl");
    let line = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("{line}{line}")).unwrap();
    let refused = call_missions_native(root, &args(&["update", &id, "--title=U"])).await;
    let Err(ComponentError::Missions(reason)) = refused else {
        panic!("expected the Missions reason, got {refused:?}");
    };
    let text = reason.to_string();
    assert!(
        text.contains(&format!("both hold the ticket \"{id}\"")),
        "{text}"
    );
    assert!(text.contains("lu tickets doctor --fix"), "{text}");
}
