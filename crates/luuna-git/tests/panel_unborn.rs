//! The Git tab unstages before the first commit, even after the staged file changed (ADR 0096).
use luuna_git::{GitAction, GitInspector};
use std::{fs, path::Path, process::Command};

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn an_edited_file_unstages_before_the_first_commit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    git(root, &["init", "--quiet"]);
    for name in ["one.txt", "two.txt"] {
        fs::write(root.join(name), "first\n").unwrap();
    }
    let inspector = GitInspector::default();
    let stage = GitAction::Stage { paths: Vec::new() };
    inspector.panel_act(root, &stage).await.unwrap();
    for name in ["one.txt", "two.txt"] {
        fs::write(root.join(name), "edited after staging\n").unwrap();
    }

    let one = GitAction::Unstage {
        paths: vec!["one.txt".into()],
    };
    inspector.panel_act(root, &one).await.unwrap();
    let panel = inspector.panel(root).await.unwrap();
    let one = panel.files.iter().find(|f| f.path == "one.txt").unwrap();
    assert_eq!(one.kind, "untracked", "{panel:?}");

    let all = GitAction::Unstage { paths: Vec::new() };
    inspector.panel_act(root, &all).await.unwrap();
    let panel = inspector.panel(root).await.unwrap();
    assert!(
        panel.files.iter().all(|f| f.kind == "untracked"),
        "{panel:?}"
    );
    assert_eq!(
        fs::read_to_string(root.join("two.txt")).unwrap(),
        "edited after staging\n"
    );
}
