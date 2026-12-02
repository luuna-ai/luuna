//! The component verbs (`lu tickets|memory|prompts …`) need no checkout or runtime setup.
use std::process::{Command, Stdio};
fn run(cwd: &std::path::Path, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_luuna-tui"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW for native test fixtures.
    }
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", cwd.join("absent-home"))
        .env("LUUNA_BUN", cwd.join("missing-bun"))
        .stdin(Stdio::null())
        .output()
        .unwrap()
}
#[test]
fn native_commands_work_outside_checkout_without_private_settings() {
    let dir = tempfile::tempdir().unwrap();
    for (group, name) in [
        ("memory", "atlas"),
        ("prompts", "beacon"),
        ("tickets", "missions"),
    ] {
        let out = run(dir.path(), &[group, "init"]);
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(dir
            .path()
            .join(format!(".luuna/{name}/config.yaml"))
            .is_file());
    }
    assert!(!dir.path().join("absent-home").exists());
    let out = run(dir.path(), &["memory", "edit", "no-domain", "no-id"]);
    assert!(!out.status.success());
}
#[cfg(unix)]
#[test]
fn piped_input_reaches_the_component_and_runtime_settings_never_load() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    assert!(run(dir.path(), &["memory", "init"]).status.success());
    let mut child = Command::new(env!("CARGO_BIN_EXE_luuna-tui"))
        .args([
            "memory",
            "record",
            "example",
            "--type",
            "convention",
            "--stdin",
            "--json",
        ])
        .current_dir(dir.path())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir.path().join("absent-home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"content":"Piped native memory","type":"convention"}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["success"],
        true
    );
    let stored = run(
        dir.path(),
        &["memory", "search", "Piped native memory", "--json"],
    );
    assert!(stored.status.success());
    assert!(String::from_utf8_lossy(&stored.stdout).contains("Piped native memory"));
    assert!(!dir.path().join("absent-home").exists());
}

/// An earlier install's link (`luuna-atlas` → this executable) only says what replaced it, and
/// exits 1 so an old agent hook that calls it is a non-blocking error.
#[cfg(unix)]
#[test]
fn an_old_installed_link_says_what_replaced_it() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("luuna-atlas");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_luuna-tui"), &link).unwrap();
    let out = Command::new(link)
        .args(["hook"])
        .current_dir(dir.path())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("`luuna-atlas` was removed"), "{err}");
    assert!(err.contains("lu memory setup claude"), "{err}");
    assert!(!dir.path().join(".luuna").exists());
}

#[cfg(windows)]
#[test]
fn an_old_exe_copy_says_what_replaced_it_before_private_settings() {
    let dir = tempfile::tempdir().unwrap();
    let alias = dir.path().join("luuna-atlas.exe");
    std::fs::copy(env!("CARGO_BIN_EXE_luuna-tui"), &alias).unwrap();
    let private = dir.path().join("private");
    std::fs::create_dir(&private).unwrap();
    std::fs::write(
        private.join("environment.json"),
        b"invalid private settings must not load",
    )
    .unwrap();
    use std::os::windows::process::CommandExt;
    for name in ["luuna-atlas.exe", "LUUNA-ATLAS.EXE"] {
        let out = Command::new(dir.path().join(name))
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .args(["--version"])
            .current_dir(dir.path())
            .env_clear()
            .env("LUUNA_TUI_CONFIG", dir.path().join("tui.json"))
            .env("PATH", dir.path().join("no-tools"))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{name}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("was removed"));
    }
    assert_eq!(
        std::fs::read(private.join("environment.json")).unwrap(),
        b"invalid private settings must not load"
    );
}

#[test]
fn removed_component_names_say_what_replaced_them() {
    let dir = tempfile::tempdir().unwrap();
    for (old, group) in [
        ("missions", "tickets"),
        ("atlas", "memory"),
        ("beacon", "prompts"),
        ("lms", "tickets"),
        ("lat", "memory"),
        ("seeds", "tickets"),
        ("canopy", "prompts"),
    ] {
        let out = run(dir.path(), &[old, "init"]);
        assert_eq!(out.status.code(), Some(2), "{old}");
        let message = String::from_utf8_lossy(&out.stderr);
        assert!(
            message.contains(&format!("`{old}` was removed"))
                && message.contains(&format!("lu {group} <verb>")),
            "{message}"
        );
    }
    assert!(
        !dir.path().join(".luuna").exists(),
        "a removed name runs nothing"
    );
}

