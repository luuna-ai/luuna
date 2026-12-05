//! Moving records between a domain's live file and its archive never leaves
//! them in neither file (review finding 1): the archive is written first,
//! while the live file's lock is still held, and restore writes the live file
//! before removing the archive row.
mod support;
use luuna_atlas::{
    lifecycle,
    options::{Context, Env, GlobalOptions},
    CommandOutput,
};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;
use support::project::{Project, Sandbox, Step};

const ROWS: &str = concat!(
    "{\"id\":\"mx-aaaa\",\"type\":\"convention\",\"content\":\"Prefer exact checks.\",\"classification\":\"tactical\",\"recorded_at\":\"2026-01-01T00:00:00.000Z\"}\n",
    "{\"id\":\"mx-bbbb\",\"type\":\"failure\",\"description\":\"Flaky check\",\"resolution\":\"Use deterministic checks.\",\"classification\":\"foundational\",\"recorded_at\":\"2026-01-02T00:00:00.000Z\"}\n",
);

fn project(sandbox: &Sandbox) -> Project {
    let p = sandbox.project("rust", true);
    for step in [Step::Init, Step::Add("core".into())] {
        assert_eq!(p.rust(&step).exit_code, 0);
    }
    p.write(".luuna/atlas/expertise/core.jsonl", ROWS);
    p
}

fn live(p: &Project) -> PathBuf {
    p.atlas_dir().join("expertise/core.jsonl")
}

fn archive(p: &Project) -> PathBuf {
    p.atlas_dir().join("archive/core.jsonl")
}

/// Whether the file holds a record with this id, or this text.
fn holds(path: &Path, id: &str) -> bool {
    let needle = if id.starts_with("mx-") {
        format!("\"id\":\"{id}\"")
    } else {
        id.to_owned()
    };
    std::fs::read_to_string(path).is_ok_and(|text| text.contains(&needle))
}

/// Runs `lu memory <command> <positional…> --json` in `dir`.
fn run(
    dir: PathBuf,
    env: Vec<(OsString, OsString)>,
    command: &str,
    positional: &[&str],
    flags: &[(&str, &str)],
) -> CommandOutput {
    let mut args: Vec<String> = vec![command.into()];
    args.extend(positional.iter().map(|s| (*s).to_owned()));
    args.push("--json".into());
    let mut globals = GlobalOptions::prescan(&args);
    globals.set("json", &["true".to_owned()]);
    let ctx = Context {
        root: dir.clone(),
        cwd: dir,
        env: Env::fixed(env, args.clone(), false),
        globals,
    };
    let flags = flags
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let positional: Vec<String> = positional.iter().map(|s| (*s).to_owned()).collect();
    lifecycle::run(
        &ctx,
        command,
        &positional,
        &lifecycle::Options {
            flags,
            input: Vec::new(),
        },
    )
}

#[test]
fn archive_writes_the_archive_before_it_rewrites_the_live_file() {
    let sandbox = Sandbox::without_go();
    let p = project(&sandbox);
    std::fs::create_dir_all(archive(&p).parent().unwrap()).unwrap();
    // Another writer holds the archive. The archive command waits for it
    // while still holding the live file, which it has not rewritten yet.
    let held = luuna_fs::acquire(&archive(&p)).unwrap();
    let worker = {
        let (dir, env) = (p.dir.clone(), p.run_env());
        std::thread::spawn(move || {
            run(
                dir,
                env,
                "archive",
                &["core", "mx-aaaa"],
                &[("reason", "fixture")],
            )
        })
    };
    std::thread::sleep(Duration::from_millis(400));
    assert!(!worker.is_finished());
    assert!(
        holds(&live(&p), "mx-aaaa"),
        "the live file keeps the record until the archive holds it"
    );
    assert!(!holds(&archive(&p), "mx-aaaa"));
    drop(held);
    let out = worker.join().unwrap();
    assert_eq!(out.exit_code, 0, "{}", out.stderr);
    assert!(!holds(&live(&p), "mx-aaaa"));
    assert!(holds(&live(&p), "mx-bbbb"));
    assert!(holds(&archive(&p), "mx-aaaa"));
}

#[test]
fn a_failed_archive_write_leaves_the_live_file_unchanged() {
    let sandbox = Sandbox::without_go();
    let p = project(&sandbox);
    let before = std::fs::read(live(&p)).unwrap();
    // The archive cannot be written: its path is a folder.
    std::fs::create_dir_all(archive(&p).join("held")).unwrap();
    let out = run(
        p.dir.clone(),
        p.run_env(),
        "archive",
        &["core", "mx-aaaa"],
        &[("reason", "fixture")],
    );
    assert_ne!(out.exit_code, 0);
    assert_eq!(std::fs::read(live(&p)).unwrap(), before);
}

#[test]
fn restore_moves_the_record_back_and_refuses_a_live_duplicate() {
    let sandbox = Sandbox::without_go();
    let p = project(&sandbox);
    let env = p.run_env();
    let out = run(
        p.dir.clone(),
        env.clone(),
        "archive",
        &["core", "mx-aaaa"],
        &[("reason", "fixture")],
    );
    assert_eq!(out.exit_code, 0, "{}", out.stderr);

    // Restore waits for the archive while holding the live file, and has
    // changed neither file while it waits.
    let held = luuna_fs::acquire(&archive(&p)).unwrap();
    let (live_before, archive_before) = (
        std::fs::read(live(&p)).unwrap(),
        std::fs::read(archive(&p)).unwrap(),
    );
    let worker = {
        let (dir, env) = (p.dir.clone(), env.clone());
        std::thread::spawn(move || run(dir, env, "restore", &["mx-aaaa"], &[]))
    };
    std::thread::sleep(Duration::from_millis(400));
    assert!(!worker.is_finished());
    assert!(
        luuna_fs::lock_path(&live(&p)).exists(),
        "restore holds the live file first"
    );
    assert_eq!(std::fs::read(live(&p)).unwrap(), live_before);
    assert_eq!(std::fs::read(archive(&p)).unwrap(), archive_before);
    drop(held);
    let out = worker.join().unwrap();
    assert_eq!(out.exit_code, 0, "{}", out.stderr);
    assert!(holds(&live(&p), "mx-aaaa"));
    assert!(!holds(&archive(&p), "mx-aaaa"));
}

#[test]
fn compact_archives_its_sources_before_it_rewrites_the_live_file() {
    let sandbox = Sandbox::without_go();
    let p = project(&sandbox);
    std::fs::create_dir_all(archive(&p).parent().unwrap()).unwrap();
    let held = luuna_fs::acquire(&archive(&p)).unwrap();
    let worker = {
        let (dir, env) = (p.dir.clone(), p.run_env());
        std::thread::spawn(move || {
            run(
                dir,
                env,
                "compact",
                &["core"],
                &[
                    ("apply", "true"),
                    ("records", "mx-aaaa,mx-bbbb"),
                    ("type", "convention"),
                    ("content", "One merged convention."),
                ],
            )
        })
    };
    std::thread::sleep(Duration::from_millis(400));
    assert!(!worker.is_finished());
    assert!(holds(&live(&p), "mx-aaaa") && holds(&live(&p), "mx-bbbb"));
    drop(held);
    let out = worker.join().unwrap();
    assert_eq!(out.exit_code, 0, "{}", out.stderr);
    assert!(!holds(&live(&p), "mx-aaaa"));
    assert!(holds(&live(&p), "One merged convention."));
    assert!(holds(&archive(&p), "mx-aaaa") && holds(&archive(&p), "mx-bbbb"));
}
