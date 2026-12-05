//! JSONL persistence, compaction, atomic writes, and advisory lock files.

use crate::errors::{RootsError, RootsResult};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

/// A lock older than this was left by a dead process (ADR 0090).
pub const LOCK_STALE_MS: u64 = luuna_fs::lock::STALE_AFTER.as_millis() as u64;
/// How long a taker waits for a held lock (ADR 0090).
pub const LOCK_TIMEOUT_MS: u64 = luuna_fs::lock::TIMEOUT.as_millis() as u64;

#[derive(Clone, Copy, Debug)]
pub struct LockOptions {
    pub stale_ms: u64,
    pub timeout_ms: u64,
}

impl Default for LockOptions {
    fn default() -> Self {
        Self {
            stale_ms: LOCK_STALE_MS,
            timeout_ms: LOCK_TIMEOUT_MS,
        }
    }
}

pub trait HasId {
    fn id(&self) -> &str;
}

fn io_error(error: impl ToString) -> RootsError {
    RootsError::error(error.to_string())
}

/// Runs `action` while holding `<file>.lock`, with the lock protocol every
/// `.luuna/` store shares (`luuna-fs`, ADR 0090). The folder is created
/// first. The lock is removed when `action` returns, fails or panics.
pub fn with_lock<T, F>(file: impl AsRef<Path>, action: F, options: LockOptions) -> RootsResult<T>
where
    F: FnOnce() -> RootsResult<T>,
{
    let file = file.as_ref();
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent).map_err(io_error)?;
    }
    let options = luuna_fs::LockOptions {
        timeout: Duration::from_millis(options.timeout_ms),
        stale_after: Duration::from_millis(options.stale_ms),
        ..luuna_fs::LockOptions::default()
    };
    let _lock = luuna_fs::acquire_with(file, options).map_err(|error| match error {
        luuna_fs::LockError::Timeout { .. } => {
            RootsError::error(format!("timeout acquiring lock for {}", file.display()))
        }
        other => io_error(other),
    })?;
    action()
}

/// Write via the shared atomic writer (ADR 0090), so readers never observe a
/// partial JSONL/YAML file. The folder is created first.
pub fn atomic_write(file: impl AsRef<Path>, content: &str) -> RootsResult<()> {
    let file = file.as_ref();
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent).map_err(io_error)?;
    }
    luuna_fs::write_atomic(file, content.as_bytes()).map_err(io_error)
}

/// Parse JSONL exactly as Roots historically does: blank, malformed, and
/// non-object rows are ignored.  Type conversion failures are ignored too,
/// which preserves the tolerant read behavior of the TypeScript cast.
#[must_use]
pub fn parse_jsonl_values(content: &str) -> Vec<Value> {
    content
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            match serde_json::from_str::<Value>(line) {
                Ok(Value::Object(map)) => Some(Value::Object(map)),
                _ => None,
            }
        })
        .collect()
}

#[must_use]
pub fn parse_jsonl<T: DeserializeOwned>(content: &str) -> Vec<T> {
    parse_jsonl_values(content)
        .into_iter()
        .filter_map(|value| serde_json::from_value(value).ok())
        .collect()
}

pub fn read_jsonl_values(file: impl AsRef<Path>) -> RootsResult<Vec<Value>> {
    let file = file.as_ref();
    if !file.exists() {
        return Ok(Vec::new());
    }
    fs::read_to_string(file)
        .map(|content| parse_jsonl_values(&content))
        .map_err(io_error)
}

pub fn read_jsonl_file<T: DeserializeOwned>(file: impl AsRef<Path>) -> RootsResult<Vec<T>> {
    let file = file.as_ref();
    if !file.exists() {
        return Ok(Vec::new());
    }
    fs::read_to_string(file)
        .map(|content| parse_jsonl(&content))
        .map_err(io_error)
}

