//! Native reader and writer for `.luuna/missions/`, ported from the Go
//! `lu tickets` tool at commit 2fbbf8e5b6a238ea47543e1dad112fe1716faec4.
//!
//! The crate copies the Go tool exactly: the stored records, the lock files
//! and the output of every command it ports are byte for byte what Go
//! produces. Behaviour that is not ported yet returns
//! [`Error::Unsupported`] naming the plan that ports it; it never silently
//! differs from Go.
//!
//! Records are called tickets in this API ([`Ticket`]); on disk they keep
//! their Go names (`issues.jsonl`, the JSON key `issue`).
//!
//! There is no binary. Commands run as library calls through
//! [`command::run`], which takes an [`command::Invocation`] (arguments,
//! working directory, stdin, environment and an optional explicit store
//! directory) and returns an [`command::Outcome`] (stdout, stderr and exit
//! code). See `README.md` and `UPSTREAM.md` in the crate.

#[allow(
    dead_code,
    reason = "the file is shared with Atlas, Beacon and the terminal client (ADR 0086); Missions uses part of it"
)]
mod agent_onboarding;
pub mod command;
mod config;
mod config_tree;
mod error;
mod gopath;
mod json;
mod json_error;
pub mod model;
pub mod store;

pub use error::{Error, Result};
pub use model::Ticket;
pub use store::{DataFile, Store, StoreLock};

/// The `.luuna/missions` store that Missions commands run from `start` use: the nearest one
/// found walking up, or the main checkout's when `start` is in a linked git worktree. `git`
/// is looked up on `env`'s `PATH`.
pub fn store_dir(
    start: &std::path::Path,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<std::path::PathBuf> {
    config::find_dir(start, config::ProcessEnv::Exactly(env))
}
