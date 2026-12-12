//! luuna-0c7f: the `gh` that prime spawns must not write telemetry or update state under HOME.
#![cfg(unix)]
use luuna_atlas::{
    options::{Context, Env, GlobalOptions},
    prime::active::resolve_active_work,
};
use std::{collections::BTreeMap, ffi::OsString, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn prime_runs_gh_with_telemetry_and_update_notifier_off() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    let bin = tmp.path().join("bin");
    let seen = tmp.path().join("gh-env");
    for dir in [&repo, &home, &bin] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(&repo)
            .env("HOME", &home)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "init"]);
    let gh = bin.join("gh");
    std::fs::write(
        &gh,
        format!("#!/bin/sh\nenv > '{}'\nexit 1\n", seen.display()),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    // The caller asked for telemetry; lu still turns it off for the gh it spawns.
    let vars: Vec<(OsString, OsString)> = vec![
        ("PATH".into(), path.into()),
        ("HOME".into(), home.clone().into()),
        ("GH_TELEMETRY".into(), "true".into()),
    ];
    let env = Env::fixed(vars, vec!["prime".into()], false);
    let ctx = Context {
        root: repo.clone(),
        cwd: repo.clone(),
        env,
        globals: GlobalOptions::default(),
    };
    resolve_active_work(&ctx, &BTreeMap::new());
    let seen = std::fs::read_to_string(&seen).expect("prime should have run gh");
    let lines: Vec<&str> = seen.lines().collect();
    assert!(lines.contains(&"GH_TELEMETRY=false"), "{seen}");
    assert!(lines.contains(&"GH_NO_UPDATE_NOTIFIER=1"), "{seen}");
    assert!(!lines.contains(&"GH_TELEMETRY=true"), "{seen}");
}
