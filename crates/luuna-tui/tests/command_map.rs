//! The command map (ADR 0076): one `lu`, each `<group> <verb>` running exactly one target.
//! The map and the help are pinned by snapshots (UPDATE_TUI_SNAPSHOTS=1 rewrites them), and the
//! component verbs are run for real on disposable stores, with no runtime and no private settings.
use luuna_tui::map::{self, Target};
use std::path::Path;
use std::process::{Command, Output, Stdio};

/// A run at the default runtime address with no token and a HOME that must never be created:
/// any path that loads or mints private settings (or starts a runtime) would create it.
fn run(cwd: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_luuna-tui"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", cwd.join("absent-home"))
        .env("USERPROFILE", cwd.join("absent-home"))
        .env("NO_COLOR", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .env("USER", "tester")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn snapshot(name: &str, actual: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(name);
    if std::env::var_os("UPDATE_TUI_SNAPSHOTS").is_some() {
        std::fs::write(&path, actual).unwrap();
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert_eq!(
        actual, expected,
        "{name} changed; review it and rerun with UPDATE_TUI_SNAPSHOTS=1"
    );
}

#[test]
fn the_map_is_pinned() {
    let mut lines = Vec::new();
    for group in map::GROUPS {
        let aliases = if group.aliases.is_empty() {
            String::new()
        } else {
            format!(" (also {})", group.aliases.join(", "))
        };
        lines.push(format!("{}{aliases}", group.word));
        for verb in group.verbs {
            let target = match verb.target {
                Target::Runtime(flat) => format!("runtime {flat}"),
                Target::Component {
                    component,
                    head,
                    tail,
                } => {
                    let mut words = format!("{component} {}", head.join(" "));
                    if !tail.is_empty() {
                        words.push_str(&format!(" <args> {}", tail.join(" ")));
                    }
                    words
                }
            };
            lines.push(format!("  {} {:<16} -> {target}", group.word, verb.word));
        }
    }
    snapshot("command-map.txt", &(lines.join("\n") + "\n"));
}

#[test]
fn help_is_pinned_and_needs_no_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let overview = run(dir.path(), &["--help"]);
    assert!(overview.status.success());
    snapshot("help-overview.txt", &text(&overview));
    for group in map::GROUPS {
        let page = run(dir.path(), &[group.word, "--help"]);
        assert!(page.status.success(), "{}", group.word);
        snapshot(&format!("help-{}.txt", group.word), &text(&page));
    }
    let record = run(dir.path(), &["memory", "record", "--help"]);
    snapshot("help-memory-record.txt", &text(&record));
    assert!(!dir.path().join("absent-home").exists());
    assert!(!dir.path().join(".luuna").exists());
}

#[test]
fn every_component_verb_has_a_lu_page() {
    let dir = tempfile::tempdir().unwrap();
    for group in map::GROUPS {
        for verb in group.verbs {
            let Target::Component {
                component, head, ..
            } = verb.target
            else {
                continue;
            };
            let page = run(dir.path(), &[group.word, verb.word, "--help"]);
            assert!(page.status.success(), "{} {}", group.word, verb.word);
            let page = text(&page);
            assert!(
                page.starts_with(&format!(
                    "luuna-tui {} {}{} [options]\n",
                    group.word, verb.word, verb.args
                )),
                "{page}"
            );
            assert!(page.contains(verb.summary));
            assert!(!page.contains("display help for command"), "{page}");
            let own = map::component_program(component);
            assert!(
                !page.contains(&format!("{own} {} ", head[0])),
                "{} {} still names {own}: {page}",
                group.word,
                verb.word
            );
            assert_eq!(
                text(&run(dir.path(), &["help", group.word, verb.word])),
                page
            );
        }
    }
    assert!(!dir.path().join(".luuna").exists());
}

#[test]
fn component_verbs_run_on_the_folders_store_like_the_old_names() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    assert!(Command::new("git")
        .arg("init")
        .arg("-q")
        .current_dir(cwd)
        .status()
        .unwrap()
        .success());
    for group in ["tickets", "memory", "prompts"] {
        let out = run(cwd, &[group, "init"]);
        assert!(
            out.status.success(),
            "{group}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    for store in ["missions", "atlas", "beacon"] {
        assert!(
            cwd.join(format!(".luuna/{store}/config.yaml")).is_file(),
            "{store}"
        );
    }
    // Tickets: an issue made in the store is ready, claimable and closable through lu tickets.
    let created = run(cwd, &["tickets", "new-issue", "--title", "First", "--json"]);
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let created: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let id = created["id"].as_str().expect("an issue id").to_string();
    let ready = run(cwd, &["tickets", "ready", "--json"]);
    assert!(ready.status.success());
    assert!(text(&ready).contains(&id));
    let shown = run(cwd, &["tickets", "show-issue", &id, "--json"]);
    assert!(shown.status.success());
    assert!(text(&shown).contains("First"));
    // `--` stays last, so the claim option is still read as an option.
    let claimed = run(cwd, &["tickets", "claim", "--json", "--", &id]);
    assert!(
        claimed.status.success(),
        "{}",
        String::from_utf8_lossy(&claimed.stderr)
    );
    let shown: serde_json::Value =
        serde_json::from_slice(&run(cwd, &["tickets", "show-issue", &id, "--json"]).stdout)
            .unwrap();
    assert!(shown.to_string().contains("in_progress"), "{shown}");
    let closed = run(cwd, &["tickets", "close", &id, "--json"]);
    assert!(closed.status.success());
    // Memory: a record made through lu memory is what lu memory search finds.
    let recorded = run(
        cwd,
        &[
            "memory",
            "record",
            "cli",
            "--type",
            "convention",
            "--description",
            "Use one lu",
            "--json",
        ],
    );
    assert!(
        recorded.status.success(),
        "{}{}",
        text(&recorded),
        String::from_utf8_lossy(&recorded.stderr)
    );
    let found = run(cwd, &["memory", "search", "Use one lu", "--json"]);
    assert!(found.status.success());
    assert!(text(&found).contains("Use one lu"));
    // Prompts: a structured prompt made through lu prompts is shown and resolved.
    let made = run(
        cwd,
        &[
            "prompts",
            "create",
            "--name",
            "review",
            "--section",
            "Role=Review it",
            "--json",
        ],
    );
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let shown = run(cwd, &["prompts", "show", "review", "--json"]);
    assert!(shown.status.success());
    assert!(text(&shown).contains("review"));
    let resolved = run(cwd, &["prompts", "resolve", "review", "--format", "json"]);
    assert!(
        resolved.status.success(),
        "{}",
        String::from_utf8_lossy(&resolved.stderr)
    );
    assert!(text(&resolved).contains("Review it"), "{}", text(&resolved));
    // Intent (ADR 0080): the store is made in the folder, an agent's sprout lands in it, and the
    // read verbs, prime, the hook setup and the guard all run through lu intent.
    let init = run(cwd, &["intent", "init", "--json"]);
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    assert!(cwd.join(".luuna/roots/config.yaml").is_file());
    let sprouted = run(
        cwd,
        &[
            "intent",
            "sprout",
            "The tool works offline",
            "--as",
            "agent:test",
            "--json",
        ],
    );
    assert!(
        sprouted.status.success(),
        "{}{}",
        text(&sprouted),
        String::from_utf8_lossy(&sprouted.stderr)
    );
    let sprouted: serde_json::Value = serde_json::from_slice(&sprouted.stdout).unwrap();
    let sprout = sprouted["id"].as_str().expect("a sprout id").to_string();
    let listed = run(cwd, &["intent", "list", "--kind", "sprout", "--json"]);
    assert!(listed.status.success());
    assert!(text(&listed).contains(&sprout), "{}", text(&listed));
    let shown = run(cwd, &["intent", "show-idea", &sprout, "--json"]);
    assert!(
        shown.status.success(),
        "{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    assert!(text(&shown).contains("works offline"));
    let primed = run(cwd, &["intent", "prime"]);
    assert!(primed.status.success());
    assert!(text(&primed).contains("lu intent"), "{}", text(&primed));
    let setup = run(cwd, &["intent", "setup", "claude", "--dry-run", "--json"]);
    assert!(setup.status.success());
    assert!(
        text(&setup).contains("\"lu intent guard\""),
        "{}",
        text(&setup)
    );
    let verified = run(cwd, &["intent", "verify"]);
    assert!(
        verified.status.success(),
        "{}{}",
        text(&verified),
        String::from_utf8_lossy(&verified.stderr)
    );
    // The human tree is refused to an agent by the guard the hooks call.
    let mut guard = Command::new(env!("CARGO_BIN_EXE_luuna-tui"));
    guard
        .args(["intent", "guard"])
        .current_dir(cwd)
        .env("LUUNA_ROOTS_AGENT", "agent:test")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = guard.spawn().unwrap();
    {
        use std::io::Write;
        let target = cwd.join(".luuna/roots/human/x.md");
        let input = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Write",
            "tool_input": {"file_path": target},
            "cwd": cwd,
        });
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
    }
    let refused = child.wait_with_output().unwrap();
    assert!(
        String::from_utf8_lossy(&refused.stdout).contains("\"deny\""),
        "{}",
        String::from_utf8_lossy(&refused.stdout)
    );
    // A human command without a terminal is refused, not run blind.
    let planted = run(cwd, &["intent", "plant", "No terminal here"]);
    assert!(!planted.status.success());
    // A component failure keeps its exit status and message.
    let missing = run(cwd, &["tickets", "close", "no-such-issue"]);
    assert!(!missing.status.success());
    // None of it needed the runtime, a token or the private settings.
    assert!(!cwd.join("absent-home").exists());
}

