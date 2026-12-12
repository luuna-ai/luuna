//! A plan's base stays current across Luuna's own store commits (ADR 0077).
use luuna_git::GitInspector;
use std::{fs, path::Path, process::Command};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args([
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

fn repository() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    let base = commit(dir.path(), "src/main.py", "print('base')\n");
    (dir, base)
}

#[tokio::test]
async fn store_commits_after_the_base_keep_it_current() {
    let (dir, base) = repository();
    let inspector = GitInspector::default();
    assert!(inspector
        .store_only_since(dir.path(), &base, &base)
        .await
        .unwrap());
    commit(dir.path(), ".luuna/missions/issues.jsonl", "{}\n");
    commit(
        dir.path(),
        ".gitattributes",
        ".luuna/missions/issues.jsonl merge=union\n",
    );
    let head = commit(dir.path(), ".luuna/atlas/expertise/cli.jsonl", "{}\n");
    assert!(inspector
        .store_only_since(dir.path(), &base, &head)
        .await
        .unwrap());
}

#[tokio::test]
async fn any_other_change_after_the_base_moves_it() {
    let inspector = GitInspector::default();
    // A source change between store commits.
    let (dir, base) = repository();
    commit(dir.path(), ".luuna/missions/issues.jsonl", "{}\n");
    let head = commit(dir.path(), "src/main.py", "print('moved')\n");
    assert!(!inspector
        .store_only_since(dir.path(), &base, &head)
        .await
        .unwrap());
    // A .gitattributes rule that is not a .luuna/ line.
    let (dir, base) = repository();
    let head = commit(dir.path(), ".gitattributes", "*.png binary\n");
    assert!(!inspector
        .store_only_since(dir.path(), &base, &head)
        .await
        .unwrap());
    // A file that only starts with the store's name.
    let (dir, base) = repository();
    let head = commit(dir.path(), ".luuna-notes", "x\n");
    assert!(!inspector
        .store_only_since(dir.path(), &base, &head)
        .await
        .unwrap());
    // HEAD on another line of history: the base is not its ancestor.
    let (dir, base) = repository();
    git(dir.path(), &["checkout", "-q", "--orphan", "other"]);
    let head = commit(dir.path(), ".luuna/missions/issues.jsonl", "{}\n");
    assert!(!inspector
        .store_only_since(dir.path(), &base, &head)
        .await
        .unwrap());
    // HEAD behind the base (a reset) is not the base either.
    let (dir, older) = repository();
    let newer = commit(dir.path(), ".luuna/missions/issues.jsonl", "{}\n");
    assert!(!inspector
        .store_only_since(dir.path(), &newer, &older)
        .await
        .unwrap());
}

#[tokio::test]
async fn developer_paths_between_names_changes_but_not_the_store() {
    let inspector = GitInspector::default();
    let (dir, base) = repository();
    assert!(inspector
        .developer_paths_between(dir.path(), &base, &base)
        .await
        .unwrap()
        .is_empty());
    commit(dir.path(), ".luuna/missions/issues.jsonl", "{}\n");
    commit(dir.path(), "docs/notes.md", "notes\n");
    let head = commit(dir.path(), "src/main.py", "print('moved')\n");
    let mut paths = inspector
        .developer_paths_between(dir.path(), &base, &head)
        .await
        .unwrap();
    paths.sort();
    assert_eq!(paths, ["docs/notes.md", "src/main.py"]);
    // An unknown commit is an error, never "nothing changed".
    assert!(inspector
        .developer_paths_between(dir.path(), &base, &"f".repeat(40))
        .await
        .is_err());
}
