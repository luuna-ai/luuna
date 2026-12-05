//! The file primitives shared by every `.luuna/` store (ADR 0090): Missions
//! tickets, Atlas memory, Beacon prompts and artifacts, and Intent.
//!
//! - [`lock`]: the `<file>.lock` protocol. A lock file is created exclusively;
//!   a taker waits with a deadline; a lock left behind by a crashed process is
//!   reclaimed by renaming it aside and removing it only if it is still the
//!   same file, so two takers can never both reclaim one lock.
//! - [`write`]: replacing a file atomically through a temporary sibling that
//!   is synced and renamed over the target.
//!
//! The crate uses std only, so every store can depend on it.

pub mod lock;
pub mod write;

mod random;

pub use lock::{acquire, acquire_with, lock_path, reclaim_stale, FileLock, LockError, LockOptions};
pub use write::{rename_replacing, write_atomic, WriteError, WriteStep};
