//! `lu intent` runs Intent inside the lu process (ADR 0080), and that process
//! may hold an exported Luuna credential. No process Intent starts (git, the
//! editor, stty) may see one. Fake git, stty and editor programs on PATH
//! record their arguments and environment; HOME, the config folder and the
//! project are private temporary folders, and every credential is synthetic.
#![cfg(unix)]

use serde_json::Value;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output, Stdio},
};

const SECRET: &str = "test-secret-intent-env-scrub";

/// A fake program that appends its arguments and environment to
/// `<name>.env` beside itself, then runs `body`.
fn fake(dir: &Path, name: &str, body: &str) {
    let program = dir.join(name);
    let script = format!(
        "#!/bin/sh\n{{ printf '%s\\n' \"--- $*\"; /usr/bin/env; }} >> \"${{0%/*}}/{name}.env\"\n{body}\n"
    );
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
}

/// The fake git, stty and editor every test puts on PATH.
fn write_fakes(dir: &Path) {
    fake(
        dir,
        "git",
        "case \"$1\" in\n\
         config) printf '%s\\n' 'Env Tester' ;;\n\
         rev-parse) printf '%s\\n' true ;;\n\
         symbolic-ref) printf '%s\\n' main ;;\n\
         log) printf '%s\\n' 'abc1234 first commit' ;;\n\
         esac",
    );
    fake(
        dir,
        "stty",
        "case \"$1\" in size) printf '%s\\n' '24 80' ;; esac",
    );
    fake(
        dir,
        "editor",
        "printf '%s\\n' 'Intent children never see a Luuna credential.' > \"$1\"",
    );
}

/// One entry per start of the fake `name`: its arguments joined by spaces and
/// the `NAME=value` lines of its environment.
fn records(dir: &Path, name: &str) -> Vec<(String, Vec<String>)> {
    let text = fs::read_to_string(dir.join(format!("{name}.env"))).unwrap_or_default();
    let mut records: Vec<(String, Vec<String>)> = Vec::new();
    for line in text.lines() {
        if let Some(arguments) = line.strip_prefix("--- ") {
            records.push((arguments.to_owned(), Vec::new()));
        } else if let Some((_, lines)) = records.last_mut() {
            lines.push(line.to_owned());
        }
    }
    records
}

/// The variable name of a recorded line, so a failure never prints a value.
fn variable(line: &str) -> &str {
    line.split_once('=').map_or(line, |(name, _)| name)
}

fn lu(project: &Path, home: &Path, fakes: &Path, args: &[&str]) -> Output {
    lu_with(project, home, fakes, args, &[])
}