/// What an earlier `luuna-atlas setup` wrote is replaced, not duplicated (ADR 0078): the Codex
/// block (a second one would declare `[features]` twice) and the pre-commit section (the old one
/// checks for `luuna-atlas` and would skip validation silently).
#[cfg(unix)]
#[test]
fn memory_setup_replaces_what_the_old_name_installed() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(cwd)
        .status()
        .unwrap()
        .success());
    assert!(run(cwd, &["memory", "init"]).status.success());
    std::fs::create_dir(cwd.join(".codex")).unwrap();
    std::fs::write(
        cwd.join(".codex/config.toml"),
        "[model]\nname = \"x\"\n\n# luuna-atlas:start — managed by `luuna-atlas setup codex`\n[features]\ncodex_hooks = true\n\n[[hooks.SessionStart]]\n\n[[hooks.SessionStart.hooks]]\ntype = \"command\"\ncommand = \"luuna-atlas prime\"\nstatusMessage = \"Loading luuna-atlas expertise\"\n# luuna-atlas:end\n",
    )
    .unwrap();
    std::fs::write(
        cwd.join(".git/hooks/pre-commit"),
        "#!/bin/sh\necho mine\n\n# luuna-atlas:start\nif command -v luuna-atlas >/dev/null 2>&1; then\n  luuna-atlas validate\nfi\n# luuna-atlas:end\n",
    )
    .unwrap();
    for _ in 0..2 {
        assert!(run(cwd, &["memory", "setup", "codex"]).status.success());
        assert!(run(cwd, &["memory", "setup", "--hooks"]).status.success());
    }
    // The untouched rule an earlier `luuna-atlas setup cursor` wrote is replaced; an edited one
    // is still refused.
    let rule = cwd.join(".cursor/rules/luuna-atlas.mdc");
    assert!(run(cwd, &["memory", "setup", "cursor"]).status.success());
    let current = std::fs::read_to_string(&rule).unwrap();
    std::fs::write(&rule, current.replace("lu memory", "luuna-atlas")).unwrap();
    assert!(run(cwd, &["memory", "setup", "cursor"]).status.success());
    assert_eq!(std::fs::read_to_string(&rule).unwrap(), current);
    std::fs::write(&rule, format!("{current}\nmine\n")).unwrap();
    assert!(!run(cwd, &["memory", "setup", "cursor"]).status.success());
    // An unmarked onboarding section from before ADR 0078 is still found and migrated.
    let fence = "```";
    std::fs::write(
        cwd.join("CLAUDE.md"),
        format!("# Before\n## Project Expertise (Atlas)\nlegacy\n{fence}bash\nluuna-atlas validate && git add .luuna/atlas/ && git commit -m \"luuna-atlas: record learnings\"\n{fence}\n\n# After\n"),
    )
    .unwrap();
    let out = run(cwd, &["memory", "onboard"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let claude = std::fs::read_to_string(cwd.join("CLAUDE.md")).unwrap();
    assert!(
        !claude.contains("luuna-atlas validate") && claude.contains("# After"),
        "{claude}"
    );
    assert!(claude.contains("lu memory prime"), "{claude}");
    let toml = std::fs::read_to_string(cwd.join(".codex/config.toml")).unwrap();
    assert_eq!(toml.matches("[features]").count(), 1, "{toml}");
    assert_eq!(toml.matches("# luuna-atlas:start").count(), 1, "{toml}");
    assert!(toml.contains("command = \"lu memory prime\"") && !toml.contains("luuna-atlas prime"));
    assert!(toml.starts_with("[model]\nname = \"x\"\n"), "{toml}");
    let hook = std::fs::read_to_string(cwd.join(".git/hooks/pre-commit")).unwrap();
    assert!(hook.starts_with("#!/bin/sh\necho mine\n"), "{hook}");
    assert!(
        hook.contains("command -v lu ") && !hook.contains("luuna-atlas validate"),
        "{hook}"
    );
    assert_eq!(hook.matches("# luuna-atlas:start").count(), 1, "{hook}");
}

/// A shell redirection into the expertise store is refused even behind `lu memory` (ADR 0078).
#[test]
fn the_memory_hook_refuses_a_redirection_into_the_store() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let hook = |command: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_luuna-tui"))
            .args(["memory", "hook"])
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", dir.path().join("absent-home"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = serde_json::json!({"tool_name": "Bash", "tool_input": {"command": command}});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    };
    assert!(
        hook("lu memory query core --json > .luuna/atlas/expertise/core.jsonl")
            .contains("\"deny\"")
    );
    assert!(!hook("lu memory record core --type convention x").contains("\"deny\""));
}

fn piped(cwd: &std::path::Path, args: &[&str], input: &[u8]) -> std::process::Output {
    use std::io::Write;
    let mut child = Command::new(env!("CARGO_BIN_EXE_luuna-tui"))
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", cwd.join("absent-home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input).unwrap();
    drop(stdin);
    child.wait_with_output().unwrap()
}

