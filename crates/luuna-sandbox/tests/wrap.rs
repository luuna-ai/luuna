//! ADR 0072: a wrapped agent command reaches its worktree and session folder
//! and nothing else of the host. Skipped where this host cannot sandbox (the
//! runtime then warns instead).
#![cfg(unix)]
use luuna_sandbox::{host_backend, launch, plan, Network};
use std::path::PathBuf;
use std::process::Command;

#[test]
fn a_wrapped_command_cannot_read_or_write_outside_its_grants() {
    if let Err(reason) = launch::probe(host_backend()) {
        eprintln!("skipped: {reason}");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let real = |p: PathBuf| std::fs::canonicalize(p).unwrap();
    let worktree = root.path().join("worktree");
    let session = root.path().join("session");
    let outside = root.path().join("outside");
    for dir in [&worktree, &session, &outside] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(outside.join("secret"), "top secret").unwrap();
    std::fs::write(outside.join("ca.pem"), "certificate\n").unwrap();
    let (worktree, session, outside) = (real(worktree), real(session), real(outside));
    let mut sandbox = plan(
        "p",
        &[
            ("worktree".into(), worktree.clone()),
            ("agent-session".into(), session.clone()),
        ],
        &session.join("sandbox"),
        Network::Open,
        host_backend(),
    );
    sandbox.workdir = worktree.to_string_lossy().into_owned();
    let script = format!(
        "cat {outside}/ca.pem; cat {secret} 2>/dev/null && echo LEAKED; touch {outside}/planted 2>/dev/null; echo inside > {worktree}/made; echo session > {session}/made; pwd",
        secret = outside.join("secret").display(),
        outside = outside.display(),
        worktree = worktree.display(),
        session = session.display(),
    );
    // A single granted file (a CA bundle) is readable; its folder is not.
    let wrapped = launch::wrap(
        &sandbox,
        &["/bin/sh".into(), "-c".into(), script],
        &[outside.join("ca.pem")],
        &session,
    )
    .unwrap();
    // The engine starts agents in the worktree; bwrap also changes into the
    // plan's working folder, `sandbox-exec` keeps the caller's.
    let output = Command::new(&wrapped.program)
        .args(&wrapped.args)
        .current_dir(&worktree)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .envs(wrapped.environment.iter().cloned())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(!stdout.contains("LEAKED"), "{stdout}");
    assert!(!outside.join("planted").exists());
    assert_eq!(
        std::fs::read_to_string(worktree.join("made")).unwrap(),
        "inside\n"
    );
    assert_eq!(
        std::fs::read_to_string(session.join("made")).unwrap(),
        "session\n"
    );
    assert!(stdout.starts_with("certificate"), "{stdout}");
    assert_eq!(
        std::fs::canonicalize(stdout.lines().last().unwrap()).unwrap(),
        std::fs::canonicalize(&worktree).unwrap()
    );
}

#[test]
fn an_empty_command_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(root.path()).unwrap();
    let sandbox = plan(
        "p",
        &[("worktree".into(), dir.join("w"))],
        &dir.join("s"),
        Network::Open,
        host_backend(),
    );
    assert!(launch::wrap(&sandbox, &[], &[], &dir).is_err());
}

/// A `PATH` entry that is the home, or contains it, is never a toolchain
/// grant; a tool folder inside the home still is.
#[test]
fn a_path_entry_as_broad_as_the_home_is_never_granted() {
    let root = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(root.path()).unwrap();
    let home = root.join("home/dev");
    let tools = home.join(".cargo/bin");
    let worktree = root.join("worktree");
    for dir in [&tools, &worktree] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let sandbox = plan(
        "p",
        &[("worktree".into(), worktree)],
        &root.join("sandbox"),
        Network::Open,
        host_backend(),
    );
    let path = std::env::join_paths([&home, &root.join("home"), &tools]).unwrap();
    let grants =
        luuna_sandbox::path_toolchains(&path, &sandbox, &[], &[], std::slice::from_ref(&home));
    assert_eq!(grants, vec![tools]);
}
