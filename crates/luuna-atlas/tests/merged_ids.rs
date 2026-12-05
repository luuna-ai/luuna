//! After a union merge one record id can sit on two lines of a domain file.
//! Delete and archive act on every copy, edits refuse, and doctor reports it.
use luuna_atlas::{
    commands, json,
    options::{Context, Env, GlobalOptions},
    tooling, CommandOutput,
};
use std::path::Path;

fn run(root: &Path, args: &[&str]) -> CommandOutput {
    let mut argv: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    argv.push("--json".into());
    let ctx = Context {
        root: root.to_owned(),
        cwd: root.to_owned(),
        env: Env::fixed(
            [("HOME", root.join("home").display().to_string())],
            argv.clone(),
            false,
        ),
        globals: GlobalOptions::prescan(&argv),
    };
    tooling::run(&ctx, &argv, b"")
}

/// A project whose `notes` domain holds one record twice, as a union merge of
/// two branches that both edited it leaves it, plus one unrelated record.
fn merged() -> (tempfile::TempDir, String, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("home")).unwrap();
    commands::init(root).unwrap();
    commands::add(root, "notes").unwrap();
    for content in ["Use tabs", "Prefer small PRs"] {
        let out = run(root, &["record", "notes", content, "--type", "convention"]);
        assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
    }
    let file = root.join(".luuna/atlas/expertise/notes.jsonl");
    let text = std::fs::read_to_string(&file).unwrap();
    let first = text.lines().next().unwrap().to_owned();
    let edited = first.replace("Use tabs", "Use tabs, width 4");
    std::fs::write(&file, format!("{text}{edited}\n")).unwrap();
    let parsed = json::parse(&first).unwrap();
    let id = parsed
        .as_object()
        .unwrap()
        .get("id")
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    (dir, id, file)
}

#[test]
fn delete_removes_every_copy_of_a_merged_record() {
    let (dir, id, file) = merged();
    let out = run(dir.path(), &["delete", "notes", &id]);
    assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
    let left = std::fs::read_to_string(&file).unwrap();
    assert!(!left.contains(&id), "{left}");
    assert!(left.contains("Prefer small PRs"));
}

#[test]
fn archive_moves_every_copy_of_a_merged_record() {
    let (dir, id, file) = merged();
    let out = run(dir.path(), &["archive", "notes", &id, "--reason", "done"]);
    assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
    assert!(!std::fs::read_to_string(&file).unwrap().contains(&id));
    let archive = dir.path().join(".luuna/atlas/archive/notes.jsonl");
    let archived = std::fs::read_to_string(archive).unwrap();
    assert_eq!(archived.matches(id.as_str()).count(), 2, "{archived}");
}

#[test]
fn edit_refuses_a_repeated_id_and_changes_nothing() {
    let (dir, id, file) = merged();
    let before = std::fs::read(&file).unwrap();
    let out = run(
        dir.path(),
        &["edit", "notes", &id, "--content", "Use spaces"],
    );
    assert_ne!(out.exit_code, 0);
    let text = format!("{}{}", out.stdout, out.stderr);
    assert!(text.contains("appears 2 times"), "{text}");
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[test]
fn doctor_reports_a_repeated_id() {
    let (dir, id, _file) = merged();
    let out = run(dir.path(), &["doctor"]);
    let report = json::parse(&out.stdout).unwrap();
    let field = |v: &json::Value, k: &str| v.as_object().unwrap().get(k).cloned().unwrap();
    let check = field(&report, "checks")
        .as_array()
        .unwrap()
        .iter()
        .find(|c| field(c, "name").as_str() == Some("duplicate-ids"))
        .cloned()
        .unwrap();
    assert_eq!(field(&check, "status").as_str(), Some("warn"));
    let details = field(&check, "details");
    let detail = details.as_array().unwrap()[0].as_str().unwrap().to_owned();
    assert!(
        detail.starts_with(&format!("notes: {id} appears on lines 1, 3")),
        "{detail}"
    );
}
