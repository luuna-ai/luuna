//! One agent context (ADR 0086): `lu prime`, the one session-start hook both `setup claude`
//! commands install, and the one Luuna section the three `onboard` verbs write. Every command
//! runs the built client on a disposable folder with no runtime and no private settings.
use serde_json::Value;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

/// A command at the default runtime address with no token and a HOME that must never be
/// created: any path that loads or mints private settings (or starts a runtime) would create it.
fn command(cwd: &Path, args: &[&str]) -> Command {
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
        .env("USER", "tester");
    command
}

fn run(cwd: &Path, args: &[&str]) -> Output {
    command(cwd, args).stdin(Stdio::null()).output().unwrap()
}

/// A run that must succeed; its stdout.
fn ok(cwd: &Path, args: &[&str]) -> String {
    let out = run(cwd, args);
    assert!(
        out.status.success(),
        "{args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn git_init(cwd: &Path) {
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(cwd)
        .status()
        .unwrap()
        .success());
}

/// A git folder with the stores named (`tickets`, `memory`, `prompts`).
fn project(groups: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git_init(dir.path());
    for group in groups {
        ok(dir.path(), &[group, "init"]);
    }
    dir
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// `text` holds every needle, in this order.
fn in_order(text: &str, needles: &[&str]) {
    let mut from = 0;
    for needle in needles {
        let at = text[from..]
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} missing or out of order in:\n{text}"));
        from += at + needle.len();
    }
}

const CUSTOM_CLOSE: &str = "prime:\n  session_close:\n    custom: Close with the custom ritual.\n";

#[test]
fn lu_prime_prints_every_store_without_the_runtime() {
    let dir = project(&["tickets", "memory", "prompts"]);
    let cwd = dir.path();
    let config = cwd.join(".luuna/atlas/config.yaml");
    std::fs::write(&config, format!("{}{CUSTOM_CLOSE}", read(&config))).unwrap();
    ok(cwd, &["tickets", "new-issue", "--title", "First"]);
    ok(cwd, &["memory", "add-domain", "cli"]);
    ok(
        cwd,
        &[
            "memory",
            "record",
            "cli",
            "--type",
            "convention",
            "--description",
            "Use one lu",
        ],
    );
    // As a hook runs it: the event arrives on stdin, which `lu prime` never needs.
    let mut child = command(cwd, &["prime"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"hook_event_name":"SessionStart"}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    in_order(
        &stdout,
        &[
            "# Missions Quick Reference",
            "First",
            "# Project Expertise (via Atlas)",
            "Use one lu",
            "Close with the custom ritual.",
            "# Luuna Beacon Quick Reference",
        ],
    );
    assert!(!stdout.contains("# SESSION CLOSE"), "{stdout}");
    assert!(stdout.ends_with('\n') && !stdout.ends_with("\n\n"));
    assert!(!cwd.join("absent-home").exists());
}

#[test]
fn lu_prime_skips_absent_stores() {
    let dir = project(&["memory"]);
    let stdout = ok(dir.path(), &["prime"]);
    assert!(
        stdout.starts_with("# Project Expertise (via Atlas)"),
        "{stdout}"
    );
    assert!(stdout.contains("# SESSION CLOSE"), "{stdout}");
    assert!(!stdout.contains("# Missions Quick Reference"));
    assert!(!stdout.contains("# Luuna Beacon Quick Reference"));
    let empty = tempfile::tempdir().unwrap();
    let out = run(empty.path(), &["prime"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("lu tickets init"));
    assert!(!empty.path().join("absent-home").exists());
}

#[test]
fn lu_prime_help_budget_and_component_verb() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let page = ok(cwd, &["prime", "--help"]);
    assert!(
        page.starts_with("luuna-tui prime [--budget <tokens>]\n"),
        "{page}"
    );
    assert_eq!(ok(cwd, &["help", "prime"]), page);
    assert_eq!(ok(cwd, &["prime", "-h"]), page);
    assert_eq!(run(cwd, &["prime", "--budget", "0"]).status.code(), Some(2));
    assert_eq!(run(cwd, &["prime", "extra"]).status.code(), Some(2));
    assert_eq!(
        run(cwd, &["--component-verb", "prime"]).status.code(),
        Some(0)
    );
    assert_eq!(
        run(cwd, &["--component-verb", "tickets", "list"])
            .status
            .code(),
        Some(1)
    );
    assert!(!cwd.join("absent-home").exists());
}

/// An old hook calling `luuna-atlas prime` through a link an earlier install left still only
/// learns what replaced the name (ADR 0078), with the non-blocking status 1.
#[cfg(unix)]
#[test]
fn an_old_link_running_prime_says_what_replaced_it() {
    let dir = project(&["memory"]);
    let link = dir.path().join("luuna-atlas");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_luuna-tui"), &link).unwrap();
    let out = Command::new(link)
        .args(["prime"])
        .current_dir(dir.path())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("`luuna-atlas` was removed"), "{err}");
}