#[cfg(unix)]
#[test]
fn verbs_that_never_read_stdin_finish_under_an_open_silent_pipe() {
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir().unwrap();
    let git = Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
        .stdin(Stdio::null())
        .status();
    assert!(git.is_ok_and(|s| s.success()));
    for group in ["memory", "tickets", "prompts"] {
        assert!(run(dir.path(), &[group, "init"]).status.success());
    }
    let cases: [(&[&str], bool); 6] = [
        (&["memory", "setup", "codex", "--check"], false),
        (&["memory", "status"], true),
        (
            &[
                "memory",
                "record",
                "cli",
                "--type",
                "convention",
                "--description",
                "Open pipe record",
                "--json",
            ],
            true,
        ),
        (&["memory", "compact", "--analyze"], false),
        (&["tickets", "ready"], true),
        (&["prompts", "query"], true),
    ];
    for (args, must_succeed) in cases {
        let out_path = dir.path().join("stdout.txt");
        let err_path = dir.path().join("stderr.txt");
        let mut child = Command::new(env!("CARGO_BIN_EXE_luuna-tui"))
            .args(args)
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", dir.path().join("absent-home"))
            .stdin(Stdio::piped())
            .stdout(std::fs::File::create(&out_path).unwrap())
            .stderr(std::fs::File::create(&err_path).unwrap())
            .spawn()
            .unwrap();
        // Held open and never written to: a caller whose stdin never closes.
        let held = child.stdin.take().unwrap();
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if start.elapsed() > Duration::from_secs(30) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("lu {args:?} waited on an open stdin pipe");
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        drop(held);
        if must_succeed {
            assert!(
                status.success(),
                "lu {args:?}: {}",
                std::fs::read_to_string(&err_path).unwrap_or_default()
            );
        }
    }
}

#[test]
fn the_tickets_guard_reads_the_hook_json_on_stdin() {
    let dir = tempfile::tempdir().unwrap();
    assert!(run(dir.path(), &["tickets", "init"]).status.success());
    let deny = piped(
        dir.path(),
        &["tickets", "guard"],
        br#"{"tool_name":"Write","tool_input":{"file_path":".luuna/missions/issues.jsonl"}}"#,
    );
    assert!(deny.status.success());
    assert!(String::from_utf8_lossy(&deny.stdout).contains("\"deny\""));
    let allow = piped(
        dir.path(),
        &["tickets", "guard"],
        br#"{"tool_name":"Read","tool_input":{"file_path":".luuna/missions/issues.jsonl"}}"#,
    );
    assert!(!String::from_utf8_lossy(&allow.stdout).contains("\"deny\""));
}

#[cfg(unix)]
#[test]
fn a_breakdown_plan_piped_on_stdin_reaches_missions() {
    let dir = tempfile::tempdir().unwrap();
    assert!(run(dir.path(), &["tickets", "init"]).status.success());
    let created = run(
        dir.path(),
        &[
            "tickets",
            "new-issue",
            "--title",
            "Parent",
            "--type",
            "feature",
            "--json",
        ],
    );
    assert!(created.status.success());
    let json: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let id = json["id"].as_str().unwrap().to_string();
    let plan = br#"{"template":"feature","sections":{"context":"A sufficiently long explanation of this work and its intended motivation.","approach":"Use native behavior","steps":[{"title":"A"},{"title":"B"}],"acceptance":["Done"]}}"#;
    let out = piped(
        dir.path(),
        &[
            "tickets",
            "breakdown",
            "submit",
            &id,
            "--plan",
            "-",
            "--json",
        ],
        plan,
    );
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["success"], true);
    assert_eq!(json["children"].as_array().unwrap().len(), 2);
}

#[cfg(unix)]
#[test]
fn a_piped_answer_confirms_delete_domain() {
    let dir = tempfile::tempdir().unwrap();
    assert!(run(dir.path(), &["memory", "init"]).status.success());
    assert!(run(dir.path(), &["memory", "add-domain", "example"])
        .status
        .success());
    let cancelled = run(dir.path(), &["memory", "delete-domain", "example"]);
    assert!(String::from_utf8_lossy(&cancelled.stdout).contains("Cancelled."));
    let config = dir.path().join(".luuna/atlas/config.yaml");
    assert!(std::fs::read_to_string(&config)
        .unwrap()
        .contains("example"));
    let out = piped(dir.path(), &["memory", "delete-domain", "example"], b"y\n");
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("Removed domain"));
    assert!(!std::fs::read_to_string(&config)
        .unwrap()
        .contains("example"));
}
