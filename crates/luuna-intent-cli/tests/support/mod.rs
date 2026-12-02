//! Runs `lu intent` commands in process, the way `lu` calls them (ADR 0080).
//!
//! There is no separate Intent executable any more. Each call gets its own
//! working directory, a copy of this process's environment with the test's
//! overrides applied, and piped (non-terminal) streams, as a spawned process
//! with captured output had.

#![allow(dead_code)]

use luuna_intent_cli::io::{Io, MemoryIo};
use std::path::{Path, PathBuf};

/// The compat fixtures beside this crate's tests.
pub fn compat_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("compat")
}

/// Exit status, stdout and stderr of one command.
pub fn run_in(
    cwd: &Path,
    args: &[&str],
    environment: &[(&str, Option<&str>)],
    stdin: Option<&str>,
) -> (i32, String, String) {
    let mut io = MemoryIo::new(cwd);
    io.env = std::env::vars().collect();
    for (key, value) in environment {
        match value {
            Some(value) => {
                io.env.insert((*key).to_owned(), (*value).to_owned());
            }
            None => {
                io.env.remove(*key);
            }
        }
    }
    io.stdout_is_tty = false;
    io.stdin_is_tty = false;
    io.stdin = stdin.unwrap_or_default().to_owned();
    let argv: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let exit = luuna_intent_cli::run_cli(&argv, &mut io);
    io.flush_agent_status();
    (exit, io.stdout, io.stderr)
}