fn old(name: &str, body: &str) -> String {
    format!("<!-- {name}:start -->\n{body}\n<!-- {name}:end -->")
}

#[test]
fn three_onboard_verbs_write_one_section() {
    let dir = project(&["tickets", "memory", "prompts"]);
    let cwd = dir.path();
    let agents = cwd.join("AGENTS.md");
    std::fs::write(
        &agents,
        format!(
            "# Agents\n\n{}\n\n{}\n\n{}\n",
            old("missions", "## Issue Tracking (Missions)"),
            old("luuna-atlas", "## Project Expertise (Atlas)"),
            old("luuna-beacon", "## Prompt Management (Luuna Beacon)")
        ),
    )
    .unwrap();
    let section = ok(cwd, &["tickets", "onboard", "--stdout"]);
    assert_eq!(ok(cwd, &["memory", "onboard", "--stdout"]), section);
    assert_eq!(ok(cwd, &["prompts", "onboard", "--stdout"]), section);
    ok(cwd, &["tickets", "onboard"]);
    let once = read(&agents);
    assert_eq!(once, format!("# Agents\n\n{section}"));
    assert_eq!(once.matches("<!-- luuna:start -->").count(), 1);
    for marker in ["missions", "seeds", "luuna-atlas", "mulch", "luuna-beacon"] {
        assert!(
            !once.contains(&format!("<!-- {marker}:start -->")),
            "{marker}"
        );
    }
    ok(cwd, &["memory", "onboard"]);
    ok(cwd, &["prompts", "onboard"]);
    assert_eq!(read(&agents), once);
    assert!(!cwd.join("CLAUDE.md").exists());
    for (group, key, word) in [
        ("tickets", "status", "current"),
        ("memory", "action", "up_to_date"),
        ("prompts", "status", "current"),
    ] {
        let out = ok(cwd, &[group, "onboard", "--check", "--json"]);
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v[key], word, "{group}: {out}");
    }
}

#[test]
fn pointer_claude_md_keeps_pointing() {
    let dir = project(&["tickets"]);
    let cwd = dir.path();
    std::fs::write(
        cwd.join("CLAUDE.md"),
        format!("@AGENTS.md\n\n{}\n", old("missions", "old")),
    )
    .unwrap();
    std::fs::write(cwd.join("AGENTS.md"), "# Agents\n").unwrap();
    ok(cwd, &["tickets", "onboard"]);
    let section = ok(cwd, &["tickets", "onboard", "--stdout"]);
    assert_eq!(read(&cwd.join("CLAUDE.md")), "@AGENTS.md\n");
    assert_eq!(
        read(&cwd.join("AGENTS.md")),
        format!("# Agents\n\n{section}")
    );
}

fn settings(cwd: &Path) -> Value {
    serde_json::from_str(&read(&cwd.join(".claude/settings.json"))).unwrap()
}