/// `lu` with `extra` variables set after the fixed ones.
fn lu_with(
    project: &Path,
    home: &Path,
    fakes: &Path,
    args: &[&str],
    extra: &[(&str, &str)],
) -> Output {
    let mut search = vec![fakes.to_path_buf()];
    if let Some(path) = std::env::var_os("PATH") {
        search.extend(std::env::split_paths(&path));
    }
    Command::new(env!("CARGO_BIN_EXE_luuna-tui"))
        .env_clear()
        .current_dir(project)
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("NO_COLOR", "1")
        .env("PATH", std::env::join_paths(search).unwrap())
        .env("EDITOR", fakes.join("editor"))
        .env("ROOTS_FORCE_TTY", "1")
        .env("NODE_ENV", "test")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
        .env("LUUNA_URL", "http://127.0.0.1:9")
        .env("LUUNA_API_TOKEN", format!("{SECRET}-api-token"))
        .env("LUUNA_GITHUB_TOKEN", format!("{SECRET}-github-token"))
        .env("LUUNA_PI_ANTHROPIC_API_KEY", format!("{SECRET}-anthropic"))
        .envs(extra.iter().copied())
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn succeeded(output: &Output, what: &str) {
    assert!(
        output.status.success(),
        "{what}: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn lu_intent_children_never_see_an_exported_luuna_credential() {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let fakes = tempfile::tempdir().unwrap();
    write_fakes(fakes.path());
    let (project, home, dir) = (project.path(), home.path(), fakes.path());

    succeeded(
        &lu(project, home, dir, &["intent", "init", "--json"]),
        "init",
    );
    let plant = lu(project, home, dir, &["intent", "plant", "--json"]);
    succeeded(&plant, "plant");
    let planted: Value = serde_json::from_slice(&plant.stdout).unwrap();
    let id = planted["id"].as_str().expect("the planted idea's id");
    let context = lu(project, home, dir, &["intent", "context", id, "--json"]);
    succeeded(&context, "context");
    let context: Value = serde_json::from_slice(&context.stdout).unwrap();
    assert_eq!(context["repo"]["branch"], "main");

    let git = records(dir, "git");
    let editor = records(dir, "editor");
    let stty = records(dir, "stty");
    assert!(git
        .iter()
        .any(|(arguments, _)| arguments == "config user.name"));
    assert!(git
        .iter()
        .any(|(arguments, _)| arguments == "rev-parse --is-inside-work-tree"));
    assert!(!editor.is_empty(), "the editor never ran");
    assert!(stty.iter().any(|(arguments, _)| arguments == "size"));

    for (program, list) in [("git", &git), ("editor", &editor), ("stty", &stty)] {
        for (arguments, lines) in list {
            for line in lines {
                assert!(
                    !line.contains(SECRET),
                    "{program} {arguments}: {} carries a Luuna credential",
                    variable(line)
                );
                assert!(
                    ![
                        "LUUNA_URL=",
                        "LUUNA_API_TOKEN=",
                        "LUUNA_GITHUB_TOKEN=",
                        "LUUNA_PI_"
                    ]
                    .iter()
                    .any(|prefix| line.starts_with(prefix)),
                    "{program} {arguments} saw {}",
                    variable(line)
                );
            }
        }
    }
    let has = |lines: &[String], prefix: &str| lines.iter().any(|line| line.starts_with(prefix));
    for (arguments, lines) in &git {
        for prefix in ["PATH=", "HOME=", "GIT_CONFIG_GLOBAL="] {
            assert!(has(lines, prefix), "git {arguments} lacks {prefix}");
        }
    }
    for (arguments, lines) in &editor {
        assert!(has(lines, "EDITOR="), "editor {arguments} lacks EDITOR");
    }
    for (arguments, lines) in &stty {
        assert!(has(lines, "PATH="), "stty {arguments} lacks PATH");
        for prefix in ["XDG_CONFIG_HOME=", "EDITOR="] {
            assert!(!has(lines, prefix), "stty {arguments} saw {prefix}");
        }
    }
}

/// A `lu intent` started under a `lu` that relaunched with its private
/// settings (from a shell or an agent the workbench opened) inherits the
/// settings marker, the names list and the keys the relaunch set from the
/// settings. Intent's children keep the provider key the user's own shell
/// exported and lose the one `lu` loaded, every `LUUNA_PI_*` variable, the
/// marker and the list.
///
/// No real agent run is needed: think and flow hand their agent command
/// `agent_environment(&deps.environment, ..)` (`think_session.rs`) or
/// `agent_environment(&input.environment, ..)` (`heading_run.rs`), built from
/// `context.io.environment()` (`commands_think.rs`, `commands_flow.rs`), the
/// same map the git and editor children get.
#[test]
fn lu_intent_keeps_shell_provider_keys_and_drops_the_ones_lu_loaded() {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let fakes = tempfile::tempdir().unwrap();
    write_fakes(fakes.path());
    let (project, home, dir) = (project.path(), home.path(), fakes.path());
    let shell_key = "ANTHROPIC_API_KEY=user-shell-key-intent-env-scrub";
    let extra = [
        ("LUUNA_PRIVATE_SETTINGS_LOADED", "1"),
        ("LUUNA_PRIVATE_SETTINGS_NAMES", "OPENROUTER_API_KEY"),
        (
            "OPENROUTER_API_KEY",
            "test-secret-intent-env-scrub-settings-openrouter",
        ),
        (
            "LUUNA_PI_COMMAND",
            "test-secret-intent-env-scrub-pi-command",
        ),
        ("ANTHROPIC_API_KEY", "user-shell-key-intent-env-scrub"),
    ];
    let lu = |args: &[&str]| lu_with(project, home, dir, args, &extra);

    succeeded(&lu(&["intent", "init", "--json"]), "init");
    let plant = lu(&["intent", "plant", "--json"]);
    succeeded(&plant, "plant");
    let planted: Value = serde_json::from_slice(&plant.stdout).unwrap();
    let id = planted["id"].as_str().expect("the planted idea's id");
    succeeded(&lu(&["intent", "context", id, "--json"]), "context");

    let git = records(dir, "git");
    let editor = records(dir, "editor");
    let stty = records(dir, "stty");
    assert!(git
        .iter()
        .any(|(arguments, _)| arguments == "config user.name"));
    assert!(!editor.is_empty(), "the editor never ran");
    assert!(stty.iter().any(|(arguments, _)| arguments == "size"));

    for (program, list) in [("git", &git), ("editor", &editor)] {
        for (arguments, lines) in list {
            assert!(
                lines.iter().any(|line| line == shell_key),
                "{program} {arguments} lacks the shell's ANTHROPIC_API_KEY"
            );
        }
    }
    for (program, list) in [("git", &git), ("editor", &editor), ("stty", &stty)] {
        for (arguments, lines) in list {
            for line in lines {
                assert!(
                    !line.contains(SECRET),
                    "{program} {arguments}: {} carries a Luuna credential",
                    variable(line)
                );
                assert!(
                    ![
                        "OPENROUTER_API_KEY=",
                        "LUUNA_PRIVATE_SETTINGS_LOADED=",
                        "LUUNA_PRIVATE_SETTINGS_NAMES=",
                        "LUUNA_PI_",
                        "LUUNA_API_TOKEN=",
                        "LUUNA_URL=",
                        "LUUNA_GITHUB_TOKEN="
                    ]
                    .iter()
                    .any(|prefix| line.starts_with(prefix)),
                    "{program} {arguments} saw {}",
                    variable(line)
                );
            }
        }
    }
    for (arguments, lines) in &stty {
        assert!(
            !lines
                .iter()
                .any(|line| line.starts_with("ANTHROPIC_API_KEY=")),
            "stty {arguments} saw ANTHROPIC_API_KEY"
        );
    }
}
