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