/// The settings with each event's groups in a fixed order: the two setups append their own
/// PreToolUse group, so the order of those depends on which ran first. The order is by the
/// group's commands, which (unlike its serialised text) does not depend on its key order.
fn sorted(mut v: Value) -> Value {
    if let Some(hooks) = v.get_mut("hooks").and_then(Value::as_object_mut) {
        for groups in hooks.values_mut() {
            if let Some(groups) = groups.as_array_mut() {
                groups.sort_by_key(|g| {
                    g["hooks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|h| h["command"].as_str().unwrap_or_default().to_string())
                        .collect::<Vec<_>>()
                });
            }
        }
    }
    v
}

fn commands(v: &Value, event: &str) -> Vec<String> {
    v["hooks"][event]
        .as_array()
        .map(|groups| {
            groups
                .iter()
                .flat_map(|g| g["hooks"].as_array().cloned().unwrap_or_default())
                .map(|h| h["command"].as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn both_setups_install_one_lu_prime_hook() {
    let dir = project(&["tickets", "memory"]);
    let cwd = dir.path();
    std::fs::create_dir(cwd.join(".claude")).unwrap();
    std::fs::write(
        cwd.join(".claude/settings.json"),
        r#"{"hooks":{"SessionStart":[{"matcher":"","hooks":[{"type":"command","command":"lu tickets prime --compact"}]},{"matcher":"","hooks":[{"type":"command","command":"lu memory prime"}]}]}}"#,
    )
    .unwrap();
    ok(cwd, &["tickets", "setup", "claude"]);
    ok(cwd, &["memory", "setup", "claude"]);
    let both = settings(cwd);
    assert_eq!(
        both["hooks"]["SessionStart"],
        serde_json::json!([{"matcher": "", "hooks": [{"type": "command", "command": "lu prime"}]}])
    );
    assert_eq!(
        commands(&both, "PreToolUse"),
        ["lu tickets guard", "lu memory hook"]
    );
    let bytes = read(&cwd.join(".claude/settings.json"));
    ok(cwd, &["tickets", "setup", "claude"]);
    ok(cwd, &["memory", "setup", "claude"]);
    assert_eq!(read(&cwd.join(".claude/settings.json")), bytes);
    assert!(ok(cwd, &["memory", "setup", "claude", "--check"]).contains("installed and correct"));
    // The other order on a fresh folder installs the same hooks.
    let fresh = project(&["tickets", "memory"]);
    ok(fresh.path(), &["memory", "setup", "claude"]);
    ok(fresh.path(), &["tickets", "setup", "claude"]);
    assert_eq!(sorted(settings(fresh.path())), sorted(both));
    // Each --remove takes its own hooks; `lu prime` goes with the last of them.
    ok(cwd, &["tickets", "setup", "claude", "--remove"]);
    let after = settings(cwd);
    assert_eq!(commands(&after, "SessionStart"), ["lu prime"]);
    assert_eq!(commands(&after, "PreToolUse"), ["lu memory hook"]);
    ok(cwd, &["memory", "setup", "claude", "--remove"]);
    assert_eq!(settings(cwd), serde_json::json!({}));
}

#[test]
fn codex_setup_runs_lu_prime() {
    let dir = project(&["memory"]);
    let cwd = dir.path();
    ok(cwd, &["memory", "setup", "codex"]);
    let toml = read(&cwd.join(".codex/config.toml"));
    assert!(toml.contains("command = \"lu prime\""), "{toml}");
    assert!(
        toml.contains("statusMessage = \"Loading Luuna context\""),
        "{toml}"
    );
    let agents = read(&cwd.join("AGENTS.md"));
    assert_eq!(
        agents.matches("<!-- luuna:start -->").count(),
        1,
        "{agents}"
    );
    assert_eq!(agents, ok(cwd, &["memory", "onboard", "--stdout"]));
    ok(cwd, &["memory", "setup", "codex"]);
    assert_eq!(read(&cwd.join(".codex/config.toml")), toml);
    assert_eq!(read(&cwd.join("AGENTS.md")), agents);
    ok(cwd, &["memory", "setup", "codex", "--check"]);
    // --remove takes the Codex block and leaves the section, which belongs to onboarding.
    let removed = ok(cwd, &["memory", "setup", "codex", "--remove"]);
    assert!(
        removed.contains("Luuna section in AGENTS.md stays"),
        "{removed}"
    );
    assert_eq!(read(&cwd.join("AGENTS.md")), agents);
}