#[test]
fn bare_groups_and_subcommand_pages_stay_offline() {
    let dir = tempfile::tempdir().unwrap();
    for group in map::GROUPS {
        let out = run(dir.path(), &[group.word]);
        assert!(out.status.success(), "{}", group.word);
        assert!(
            text(&out).starts_with(&group.title.to_uppercase()),
            "{}",
            group.word
        );
    }
    // A subcommand's own page, in either form.
    let page = text(&run(
        dir.path(),
        &["tickets", "breakdown", "submit", "--help"],
    ));
    assert!(
        page.starts_with("luuna-tui tickets breakdown submit "),
        "{page}"
    );
    assert!(page.contains("--overwrite"), "{page}");
    assert_eq!(
        page,
        text(&run(
            dir.path(),
            &["help", "tickets", "breakdown", "submit"]
        ))
    );
    let dep = text(&run(dir.path(), &["tickets", "dep", "add", "--help"]));
    assert!(dep.starts_with("luuna-tui tickets dep add "), "{dep}");
    // Arguments sections survive.
    assert!(text(&run(dir.path(), &["tickets", "setup", "--help"])).contains("ARGUMENTS"));
    assert!(!dir.path().join("absent-home").exists());
    assert!(!dir.path().join(".luuna").exists());
}

#[test]
fn the_component_names_are_gone_and_say_what_replaced_them() {
    let dir = tempfile::tempdir().unwrap();
    let overview = text(&run(dir.path(), &["--help"]));
    for hidden in [
        "missions",
        "atlas",
        "beacon",
        "luuna-missions",
        "luuna-atlas",
        "luuna-beacon",
        "lbc",
        "create-ticket",
        "remember",
    ] {
        assert!(
            !overview
                .lines()
                .any(|l| l.trim_start().starts_with(&format!("{hidden} "))),
            "{hidden} is advertised"
        );
    }
    // Each removed name says which group replaced it (ADR 0078). The program names an old
    // agent hook may still call fail with 1, a non-blocking hook error, never 2 ("block").
    for (old, group, code) in [
        ("luuna-missions", "tickets", 1),
        ("luuna-atlas", "memory", 1),
        ("luuna-beacon", "prompts", 1),
        ("lbc", "prompts", 1),
        ("missions", "tickets", 2),
        ("mulch", "memory", 2),
        ("canopy", "prompts", 2),
    ] {
        let out = run(dir.path(), &[old, "prime"]);
        assert_eq!(out.status.code(), Some(code), "{old}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains(&format!(
                "`{old}` was removed: its commands are now `lu {group} <verb>`"
            )),
            "{old}: {err}"
        );
    }
    assert!(!dir.path().join("absent-home").exists());
}
