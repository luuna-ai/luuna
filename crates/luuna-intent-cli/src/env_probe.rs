//! Environment probes for the processes Intent starts.
//!
//! A probe test runs twice. The first run re-runs the same test in a child
//! process whose environment holds a synthetic Luuna credential and whose
//! `PATH` starts with fake programs. In that child (`Probe::Inner`) the test
//! exercises the code under test, and each fake program appends its
//! arguments and complete environment to a record file. Back in the first run
//! (`Probe::Outer`) the test reads those records and checks what every child
//! process was given.

use luuna_intent::ids::random_hex;
use std::fs;
use std::ops::Deref;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// The synthetic credential the re-run test process holds.
pub(crate) const SECRET: &str = "test-secret-intent-env-scrub";

/// Set only in the re-run: the directory that holds the fake programs.
const INNER: &str = "LUUNA_INTENT_ENV_PROBE";

/// Which side of the probe this run is.
pub(crate) enum Probe {
    /// The re-run, holding the credential: exercise the code under test.
    Inner(PathBuf),
    /// The re-run passed: inspect what the fake programs recorded.
    Outer(ProbeDir),
}

/// The probe folder of the first run, removed when it is dropped: at the end
/// of the test, or while a failing test unwinds. The re-run never owns it.
pub(crate) struct ProbeDir(PathBuf);

impl Drop for ProbeDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Deref for ProbeDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

/// Re-run `test` (its full path, for `--exact`) with fake programs on `PATH`,
/// each given as `(name, shell body)`, and a synthetic `LUUNA_API_TOKEN` and
/// `LUUNA_GITHUB_TOKEN` in its environment.
///
/// The re-run gets only the variables listed here, so it holds no credential
/// or setting of the shell that runs the tests.
///
/// The probe folder is always removed, whether the test passes or fails; when
/// the re-run fails, the failure message carries its stdout and stderr.
pub(crate) fn probe(test: &str, fakes: &[(&str, &str)]) -> Probe {
    if let Some(dir) = std::env::var_os(INNER) {
        return Probe::Inner(PathBuf::from(dir));
    }
    let dir =
        ProbeDir(std::env::temp_dir().join(format!("luuna-intent-env-probe-{}", random_hex(12))));
    fs::create_dir_all(dir.join("home")).expect("create the probe directory");
    for (name, body) in fakes {
        let program = dir.join(name);
        let script = format!(
            "#!/bin/sh\n{{ printf '%s\\n' \"--- $*\"; /usr/bin/env; }} >> \"${{0%/*}}/{name}.env\"\n{body}\n"
        );
        fs::write(&program, script).expect("write a fake program");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755))
            .expect("make a fake program executable");
    }
    let mut search = vec![dir.to_path_buf()];
    if let Some(path) = std::env::var_os("PATH") {
        search.extend(std::env::split_paths(&path));
    }
    let path = std::env::join_paths(search).expect("join PATH");
    let stdout = fs::File::create(dir.join("probe.stdout")).expect("probe stdout");
    let stderr = fs::File::create(dir.join("probe.stderr")).expect("probe stderr");
    let mut child = Command::new(std::env::current_exe().expect("the test binary"))
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env_clear()
        .env(INNER, &*dir)
        .env("PATH", path)
        .env("HOME", dir.join("home"))
        .env("LUUNA_API_TOKEN", SECRET)
        .env("LUUNA_GITHUB_TOKEN", SECRET)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .spawn()
        .expect("re-run the test");
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for the re-run") {
            break status;
        }
        if started.elapsed() >= Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the re-run of {test} did not finish within 60 s");
        }
        thread::sleep(Duration::from_millis(20));
    };
    let out = fs::read_to_string(dir.join("probe.stdout")).unwrap_or_default();
    let err = fs::read_to_string(dir.join("probe.stderr")).unwrap_or_default();
    assert!(
        status.success() && out.contains("1 passed"),
        "the re-run of {test} failed ({status}):\n{out}\n{err}"
    );
    Probe::Outer(dir)
}

/// What the fake program `name` recorded, one entry per start: its arguments
/// joined by spaces, and the `NAME=value` lines of its environment.
pub(crate) fn records(dir: &Path, name: &str) -> Vec<(String, Vec<String>)> {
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

/// The variable name of one recorded `NAME=value` line, so a failure message
/// names the variable without printing its value.
pub(crate) fn variable(line: &str) -> &str {
    line.split_once('=').map_or(line, |(name, _)| name)
}