#[must_use]
pub fn dedup_by<T, F>(items: Vec<T>, mut key: F) -> Vec<T>
where
    F: FnMut(&T) -> String,
{
    let mut indices = HashMap::new();
    let mut output = Vec::new();
    for item in items {
        let item_key = key(&item);
        if let Some(index) = indices.get(&item_key).copied() {
            output[index] = item;
        } else {
            indices.insert(item_key, output.len());
            output.push(item);
        }
    }
    output
}

#[must_use]
pub fn dedup_by_id<T: HasId>(items: Vec<T>) -> Vec<T> {
    dedup_by(items, |item| item.id().to_owned())
}

pub fn serialize_jsonl<T: Serialize>(records: &[T]) -> RootsResult<String> {
    if records.is_empty() {
        return Ok(String::new());
    }
    records
        .iter()
        .map(|record| serde_json::to_string(record).map_err(io_error))
        .collect::<RootsResult<Vec<_>>>()
        .map(|lines| format!("{}\n", lines.join("\n")))
}

pub fn write_jsonl_file<T: Serialize>(file: impl AsRef<Path>, records: &[T]) -> RootsResult<()> {
    atomic_write(file, &serialize_jsonl(records)?)
}

pub fn append_jsonl_file<T: Serialize>(file: impl AsRef<Path>, records: &[T]) -> RootsResult<()> {
    if records.is_empty() {
        return Ok(());
    }
    let file = file.as_ref();
    let existing = if file.exists() {
        fs::read_to_string(file).map_err(io_error)?
    } else {
        String::new()
    };
    let prefix = if existing.is_empty() || existing.ends_with('\n') {
        existing
    } else {
        format!("{existing}\n")
    };
    atomic_write(file, &(prefix + &serialize_jsonl(records)?))
}

pub fn read_table<T: DeserializeOwned + HasId>(file: impl AsRef<Path>) -> RootsResult<Vec<T>> {
    read_jsonl_file(file).map(dedup_by_id)
}

pub fn update_table<T, R, F>(file: impl AsRef<Path>, action: F) -> RootsResult<R>
where
    T: DeserializeOwned + Serialize + HasId,
    F: FnOnce(Vec<T>) -> RootsResult<(Vec<T>, bool, R)>,
{
    let file = file.as_ref();
    with_lock(
        file,
        || {
            let (rows, write, result) = action(read_table(file)?)?;
            if write {
                write_jsonl_file(file, &dedup_by_id(rows))?;
            }
            Ok(result)
        },
        LockOptions::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
    struct Row {
        id: String,
        value: u8,
    }
    impl HasId for Row {
        fn id(&self) -> &str {
            &self.id
        }
    }

    #[test]
    fn jsonl_is_tolerant_and_last_wins_in_first_seen_order() {
        let values: Vec<Row> =
            parse_jsonl("{\"id\":\"a\",\"value\":1}\nnot json\n[]\n{\"id\":\"a\",\"value\":2}\n");
        let rows = dedup_by_id(values);
        assert_eq!(
            rows,
            vec![Row {
                id: "a".into(),
                value: 2
            }]
        );
        assert_eq!(
            serialize_jsonl(&rows).expect("serialize"),
            "{\"id\":\"a\",\"value\":2}\n"
        );
    }

    #[test]
    fn with_lock_holds_and_releases_the_lock() {
        let dir = std::env::temp_dir().join(format!("intent-lock-{}", crate::ids::random_hex(8)));
        let file = dir.join("records.jsonl");
        let lock = dir.join("records.jsonl.lock");
        let seen = with_lock(&file, || Ok(lock.exists()), LockOptions::default()).unwrap();
        assert!(seen, "the lock is held while the action runs");
        assert!(!lock.exists(), "and removed afterwards");
        let failed: RootsResult<()> = with_lock(
            &file,
            || Err(RootsError::error("no")),
            LockOptions::default(),
        );
        assert!(failed.is_err());
        assert!(!lock.exists(), "also after a failure");
        fs::write(&lock, "").unwrap();
        let error = with_lock(
            &file,
            || Ok(()),
            LockOptions {
                stale_ms: LOCK_STALE_MS,
                timeout_ms: 100,
            },
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("timeout acquiring lock for {}", file.display())
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
