//! `lu agent` (ADR 0102) as a process: it works on the runtime data folder's agent/ files with no
//! runtime, and its help never loads or mints settings.
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn run(cwd: &Path, data: Option<&Path>, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_luuna-tui"));
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", cwd.join("absent-home"))
        .env("USERPROFILE", cwd.join("absent-home"))
        .env("NO_COLOR", "1")
        .stdin(Stdio::null());
    if let Some(data) = data {
        // As after the relaunch that loaded saved settings.
        command
            .env("LUUNA_PRIVATE_SETTINGS_LOADED", "1")
            .env("LUUNA_DATA_DIR", data);
    }
    command.output().unwrap()
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!(
            "not JSON: {} / {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

#[test]
fn agent_commands_use_the_data_folder() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let out = run(dir.path(), Some(&data), &["agent", "socket", "--json"]);
    assert!(out.status.success());
    assert_eq!(
        json(&out)["socket"],
        data.join("agent").join("agent.sock").to_str().unwrap()
    );
    let out = run(
        dir.path(),
        Some(&data),
        &["agent", "token", "daily-workspace", "--json"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let minted = json(&out);
    assert_eq!(minted["profile"], "daily-workspace");
    let token = minted["token"].as_str().unwrap();
    assert_eq!(token.len(), 64);
    let stored = std::fs::read_to_string(data.join("agent/tokens.json")).unwrap();
    assert!(!stored.contains(token));
    assert_eq!(
        luuna_agent::tokens::verify(&data.join("agent/tokens.json"), token)
            .unwrap()
            .as_deref(),
        Some("daily-workspace")
    );
    let out = run(dir.path(), Some(&data), &["agent", "profiles", "--json"]);
    assert!(out.status.success());
    assert_eq!(json(&out)["profiles"][0]["profile"], "daily-workspace");
    let out = run(
        dir.path(),
        Some(&data),
        &["agent", "token", "unknown-app", "--json"],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(json(&out)["error"]
        .as_str()
        .unwrap()
        .contains("does not exist"));
    assert!(!dir.path().join("absent-home").exists());
}

#[test]
fn agent_help_is_offline() {
    let dir = tempfile::tempdir().unwrap();
    for args in [&["agent"][..], &["agent", "--help"], &["help", "agent"]] {
        let out = run(dir.path(), None, args);
        assert!(out.status.success(), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("agent token <profile>"));
    }
    let out = run(dir.path(), None, &["--help"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("APP AGENTS"));
    assert!(
        !dir.path().join("absent-home").exists(),
        "help loaded or minted settings"
    );
}

/// Every `lu agent` command is local administration: without saved settings loaded it still
/// never mints a service token or starts the runtime (ADR 0069, ADR 0102).
#[test]
fn agent_commands_never_mint_a_token_or_start_the_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let data = dir.path().join("data");
    for args in [
        &["agent", "socket", "--json"][..],
        &["agent", "profiles", "--json"][..],
        &["agent", "token", "daily-workspace", "--json"][..],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_luuna-tui"))
            .args(args)
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("LUUNA_DATA_DIR", &data)
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let saved = home
            .join(".config")
            .join("luuna")
            .join("private")
            .join("environment.json");
        assert!(!saved.exists(), "{args:?} saved settings (minted a token)");
    }
}
