//! The app agent host (ADR 0102, `docs/APP-AGENT-PROTOCOL.md`).
//!
//! One durable conversational agent layer that several local apps use, each through its own
//! **profile**. The profile is chosen by the app token the caller presents on the Unix socket,
//! never by a request field. Every tool in Phase 1 is client-executed: a run parks, the app runs
//! the tool with its own adapters and approval rules, and returns the result.
//!
//! - [`profile`]: deny-by-default TOML profiles, the lethal-trifecta guard and clamping.
//! - [`tokens`]: per-app tokens, stored only as SHA-256 hashes.
//! - [`seal`]: AES-256-GCM sealing of every content row under a key only the app holds.
//! - [`journal`]: the separate crash-safe SQLite journal (WAL, `synchronous=FULL`).
//! - [`engine`]: the [`engine::AgentEngine`] trait and the Anthropic Messages engine.
//! - [`host`]: the durable turn state machine (claimed/done/parked/unknown steps).
//! - [`server`]: the newline-delimited JSON server on the Unix socket (Unix only).
//!
//! Nothing here logs content: logs carry ids, counts, stop reasons and durations.

pub mod engine;
pub mod error;
pub mod host;
pub mod journal;
pub mod paths;
pub mod profile;
pub mod seal;
#[cfg(unix)]
pub mod server;
pub mod tokens;

pub use error::{AgentError, Code};

/// The protocol version this host speaks.
pub const PROTOCOL_VERSION: u64 = 1;

/// Lowercase hex of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// Lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex(&Sha256::digest(bytes))
}

/// `count` random bytes from the operating system.
pub(crate) fn random_bytes<const N: usize>() -> Result<[u8; N], AgentError> {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; N];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| AgentError::internal("the system random source failed"))?;
    Ok(bytes)
}

/// The current time as RFC 3339 with milliseconds, as the runtime records it.
pub(crate) fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
