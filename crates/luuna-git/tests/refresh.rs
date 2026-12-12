//! Re-applying a published candidate onto a newer base (luuna-5d9d).
use luuna_git::{GitInspector, Reapplied};
use std::{fs, path::Path, process::Command};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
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
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn commit(dir: &Path, path: &str, body: &str) -> String {
    let file = dir.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, body).unwrap();
    git(dir, &["add", "--", path]);
    git(dir, &["commit", "-q", "-m", path]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A base, a candidate branch that changes `src/main.py`, and main checked
/// out at the base again.
fn repository() -> (tempfile::TempDir, String, String) {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    commit(dir.path(), "src/main.py", "a\nb\nc\n");
    let base = commit(dir.path(), "README.md", "fixture\n");
    git(dir.path(), &["checkout", "-q", "-b", "candidate"]);
    let candidate = commit(dir.path(), "src/main.py", "a\nb\nc\ncandidate\n");
    git(dir.path(), &["checkout", "-q", "main"]);
    (dir, base, candidate)
}

#[tokio::test]
async fn a_clean_merge_gives_the_tree_of_both_changes_and_moves_nothing() {
    let (dir, base, candidate) = repository();
    let onto = commit(dir.path(), "src/helper.py", "HELPER = 1\n");
    let status = git(dir.path(), &["status", "--porcelain"]);
    let inspector = GitInspector::default();
    let Reapplied::Clean(tree) = inspector
        .reapply_onto(dir.path(), &base, &onto, &candidate)
        .await
        .unwrap()
    else {
        panic!("expected a clean merge");
    };
    assert_eq!(
        git(dir.path(), &["show", &format!("{tree}:src/main.py")]),
        "a\nb\nc\ncandidate"
    );
    assert_eq!(
        git(dir.path(), &["show", &format!("{tree}:src/helper.py")]),
        "HELPER = 1"
    );
    // No ref, index entry or file of the checkout changed.
    assert_eq!(git(dir.path(), &["rev-parse", "HEAD"]), onto);
    assert_eq!(git(dir.path(), &["rev-parse", "candidate"]), candidate);
    assert_eq!(git(dir.path(), &["status", "--porcelain"]), status);
}

#[tokio::test]
async fn a_conflict_names_its_paths() {
    let (dir, base, candidate) = repository();
    let onto = commit(dir.path(), "src/main.py", "a\nb\nc\nmain\n");
    let inspector = GitInspector::default();
    assert_eq!(
        inspector
            .reapply_onto(dir.path(), &base, &onto, &candidate)
            .await
            .unwrap(),
        Reapplied::Conflicted(vec!["src/main.py".into()])
    );
    assert_eq!(git(dir.path(), &["rev-parse", "HEAD"]), onto);
    assert!(!dir.path().join(".git/MERGE_HEAD").exists());
}

#[tokio::test]
async fn a_configured_merge_driver_never_runs_and_its_path_conflicts() {
    let (dir, base, candidate) = repository();
    fs::write(
        dir.path().join(".gitattributes"),
        "src/main.py merge=custom\n",
    )
    .unwrap();
    git(dir.path(), &["add", ".gitattributes"]);
    git(dir.path(), &["commit", "-q", "-m", "attributes"]);
    let onto = commit(dir.path(), "src/main.py", "main\na\nb\nc\n");
    let marker = dir.path().join("DRIVER_RAN");
    git(
        dir.path(),
        &[
            "config",
            "merge.custom.driver",
            &format!("touch {}; false", marker.display()),
        ],
    );
    let inspector = GitInspector::default();
    assert_eq!(
        inspector
            .reapply_onto(dir.path(), &base, &onto, &candidate)
            .await
            .unwrap(),
        Reapplied::Conflicted(vec!["src/main.py".into()])
    );
    assert!(!marker.exists());
}

#[tokio::test]
async fn an_abbreviated_commit_is_refused() {
    let (dir, base, candidate) = repository();
    let inspector = GitInspector::default();
    assert!(inspector
        .reapply_onto(dir.path(), &base[..12], &base, &candidate)
        .await
        .is_err());
}
