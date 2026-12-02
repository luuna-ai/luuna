//! `onboard`: the one Luuna section (ADR 0086) in the agent instructions files rule R86 picks.
//! The section, its markers and the rule live in `agent_onboarding`, shared with Atlas and
//! Beacon, so `lu tickets onboard`, `lu memory onboard` and `lu prompts onboard` write the same
//! bytes.
use crate::{
    agent_onboarding::{self as section, Action, Status},
    command::{options, output::Envelope, Context, Failure},
    config,
    error::Error,
    gopath,
};
use std::{fs, io, path::Path};

/// A target's bytes: a file that does not exist reads as empty; any other read error is
/// refused (`--check` included, as before ADR 0086).
fn read(path: &Path) -> Result<Vec<u8>, Failure> {
    match fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(Error::io("open", path, e).into()),
    }
}
fn write(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    fs::write(path, bytes).map_err(|e| Error::io("open", path, e).into())
}
fn word(status: Status) -> &'static str {
    match status {
        Status::Missing => "missing",
        Status::Outdated => "outdated",
        Status::Current => "current",
    }
}
pub(super) fn run(c: &mut Context<'_>, args: &[String]) -> Result<(), Failure> {
    let o = options::parse(args, &[], &["stdout", "check", "json"])?;
    if !o.positionals.is_empty() {
        return Err(Failure::message("too many arguments for 'onboard'"));
    }
    let store = c.store()?;
    let root = config::project_root(store.dir());
    if !o.has("check") && o.has("stdout") {
        c.stdout.extend_from_slice(section::SECTION.as_bytes());
        return Ok(());
    }
    let targets = section::targets(&root, &|p: &Path| p.exists(), &|p: &Path| fs::read(p));
    let primary = section::join(&root, targets.write[0]);
    let file = gopath::text(&primary);
    if o.has("check") {
        let mut write = vec![];
        for name in &targets.write {
            write.push(section::status(&read(&section::join(&root, name))?));
        }
        let mut clean = false;
        for name in &targets.clean {
            clean |= section::has_block(&read(&section::join(&root, name))?);
        }
        let state = word(section::combined(&write, clean));
        let exists = primary.exists();
        if o.has("json") {
            let out = Envelope::new(true, "onboard").string("status", state);
            c.json(if exists {
                out.string("file", &file)
            } else {
                out.raw("file", b"null")
            });
        } else {
            c.stdout.extend_from_slice(
                if exists {
                    format!("Status: {state} ({file})\n")
                } else {
                    format!("Status: {state} (no {} found)\n", targets.write[0])
                }
                .as_bytes(),
            );
        }
        return Ok(());
    }
    // Every target is read before anything is written, so an unreadable one changes nothing.
    let mut changes = vec![];
    for name in &targets.write {
        let path = section::join(&root, name);
        let old = read(&path)?;
        let (next, action) = section::apply(&old);
        changes.push((path, next, Some(action)));
    }
    for name in &targets.clean {
        let path = section::join(&root, name);
        let old = read(&path)?;
        let next = section::strip(&old);
        if next != old {
            changes.push((path, next, None));
        }
    }
    let mut lines = vec![];
    for (path, next, action) in &changes {
        let shown = gopath::text(path);
        match action {
            Some(Action::Unchanged) => continue,
            Some(Action::Created) => lines.push(format!("Created {shown} with Luuna section")),
            Some(Action::Appended) => lines.push(format!("Added Luuna section to {shown}")),
            Some(Action::Updated) => lines.push(format!("Updated Luuna section in {shown}")),
            None => lines.push(format!("Removed old sections from {shown}")),
        }
        write(path, next)?;
    }
    let action = match changes[0].2 {
        Some(Action::Created) => "created",
        Some(Action::Appended) => "appended",
        Some(Action::Unchanged) if lines.is_empty() => "unchanged",
        _ => "updated",
    };
    if o.has("json") {
        c.json(
            Envelope::new(true, "onboard")
                .string("action", action)
                .string("file", &file),
        );
    } else if lines.is_empty() {
        c.success(b"Luuna section is already up to date");
    } else {
        for line in lines {
            c.success(line.as_bytes());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_onboarding::{
        apply, has_block, lu_prime, memory_hook, memory_prime, prime_hook, strip, targets,
        tickets_guard, tickets_prime, Targets, END, OLD, SECTION, START,
    };
    use crate::config_tree::tree::test_support::{invoke, project, store};

    fn block() -> &'static str {
        &SECTION[..SECTION.len() - 1]
    }
    fn old(pair: usize, body: &str) -> String {
        format!("{}\n{body}\n{}", OLD[pair].0, OLD[pair].1)
    }
    fn json(out: &crate::command::Outcome) -> serde_json::Value {
        serde_json::from_slice(&out.stdout).unwrap()
    }

    #[test]
    fn section_names_lu_prime_and_every_group() {
        assert!(SECTION.starts_with("<!-- luuna:start -->\n"));
        assert!(SECTION.ends_with("<!-- luuna:end -->\n"));
        for needle in [
            "<!-- luuna-onboard:v1 -->",
            "`lu prime`",
            "`lu memory prime`",
            "lu tickets",
            "lu prompts",
            "<!-- missions-onboard:v0.6.0 -->",
            ") v0.6.0 for",
            "any session-close reminder the project configures",
        ] {
            assert!(SECTION.contains(needle), "{needle}");
        }
        for needle in [
            "## Project Expertise (Atlas)",
            "github.com/luuna-ai/luuna-",
            "SPEC.md",
            "lu memory learn",
            "Before you finish",
            "Before You Finish",
            "SESSION CLOSE",
        ] {
            assert!(!SECTION.contains(needle), "{needle}");
        }
        for (start, end) in OLD {
            assert!(
                !SECTION.contains(start) && !SECTION.contains(end),
                "{start}"
            );
        }
        assert_eq!(SECTION.matches(START).count(), 1);
        assert_eq!(SECTION.matches(END).count(), 1);
    }

    #[test]
    fn apply_creates_appends_and_is_idempotent() {
        assert_eq!(apply(b""), (SECTION.as_bytes().to_vec(), Action::Created));
        assert_eq!(
            apply(b"notes"),
            (format!("notes\n\n{SECTION}").into_bytes(), Action::Appended)
        );
        let (once, action) = apply(b"notes\n");
        assert_eq!(action, Action::Appended);
        assert_eq!(once, format!("notes\n\n{SECTION}").into_bytes());
        assert_eq!(apply(&once), (once.clone(), Action::Unchanged));
        assert_eq!(section::status(&once), Status::Current);
        assert_eq!(section::status(b"notes\n"), Status::Missing);
        assert_eq!(section::status(old(0, "x").as_bytes()), Status::Outdated);
    }

    #[test]
    fn three_old_sections_become_one_in_place() {
        let (m, a, b) = (old(0, "tickets"), old(2, "memory"), old(4, "prompts"));
        let expected = format!("# Top\n\n{}\n", block()).into_bytes();
        for ending in ["\n", "\n\n"] {
            let input = format!("# Top\n\n{m}\n\n{a}\n\n{b}{ending}");
            let (once, action) = apply(input.as_bytes());
            assert_eq!(action, Action::Updated);
            assert_eq!(once, expected, "{}", String::from_utf8_lossy(&once));
            assert_eq!(apply(&once), (once.clone(), Action::Unchanged));
        }
        // The first block takes the section; text between blocks stays.
        let input = format!("{a}\n\nmiddle\n\n{m}\n");
        assert_eq!(
            apply(input.as_bytes()).0,
            format!("{}\n\nmiddle\n", block()).into_bytes()
        );
        // The earlier names of Missions and Atlas are replaced the same way.
        let input = format!("# Top\n{}\n{}\n# After\n", old(1, "s"), old(3, "m"));
        assert_eq!(
            apply(input.as_bytes()).0,
            format!("# Top\n{}\n# After\n", block()).into_bytes()
        );
        // A Luuna block takes precedence over an old one before it, which goes with the line
        // endings after it at the start of the file.
        let input = format!("{m}\n\n{START}\nold\n{END}\n\n# After\n");
        assert_eq!(
            apply(input.as_bytes()).0,
            format!("{}\n\n# After\n", block()).into_bytes()
        );
    }

    #[test]
    fn dangling_and_reversed_markers_stay_text() {
        // A start with no end, an end before its start, a start followed by another start of
        // the same pair: all text, and nothing is lost.
        let input = format!("{START} intro\n{}\nkeep\n{}\n", OLD[0].1, old(0, "x"));
        let (once, _) = apply(input.as_bytes());
        assert_eq!(
            once,
            format!("{START} intro\n{}\nkeep\n{}\n", OLD[0].1, block()).into_bytes()
        );
        assert_eq!(apply(&once).1, Action::Unchanged);
        let input = format!("{} a\n{} b\n{}\n", OLD[2].0, OLD[2].0, OLD[2].1);
        assert_eq!(
            apply(input.as_bytes()).0,
            format!("{} a\n{}\n", OLD[2].0, block()).into_bytes()
        );
        let reversed = format!("{}\n{}\n", OLD[4].1, OLD[4].0);
        assert!(!has_block(reversed.as_bytes()));
        assert_eq!(
            apply(reversed.as_bytes()),
            (
                format!("{reversed}\n{SECTION}").into_bytes(),
                Action::Appended
            )
        );
        // A block that starts inside an earlier block goes with it.
        let input = format!("{}\n{}\n{}\nafter", OLD[0].0, old(2, "inner"), OLD[0].1);
        assert_eq!(
            apply(input.as_bytes()).0,
            format!("{}\nafter", block()).into_bytes()
        );
    }

    #[test]
    fn invalid_bytes_outside_blocks_are_kept() {
        let mut input = b"before\xff\n".to_vec();
        input.extend_from_slice(old(0, "x").as_bytes());
        input.extend_from_slice(b"\nafter\xfe");
        let mut expected = b"before\xff\n".to_vec();
        expected.extend_from_slice(block().as_bytes());
        expected.extend_from_slice(b"\nafter\xfe");
        assert_eq!(apply(&input), (expected, Action::Updated));
        assert_eq!(apply(b"\xff"), {
            let mut v = b"\xff\n\n".to_vec();
            v.extend_from_slice(SECTION.as_bytes());
            (v, Action::Appended)
        });
    }

    #[test]
    fn strip_removes_every_block() {
        let input = format!("@AGENTS.md\n\n{}\n\n{SECTION}", old(0, "x"));
        assert_eq!(strip(input.as_bytes()), b"@AGENTS.md\n");
        assert_eq!(strip(format!("{}\n", old(2, "x")).as_bytes()), b"");
        assert_eq!(
            strip(format!("{}\n\n# Notes\n", old(4, "x")).as_bytes()),
            b"# Notes\n"
        );
        assert_eq!(strip(b"plain\n"), b"plain\n");
    }

    #[test]
    fn targets_follow_r86() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let r86 = || targets(root, &|p: &Path| p.exists(), &|p: &Path| fs::read(p));
        let want = |write: &[&'static str], clean: &[&'static str]| Targets {
            write: write.to_vec(),
            clean: clean.to_vec(),
        };
        assert_eq!(r86(), want(&["CLAUDE.md"], &[]));
        fs::create_dir(root.join(".codex")).unwrap();
        assert_eq!(r86(), want(&["AGENTS.md"], &[]));
        fs::remove_dir(root.join(".codex")).unwrap();
        fs::create_dir(root.join(".pi")).unwrap();
        assert_eq!(r86(), want(&["AGENTS.md"], &[]));
        fs::remove_dir(root.join(".pi")).unwrap();
        fs::write(root.join("AGENTS.md"), "# Agents\n").unwrap();
        assert_eq!(r86(), want(&["AGENTS.md"], &[]));
        fs::write(root.join("CLAUDE.md"), "# Claude\n").unwrap();
        assert_eq!(r86(), want(&["CLAUDE.md", "AGENTS.md"], &[]));
        for pointer in ["@AGENTS.md\n", "See @AGENTS.md", "x\t@./AGENTS.md\n"] {
            fs::write(root.join("CLAUDE.md"), pointer).unwrap();
            assert_eq!(r86(), want(&["AGENTS.md"], &["CLAUDE.md"]), "{pointer}");
        }
        for not in ["@AGENTS.md.", "`@AGENTS.md`", "@../AGENTS.md"] {
            fs::write(root.join("CLAUDE.md"), not).unwrap();
            assert_eq!(r86(), want(&["CLAUDE.md", "AGENTS.md"], &[]), "{not}");
        }
        // Inside an old block the word does not count.
        fs::write(root.join("CLAUDE.md"), old(0, "@AGENTS.md")).unwrap();
        assert_eq!(r86(), want(&["CLAUDE.md", "AGENTS.md"], &[]));
        fs::remove_file(root.join("CLAUDE.md")).unwrap();
        fs::remove_file(root.join("AGENTS.md")).unwrap();
        fs::create_dir(root.join(".claude")).unwrap();
        fs::write(root.join(".claude/CLAUDE.md"), "# Nested\n").unwrap();
        assert_eq!(r86(), want(&[".claude/CLAUDE.md"], &[]));
        fs::write(root.join(".claude/CLAUDE.md"), "@../AGENTS.md\n").unwrap();
        assert_eq!(r86(), want(&["AGENTS.md"], &[".claude/CLAUDE.md"]));
        fs::write(root.join(".claude/CLAUDE.md"), "@AGENTS.md\n").unwrap();
        assert_eq!(r86(), want(&[".claude/CLAUDE.md"], &[]));
        // A CLAUDE.md that cannot be read (a folder) is not a pointer.
        fs::create_dir(root.join("CLAUDE.md")).unwrap();
        assert_eq!(r86(), want(&["CLAUDE.md"], &[]));
    }

    #[test]
    fn hook_commands_are_recognised() {
        for c in ["lu prime", "  lu prime --budget 9", "lu\tprime"] {
            assert!(lu_prime(c) && prime_hook(c), "{c}");
        }
        for c in [
            "lu tickets prime --compact",
            "luuna-missions prime",
            "lm prime",
            "sd prime",
            "seeds prime",
        ] {
            assert!(tickets_prime(c) && prime_hook(c) && !lu_prime(c), "{c}");
        }
        for c in [
            "lu memory prime",
            "luuna-atlas prime",
            "mulch prime",
            "ml prime",
        ] {
            assert!(memory_prime(c) && prime_hook(c) && !lu_prime(c), "{c}");
        }
        for c in ["lu tickets guard", "luuna-missions guard", "sd guard"] {
            assert!(tickets_guard(c) && !prime_hook(c) && !memory_hook(c), "{c}");
        }
        for c in ["lu memory hook", "luuna-atlas hook", "mulch hook"] {
            assert!(memory_hook(c) && !prime_hook(c) && !tickets_guard(c), "{c}");
        }
        for c in [
            "lu primes",
            "lu prime-x",
            "echo lu prime",
            "luprime",
            "lu tickets primer",
            "lmao prime",
            "",
        ] {
            assert!(!prime_hook(c), "{c}");
        }
    }

    #[test]
    fn stdout_prints_the_section_and_writes_nothing() {
        let t = project("project: demo\nversion: \"1\"\n");
        let out = invoke(t.path(), &["onboard", "--stdout"]);
        assert_eq!(out.exit_code, 0);
        assert_eq!(out.stdout, SECTION.as_bytes());
        assert!(!t.path().join("CLAUDE.md").exists());
        assert!(!t.path().join("AGENTS.md").exists());
    }

    #[test]
    fn check_reports_missing_outdated_current() {
        let t = project("project: demo\nversion: \"1\"\n");
        let check = |args: &[&str]| invoke(t.path(), args);
        let out = check(&["onboard", "--check", "--json"]);
        assert_eq!(json(&out)["status"], "missing");
        assert_eq!(json(&out)["file"], serde_json::Value::Null);
        assert_eq!(
            check(&["onboard", "--check"]).stdout,
            b"Status: missing (no CLAUDE.md found)\n"
        );
        let file = t.path().join("CLAUDE.md");
        for (raw, state) in [
            ("# Notes\n".to_string(), "missing"),
            (old(1, "old"), "outdated"),
            (format!("{}\n{SECTION}", old(0, "old")), "outdated"),
            (format!("# Notes\n\n{SECTION}"), "current"),
        ] {
            fs::write(&file, &raw).unwrap();
            let out = check(&["onboard", "--check", "--json"]);
            assert_eq!(out.exit_code, 0);
            assert_eq!(json(&out)["status"], state, "{raw}");
            assert_eq!(json(&out)["file"], gopath::text(&file));
            assert_eq!(
                check(&["onboard", "--check"]).stdout,
                format!("Status: {state} ({})\n", file.display()).into_bytes()
            );
        }
        // With AGENTS.md beside it, both files must be current.
        fs::write(t.path().join("AGENTS.md"), "# Agents\n").unwrap();
        assert_eq!(
            json(&check(&["onboard", "--check", "--json"]))["status"],
            "outdated"
        );
        assert_eq!(
            fs::read(&file).unwrap(),
            format!("# Notes\n\n{SECTION}").into_bytes()
        );
    }

    #[test]
    fn check_fails_on_an_unreadable_target_as_before() {
        let t = project("project: demo\nversion: \"1\"\n");
        let folder = t.path().join("CLAUDE.md");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("inner.md"), b"inner").unwrap();
        for args in [
            &["onboard", "--check"][..],
            &["onboard", "--check", "--json"],
            &["onboard"],
            &["onboard", "--json"],
        ] {
            // The command fails with the read error (the CLI exits 1 with it on stderr) and
            // prints nothing.
            let failed = crate::command::run(&crate::command::Invocation::new(
                t.path(),
                args.iter().copied(),
            ));
            match failed {
                Err(Error::Io {
                    operation, path, ..
                }) => assert_eq!((operation, path), ("open", folder.clone()), "{args:?}"),
                other => panic!("{args:?}: {other:?}"),
            }
            assert!(folder.is_dir());
            assert_eq!(fs::read(folder.join("inner.md")).unwrap(), b"inner");
            assert!(!t.path().join("AGENTS.md").exists());
        }
    }

    #[test]
    fn old_sections_are_replaced_once_and_a_rerun_is_a_no_op() {
        let t = project("project: demo\nversion: \"1\"\n");
        let file = t.path().join("CLAUDE.md");
        fs::write(
            &file,
            format!(
                "# Notes\n\n{}\n\n{}\n\n{}\n\n# After\n",
                old(
                    0,
                    "## Issue Tracking (Missions)\n<!-- missions-onboard-schema:10 -->"
                ),
                old(2, "## Project Expertise (Atlas)"),
                old(4, "## Prompt Management (Luuna Beacon)")
            ),
        )
        .unwrap();
        let out = invoke(t.path(), &["onboard", "--json"]);
        assert_eq!(json(&out)["action"], "updated");
        let once = fs::read_to_string(&file).unwrap();
        assert_eq!(once, format!("# Notes\n\n{}\n\n# After\n", block()));
        let out = invoke(t.path(), &["onboard", "--json"]);
        assert_eq!(json(&out)["action"], "unchanged");
        assert_eq!(fs::read_to_string(&file).unwrap(), once);
        let out = invoke(t.path(), &["onboard"]);
        assert_eq!(
            out.stdout,
            "✓ Luuna section is already up to date\n".as_bytes()
        );
        let out = invoke(t.path(), &["onboard", "--check", "--json"]);
        assert_eq!(json(&out)["status"], "current");
    }

    #[test]
    fn a_pointer_claude_md_stays_a_pointer() {
        let t = project("project: demo\nversion: \"1\"\n");
        let claude = t.path().join("CLAUDE.md");
        let agents = t.path().join("AGENTS.md");
        fs::write(&claude, format!("@AGENTS.md\n\n{}\n", old(0, "old"))).unwrap();
        let out = invoke(t.path(), &["onboard", "--check", "--json"]);
        assert_eq!(json(&out)["status"], "outdated");
        assert_eq!(json(&out)["file"], serde_json::Value::Null);
        let out = invoke(t.path(), &["onboard"]);
        assert_eq!(out.exit_code, 0);
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains(&format!("Created {} with Luuna section", agents.display())));
        assert!(text.contains(&format!("Removed old sections from {}", claude.display())));
        assert_eq!(fs::read(&claude).unwrap(), b"@AGENTS.md\n");
        assert_eq!(fs::read(&agents).unwrap(), SECTION.as_bytes());
        let out = invoke(t.path(), &["onboard", "--check", "--json"]);
        assert_eq!(json(&out)["status"], "current");
        assert_eq!(json(&out)["file"], gopath::text(&agents));
    }

    #[test]
    fn both_files_get_the_section() {
        let t = project("project: demo\nversion: \"1\"\n");
        let claude = t.path().join("CLAUDE.md");
        let agents = t.path().join("AGENTS.md");
        fs::write(&claude, format!("# Claude\n\n{}\n", old(0, "old"))).unwrap();
        fs::write(&agents, "# Agents").unwrap();
        let out = invoke(t.path(), &["onboard", "--json"]);
        assert_eq!(json(&out)["action"], "updated");
        assert_eq!(json(&out)["file"], gopath::text(&claude));
        assert_eq!(
            fs::read_to_string(&claude).unwrap(),
            format!("# Claude\n\n{}\n", block())
        );
        assert_eq!(
            fs::read_to_string(&agents).unwrap(),
            format!("# Agents\n\n{SECTION}")
        );
        // The primary is current, AGENTS.md lost its section: the action names the change.
        fs::write(&agents, "# Agents\n").unwrap();
        let out = invoke(t.path(), &["onboard", "--json"]);
        assert_eq!(json(&out)["action"], "updated");
        assert_eq!(
            fs::read_to_string(&agents).unwrap(),
            format!("# Agents\n\n{SECTION}")
        );
        let out = invoke(t.path(), &["onboard", "--json"]);
        assert_eq!(json(&out)["action"], "unchanged");
    }

    #[test]
    fn onboard_leaves_the_parent_of_the_temporary_project_unchanged() {
        let p = tempfile::tempdir().unwrap();
        let mut before = vec![];
        for name in ["sentinel", "CLAUDE.md", "AGENTS.md"] {
            let path = p.path().join(name);
            fs::write(&path, name.as_bytes()).unwrap();
            before.push((
                path.clone(),
                fs::read(&path).unwrap(),
                fs::metadata(&path).unwrap().permissions(),
            ));
        }
        let root = p.path().join("project");
        store(&root, "project: demo\nversion: \"1\"\n");
        assert_eq!(invoke(&root, &["onboard"]).exit_code, 0);
        assert!(root.join("CLAUDE.md").is_file());
        for (path, bytes, mode) in before {
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert_eq!(fs::metadata(path).unwrap().permissions(), mode);
        }
        assert_eq!(fs::read_dir(p.path()).unwrap().count(), 4);
    }
}
