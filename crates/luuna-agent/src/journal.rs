//! The agent journal: a SQLite file of its own (`<data>/agent/journal.sqlite`), separate from the
//! runtime database, opened with WAL, `synchronous=FULL` and `secure_delete=ON`.
//!
//! Content (user text, the system prompt and tool definitions, model messages, tool results) is
//! stored only sealed ([`crate::seal`]). Metadata (ids, sequence numbers, step states, token counts,
//! timestamps, stop reasons, tool names) is plaintext for recovery and inspection.
//!
//! Every method that changes state is one transaction, so a crash leaves either all of a step or
//! none of it. The turn state machine that drives these methods is in [`crate::host`].

use crate::seal::SealKey;
use crate::{AgentError, Code};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::Value;
use std::path::Path;

/// Ordered, append-only schema migrations (as in `luuna-storage`): a shipped migration is never
/// edited; `PRAGMA user_version` records the last one applied.
const MIGRATIONS: &[(u32, &str)] = &[
    (
        1,
        "CREATE TABLE conversations(
        id TEXT PRIMARY KEY,
        profile TEXT NOT NULL,
        seal_key_hash TEXT NOT NULL,
        fingerprint TEXT NOT NULL,
        model TEXT NOT NULL,
        created_at TEXT NOT NULL
    );
    CREATE TABLE turns(
        id TEXT PRIMARY KEY,
        conversation_id TEXT NOT NULL REFERENCES conversations(id),
        request_id TEXT NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('running','parked','done','failed','cancelled')),
        model_rounds INTEGER NOT NULL DEFAULT 0,
        tool_rounds INTEGER NOT NULL DEFAULT 0,
        stop_reason TEXT,
        failure_code TEXT,
        usage TEXT NOT NULL DEFAULT '{}',
        created_at TEXT NOT NULL,
        finished_at TEXT,
        UNIQUE(conversation_id, request_id)
    );
    CREATE TABLE entries(
        conversation_id TEXT NOT NULL REFERENCES conversations(id),
        seq INTEGER NOT NULL,
        turn_id TEXT,
        kind TEXT NOT NULL CHECK(kind IN ('config','user','assistant','tool_result','note')),
        sealed BLOB NOT NULL,
        meta TEXT NOT NULL DEFAULT '{}',
        created_at TEXT NOT NULL,
        PRIMARY KEY(conversation_id, seq)
    );
    CREATE TABLE steps(
        id TEXT PRIMARY KEY,
        conversation_id TEXT NOT NULL REFERENCES conversations(id),
        turn_id TEXT NOT NULL REFERENCES turns(id),
        round INTEGER NOT NULL,
        kind TEXT NOT NULL CHECK(kind IN ('model','tool')),
        call_id TEXT,
        name TEXT,
        state TEXT NOT NULL CHECK(state IN ('claimed','done','unknown','parked')),
        attempts INTEGER NOT NULL DEFAULT 0,
        park_token_hash TEXT,
        entry_seq INTEGER,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        UNIQUE(conversation_id, call_id)
    );
    CREATE INDEX steps_by_turn ON steps(turn_id, kind, state);
    CREATE TABLE tombstones(
        conversation_id TEXT PRIMARY KEY,
        profile TEXT NOT NULL,
        deleted_at TEXT NOT NULL
    );",
    ),
    (
        2,
        // Protocol v1 amendments: the `cancelled_partial` turn state (A4), every park token issued
        // for a call (A5) and the conversation's own tool-round limit (A1). `turns` is rebuilt to
        // widen its CHECK; `migrate` runs this with foreign keys off and checks them after.
        "CREATE TABLE turns_v2(
        id TEXT PRIMARY KEY,
        conversation_id TEXT NOT NULL REFERENCES conversations(id),
        request_id TEXT NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('running','parked','done','failed','cancelled','cancelled_partial')),
        model_rounds INTEGER NOT NULL DEFAULT 0,
        tool_rounds INTEGER NOT NULL DEFAULT 0,
        stop_reason TEXT,
        failure_code TEXT,
        usage TEXT NOT NULL DEFAULT '{}',
        created_at TEXT NOT NULL,
        finished_at TEXT,
        UNIQUE(conversation_id, request_id)
    );
    INSERT INTO turns_v2 SELECT id, conversation_id, request_id, state, model_rounds, tool_rounds, stop_reason, failure_code, usage, created_at, finished_at FROM turns ORDER BY rowid;
    DROP TABLE turns;
    ALTER TABLE turns_v2 RENAME TO turns;
    CREATE TABLE park_tokens(
        conversation_id TEXT NOT NULL REFERENCES conversations(id),
        call_id TEXT NOT NULL,
        token_hash TEXT NOT NULL,
        created_at TEXT NOT NULL,
        PRIMARY KEY(conversation_id, call_id, token_hash)
    );
    INSERT INTO park_tokens(conversation_id, call_id, token_hash, created_at)
        SELECT conversation_id, call_id, park_token_hash, updated_at FROM steps
        WHERE kind = 'tool' AND state = 'parked' AND park_token_hash IS NOT NULL;
    ALTER TABLE conversations ADD COLUMN max_tool_rounds INTEGER;",
    ),
];

/// The schema version this build writes.
pub const SCHEMA_VERSION: u32 = MIGRATIONS[MIGRATIONS.len() - 1].0;

/// A model step is tried at most this many times (the first attempt and two retries after a
/// crash) before its turn fails with `model_retry_exhausted`.
pub const MAX_MODEL_ATTEMPTS: i64 = 3;

/// A conversation's plaintext row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversation {
    pub id: String,
    pub profile: String,
    pub seal_key_hash: String,
    pub fingerprint: String,
    pub model: String,
    /// The tool-round limit the client last asked for (`open.max_tool_rounds`, A1), unclamped.
    pub max_tool_rounds: Option<i64>,
}

/// A turn's plaintext row.
#[derive(Clone, Debug, PartialEq)]
pub struct Turn {
    pub id: String,
    pub conversation_id: String,
    pub request_id: String,
    pub state: String,
    pub model_rounds: i64,
    pub tool_rounds: i64,
    pub stop_reason: Option<String>,
    pub failure_code: Option<String>,
    pub usage: Value,
}

impl Turn {
    /// Whether the turn still owns the conversation (running or parked).
    pub fn active(&self) -> bool {
        self.state == "running" || self.state == "parked"
    }

    /// Whether the turn's entries are replayed to the provider on later model calls (A3): a
    /// `failed` or `cancelled` turn is not; `cancelled_partial` (A4) is.
    pub fn replayed(&self) -> bool {
        !matches!(self.state.as_str(), "failed" | "cancelled")
    }
}

/// One journal entry, still sealed.
#[derive(Clone, Debug)]
pub struct Entry {
    pub seq: i64,
    pub turn_id: Option<String>,
    pub kind: String,
    pub sealed: Vec<u8>,
    pub meta: Value,
}

/// A step row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub id: String,
    pub turn_id: String,
    pub round: i64,
    pub kind: String,
    pub call_id: Option<String>,
    pub name: Option<String>,
    pub state: String,
    pub attempts: i64,
    pub park_token_hash: Option<String>,
}

/// What [`Journal::claim_model_step`] decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Claim {
    /// The step to call the model for, and its attempt number (1 for the first).
    Step {
        id: String,
        round: i64,
        attempts: i64,
    },
    /// A claimed step was already tried `MAX_MODEL_ATTEMPTS` times.
    Exhausted,
}

/// A tool call from a committed model message, as the host decided it.
#[derive(Debug)]
pub enum ToolDecision {
    /// Allowed: parked for the client with the SHA-256 of its park token.
    Park {
        call_id: String,
        name: String,
        park_token_hash: String,
    },
    /// Not allowed or not run: answered at once with this sealed-on-write `tool_result` block and
    /// never sent to the client.
    Answer {
        call_id: String,
        name: String,
        block: Vec<u8>,
    },
}

/// Outcome of committing a client's tool result.
#[derive(Debug, PartialEq, Eq)]
pub enum ToolResultCommit {
    /// The call was already answered: nothing changed.
    Duplicate,
    /// Committed; `round_complete` when no call of the turn is still parked.
    Committed {
        turn_id: String,
        round_complete: bool,
    },
}

pub struct Journal {
    conn: Connection,
}

fn sql_now() -> String {
    crate::now()
}

fn read_turn(row: &rusqlite::Row<'_>) -> rusqlite::Result<Turn> {
    let usage: String = row.get(8)?;
    Ok(Turn {
        id: row.get(0)?,
        conversation_id: row.get(1)?,
        request_id: row.get(2)?,
        state: row.get(3)?,
        model_rounds: row.get(4)?,
        tool_rounds: row.get(5)?,
        stop_reason: row.get(6)?,
        failure_code: row.get(7)?,
        usage: serde_json::from_str(&usage).unwrap_or(Value::Object(Default::default())),
    })
}

const TURN_COLUMNS: &str = "id, conversation_id, request_id, state, model_rounds, tool_rounds, stop_reason, failure_code, usage";
const STEP_COLUMNS: &str =
    "id, turn_id, round, kind, call_id, name, state, attempts, park_token_hash";

fn read_step(row: &rusqlite::Row<'_>) -> rusqlite::Result<Step> {
    Ok(Step {
        id: row.get(0)?,
        turn_id: row.get(1)?,
        round: row.get(2)?,
        kind: row.get(3)?,
        call_id: row.get(4)?,
        name: row.get(5)?,
        state: row.get(6)?,
        attempts: row.get(7)?,
        park_token_hash: row.get(8)?,
    })
}

fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Appends one sealed entry at the conversation's next sequence number.
fn append(
    tx: &Transaction<'_>,
    key: &SealKey,
    conversation_id: &str,
    turn_id: Option<&str>,
    kind: &str,
    plaintext: &[u8],
    meta: &Value,
) -> Result<i64, AgentError> {
    let seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM entries WHERE conversation_id = ?1",
        params![conversation_id],
        |row| row.get(0),
    )?;
    let sealed = key.seal(conversation_id, kind, seq, plaintext)?;
    tx.execute(
        "INSERT INTO entries(conversation_id, seq, turn_id, kind, sealed, meta, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![conversation_id, seq, turn_id, kind, sealed, meta.to_string(), sql_now()],
    )?;
    Ok(seq)
}

/// Adds every number of `add` to `into` (token counts), keeping other fields.
pub fn add_usage(into: &mut Value, add: &Value) {
    let (Some(into), Some(add)) = (into.as_object_mut(), add.as_object()) else {
        return;
    };
    for (name, value) in add {
        if let Some(n) = value.as_u64() {
            let sum = into.get(name).and_then(Value::as_u64).unwrap_or(0) + n;
            into.insert(name.clone(), Value::from(sum));
        }
    }
}

/// Sets the journal and its `-wal` and `-shm` files (those that exist) to mode 0600.
fn restrict_files(path: &Path) -> Result<(), AgentError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let base = path.as_os_str().to_owned();
        for suffix in ["", "-wal", "-shm"] {
            let mut name = base.clone();
            name.push(suffix);
            let file = std::path::PathBuf::from(name);
            match std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(AgentError::internal(format!(
                        "cannot restrict {}: {error}",
                        file.display()
                    )))
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

impl Journal {
    /// Opens (creating, mode 0600) and migrates the journal.
    ///
    /// The file is created 0600 before SQLite opens it, and on every open the database and its
    /// `-wal` and `-shm` files are set to 0600 (SQLite gives those the database's mode, but a file
    /// left by an older build or another umask is corrected here).
    pub fn open(path: &Path) -> Result<Journal, AgentError> {
        #[cfg(unix)]
        if !path.exists() {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(path)
                .map_err(|error| {
                    AgentError::internal(format!("cannot create {}: {error}", path.display()))
                })?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON;",
        )?;
        let mut journal = Journal { conn };
        journal.migrate()?;
        restrict_files(path)?;
        Ok(journal)
    }

    fn migrate(&mut self) -> Result<(), AgentError> {
        let version: u32 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(AgentError::internal(format!(
                "the agent journal has schema {version}, newer than this runtime's {SCHEMA_VERSION}; use a newer Luuna"
            )));
        }
        if version == SCHEMA_VERSION {
            return Ok(());
        }
        // A migration may rebuild a table others reference; foreign keys are checked after it.
        // (The pragma is a no-op inside a transaction, so it is set around them.)
        self.conn.execute_batch("PRAGMA foreign_keys=OFF")?;
        let result = (|| -> Result<(), AgentError> {
            for (number, script) in MIGRATIONS.iter().filter(|(n, _)| *n > version) {
                let tx = self.conn.transaction()?;
                tx.execute_batch(script)?;
                let broken: i64 =
                    tx.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                        row.get(0)
                    })?;
                if broken > 0 {
                    return Err(AgentError::internal(format!(
                        "agent journal migration {number} broke {broken} foreign key(s)"
                    )));
                }
                tx.execute_batch(&format!("PRAGMA user_version = {number}"))?;
                tx.commit()?;
            }
            Ok(())
        })();
        self.conn.execute_batch("PRAGMA foreign_keys=ON")?;
        result
    }

    /// The pragma values that make the journal crash-safe, for tests and `doctor`.
    pub fn durability(&self) -> Result<(String, i64, i64), AgentError> {
        let mode: String = self
            .conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        let sync: i64 = self
            .conn
            .query_row("PRAGMA synchronous", [], |row| row.get(0))?;
        let secure: i64 = self
            .conn
            .query_row("PRAGMA secure_delete", [], |row| row.get(0))?;
        Ok((mode, sync, secure))
    }

    /// Creates a conversation bound to `key` and seals its configuration as entry 1.
    pub fn create_conversation(
        &mut self,
        profile: &str,
        key: &SealKey,
        fingerprint: &str,
        model: &str,
        max_tool_rounds: Option<i64>,
        config: &[u8],
    ) -> Result<String, AgentError> {
        let id = new_id();
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO conversations(id, profile, seal_key_hash, fingerprint, model, created_at, max_tool_rounds) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, profile, key.hash(), fingerprint, model, sql_now(), max_tool_rounds],
        )?;
        append(
            &tx,
            key,
            &id,
            None,
            "config",
            config,
            &Value::Object(Default::default()),
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Records the tool-round limit an `open` asked for (A1).
    pub fn set_max_tool_rounds(&mut self, id: &str, rounds: i64) -> Result<(), AgentError> {
        self.conn.execute(
            "UPDATE conversations SET max_tool_rounds = ?2 WHERE id = ?1",
            params![id, rounds],
        )?;
        Ok(())
    }

    pub fn conversation(&self, id: &str) -> Result<Option<Conversation>, AgentError> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, profile, seal_key_hash, fingerprint, model, max_tool_rounds FROM conversations WHERE id = ?1",
                params![id],
                |row| {
                    Ok(Conversation {
                        id: row.get(0)?,
                        profile: row.get(1)?,
                        seal_key_hash: row.get(2)?,
                        fingerprint: row.get(3)?,
                        model: row.get(4)?,
                        max_tool_rounds: row.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    /// Every conversation `profile` owns, oldest id first.
    pub fn conversation_ids(&self, profile: &str) -> Result<Vec<String>, AgentError> {
        let mut statement = self
            .conn
            .prepare("SELECT id FROM conversations WHERE profile = ?1 ORDER BY id")?;
        let ids = statement
            .query_map(params![profile], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(ids)
    }

    pub fn turn(&self, id: &str) -> Result<Option<Turn>, AgentError> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {TURN_COLUMNS} FROM turns WHERE id = ?1"),
                params![id],
                read_turn,
            )
            .optional()?)
    }

    pub fn turn_by_request(
        &self,
        conversation_id: &str,
        request_id: &str,
    ) -> Result<Option<Turn>, AgentError> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {TURN_COLUMNS} FROM turns WHERE conversation_id = ?1 AND request_id = ?2"
                ),
                params![conversation_id, request_id],
                read_turn,
            )
            .optional()?)
    }

    /// The conversation's running or parked turn, if any.
    pub fn active_turn(&self, conversation_id: &str) -> Result<Option<Turn>, AgentError> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {TURN_COLUMNS} FROM turns WHERE conversation_id = ?1 AND state IN ('running','parked') ORDER BY rowid DESC LIMIT 1"
                ),
                params![conversation_id],
                read_turn,
            )
            .optional()?)
    }

    pub fn turns(&self, conversation_id: &str) -> Result<Vec<Turn>, AgentError> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT {TURN_COLUMNS} FROM turns WHERE conversation_id = ?1 ORDER BY rowid"
        ))?;
        let rows = statement
            .query_map(params![conversation_id], read_turn)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Rule 1: commits the turn row and the sealed user entry. A repeated `request_id` returns the
    /// existing turn and `true`; another active turn is `busy`.
    pub fn begin_turn(
        &mut self,
        conversation_id: &str,
        request_id: &str,
        key: &SealKey,
        content: &[u8],
    ) -> Result<(Turn, bool), AgentError> {
        let tx = self.conn.transaction()?;
        let existing = tx
            .query_row(
                &format!(
                    "SELECT {TURN_COLUMNS} FROM turns WHERE conversation_id = ?1 AND request_id = ?2"
                ),
                params![conversation_id, request_id],
                read_turn,
            )
            .optional()?;
        if let Some(turn) = existing {
            return Ok((turn, true));
        }
        let busy: i64 = tx.query_row(
            "SELECT COUNT(*) FROM turns WHERE conversation_id = ?1 AND state IN ('running','parked')",
            params![conversation_id],
            |row| row.get(0),
        )?;
        if busy > 0 {
            return Err(AgentError::new(
                Code::Busy,
                "a turn is already running in this conversation",
            ));
        }
        let id = new_id();
        tx.execute(
            "INSERT INTO turns(id, conversation_id, request_id, state, created_at) VALUES (?1, ?2, ?3, 'running', ?4)",
            params![id, conversation_id, request_id, sql_now()],
        )?;
        append(
            &tx,
            key,
            conversation_id,
            Some(&id),
            "user",
            content,
            &serde_json::json!({"request_id": request_id}),
        )?;
        let turn = tx.query_row(
            &format!("SELECT {TURN_COLUMNS} FROM turns WHERE id = ?1"),
            params![id],
            read_turn,
        )?;
        tx.commit()?;
        Ok((turn, false))
    }

    /// Rule 2: claims the turn's model step before the request is sent. A step left `claimed` by
    /// a crash is claimed again with one more attempt, until `MAX_MODEL_ATTEMPTS`.
    pub fn claim_model_step(&mut self, turn_id: &str) -> Result<Claim, AgentError> {
        let tx = self.conn.transaction()?;
        let claimed = tx
            .query_row(
                "SELECT id, round, attempts FROM steps WHERE turn_id = ?1 AND kind = 'model' AND state = 'claimed'",
                params![turn_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)),
            )
            .optional()?;
        let claim = match claimed {
            Some((_, _, attempts)) if attempts >= MAX_MODEL_ATTEMPTS => Claim::Exhausted,
            Some((id, round, attempts)) => {
                tx.execute(
                    "UPDATE steps SET attempts = attempts + 1, updated_at = ?2 WHERE id = ?1",
                    params![id, sql_now()],
                )?;
                Claim::Step {
                    id,
                    round,
                    attempts: attempts + 1,
                }
            }
            None => {
                let (conversation_id, rounds): (String, i64) = tx.query_row(
                    "SELECT conversation_id, model_rounds FROM turns WHERE id = ?1",
                    params![turn_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let id = new_id();
                let now = sql_now();
                tx.execute(
                    "INSERT INTO steps(id, conversation_id, turn_id, round, kind, state, attempts, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, 'model', 'claimed', 1, ?5, ?5)",
                    params![id, conversation_id, turn_id, rounds + 1, now],
                )?;
                Claim::Step {
                    id,
                    round: rounds + 1,
                    attempts: 1,
                }
            }
        };
        tx.commit()?;
        Ok(claim)
    }

    /// Appends the sealed round-limit note to the turn once (it joins the last tool results).
    pub fn ensure_note(
        &mut self,
        conversation_id: &str,
        turn_id: &str,
        key: &SealKey,
        block: &[u8],
    ) -> Result<(), AgentError> {
        let tx = self.conn.transaction()?;
        let present: i64 = tx.query_row(
            "SELECT COUNT(*) FROM entries WHERE turn_id = ?1 AND kind = 'note'",
            params![turn_id],
            |row| row.get(0),
        )?;
        if present == 0 {
            append(
                &tx,
                key,
                conversation_id,
                Some(turn_id),
                "note",
                block,
                &serde_json::json!({"note": "round_limit"}),
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Commits a model response in one transaction: the exact message bytes (sealed), the step
    /// `done`, usage, each tool call parked or answered, and the turn's next state:
    /// `next_state` is `running`, `parked`, `done` or `failed`.
    ///
    /// Commits only while the step is still `claimed` and the turn still `running`: a result that
    /// arrives after the turn was cancelled (or failed, or claimed again) changes nothing and
    /// returns `None`, so a late model call never resurrects a finished turn.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_model_result(
        &mut self,
        conversation_id: &str,
        turn_id: &str,
        step_id: &str,
        key: &SealKey,
        message: &[u8],
        stop_reason: &str,
        usage: &Value,
        tools: &[ToolDecision],
        next_state: &str,
        failure_code: Option<&str>,
    ) -> Result<Option<Turn>, AgentError> {
        let tx = self.conn.transaction()?;
        let now = sql_now();
        let claimed = tx.execute(
            "UPDATE steps SET state = 'done', updated_at = ?2 WHERE id = ?1 AND turn_id = ?3 AND kind = 'model' AND state = 'claimed'",
            params![step_id, now, turn_id],
        )?;
        let running: i64 = tx.query_row(
            "SELECT COUNT(*) FROM turns WHERE id = ?1 AND state = 'running'",
            params![turn_id],
            |row| row.get(0),
        )?;
        if claimed == 0 || running == 0 {
            // Dropping the transaction rolls it back.
            return Ok(None);
        }
        let (round, mut total): (i64, Value) = tx.query_row(
            "SELECT model_rounds + 1, usage FROM turns WHERE id = ?1",
            params![turn_id],
            |row| {
                let usage: String = row.get(1)?;
                Ok((
                    row.get(0)?,
                    serde_json::from_str(&usage).unwrap_or(Value::Object(Default::default())),
                ))
            },
        )?;
        let seq = append(
            &tx,
            key,
            conversation_id,
            Some(turn_id),
            "assistant",
            message,
            &serde_json::json!({"round": round, "stop_reason": stop_reason, "usage": usage}),
        )?;
        tx.execute(
            "UPDATE steps SET entry_seq = ?2 WHERE id = ?1",
            params![step_id, seq],
        )?;
        for tool in tools {
            match tool {
                ToolDecision::Park {
                    call_id,
                    name,
                    park_token_hash,
                } => {
                    tx.execute(
                        "INSERT INTO steps(id, conversation_id, turn_id, round, kind, call_id, name, state, park_token_hash, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, 'tool', ?5, ?6, 'parked', ?7, ?8, ?8)",
                        params![new_id(), conversation_id, turn_id, round, call_id, name, park_token_hash, now],
                    )?;
                    tx.execute(
                        "INSERT INTO park_tokens(conversation_id, call_id, token_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
                        params![conversation_id, call_id, park_token_hash, now],
                    )?;
                }
                ToolDecision::Answer {
                    call_id,
                    name,
                    block,
                } => {
                    let result = append(
                        &tx,
                        key,
                        conversation_id,
                        Some(turn_id),
                        "tool_result",
                        block,
                        &serde_json::json!({"call_id": call_id, "name": name, "is_error": true, "client": false}),
                    )?;
                    tx.execute(
                        "INSERT INTO steps(id, conversation_id, turn_id, round, kind, call_id, name, state, entry_seq, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, 'tool', ?5, ?6, 'done', ?7, ?8, ?8)",
                        params![new_id(), conversation_id, turn_id, round, call_id, name, result, now],
                    )?;
                }
            }
        }
        add_usage(&mut total, usage);
        let tool_round = i64::from(!tools.is_empty());
        let finished = matches!(next_state, "done" | "failed");
        tx.execute(
            "UPDATE turns SET model_rounds = ?2, tool_rounds = tool_rounds + ?3, usage = ?4, state = ?5, stop_reason = ?6, failure_code = ?7, finished_at = CASE WHEN ?8 THEN ?9 ELSE finished_at END WHERE id = ?1 AND state = 'running'",
            params![turn_id, round, tool_round, total.to_string(), next_state, stop_reason, failure_code, finished, now],
        )?;
        let turn = tx.query_row(
            &format!("SELECT {TURN_COLUMNS} FROM turns WHERE id = ?1"),
            params![turn_id],
            read_turn,
        )?;
        tx.commit()?;
        Ok(Some(turn))
    }

    /// Ends an active (running or parked) turn as `failed` or `cancelled`. A claimed model step
    /// becomes `unknown`: its request may have reached the provider, and it is never retried for
    /// this turn. Returns false, changing nothing, when the turn had already ended.
    pub fn finish_turn(
        &mut self,
        turn_id: &str,
        state: &str,
        failure_code: Option<&str>,
    ) -> Result<bool, AgentError> {
        let tx = self.conn.transaction()?;
        let now = sql_now();
        let changed = tx.execute(
            "UPDATE turns SET state = ?2, failure_code = ?3, finished_at = ?4 WHERE id = ?1 AND state IN ('running','parked')",
            params![turn_id, state, failure_code, now],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        tx.execute(
            "UPDATE steps SET state = 'unknown', updated_at = ?2 WHERE turn_id = ?1 AND kind = 'model' AND state = 'claimed'",
            params![turn_id, now],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Answers every parked call of `turn_id` with `block_for(call_id)` (sealed; never sent to the
    /// client), then ends the turn. Used by `cancel`: with `keep_partial` and at least one
    /// committed model message the turn becomes `cancelled_partial` (replayed, A4), otherwise
    /// `cancelled` (excluded from replay, A3). Returns the state written, or None when the turn
    /// had already ended.
    pub fn close_parked(
        &mut self,
        conversation_id: &str,
        turn_id: &str,
        key: &SealKey,
        block_for: impl Fn(&str) -> Vec<u8>,
        keep_partial: bool,
    ) -> Result<Option<&'static str>, AgentError> {
        let tx = self.conn.transaction()?;
        let active: i64 = tx.query_row(
            "SELECT COUNT(*) FROM turns WHERE id = ?1 AND state IN ('running','parked')",
            params![turn_id],
            |row| row.get(0),
        )?;
        if active == 0 {
            return Ok(None);
        }
        let messages: i64 = tx.query_row(
            "SELECT COUNT(*) FROM entries WHERE turn_id = ?1 AND kind = 'assistant'",
            params![turn_id],
            |row| row.get(0),
        )?;
        let state = if keep_partial && messages > 0 {
            "cancelled_partial"
        } else {
            "cancelled"
        };
        let parked: Vec<(String, String, String)> = {
            let mut statement = tx.prepare(
                "SELECT id, call_id, COALESCE(name, '') FROM steps WHERE turn_id = ?1 AND kind = 'tool' AND state = 'parked' ORDER BY rowid",
            )?;
            let rows = statement
                .query_map(params![turn_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        let now = sql_now();
        for (step, call_id, name) in parked {
            let seq = append(
                &tx,
                key,
                conversation_id,
                Some(turn_id),
                "tool_result",
                &block_for(&call_id),
                &serde_json::json!({"call_id": call_id, "name": name, "is_error": true, "client": false}),
            )?;
            tx.execute(
                "UPDATE steps SET state = 'done', entry_seq = ?2, park_token_hash = NULL, updated_at = ?3 WHERE id = ?1",
                params![step, seq, now],
            )?;
            tx.execute(
                "DELETE FROM park_tokens WHERE conversation_id = ?1 AND call_id = ?2",
                params![conversation_id, call_id],
            )?;
        }
        tx.execute(
            "UPDATE steps SET state = 'unknown', updated_at = ?2 WHERE turn_id = ?1 AND kind = 'model' AND state = 'claimed'",
            params![turn_id, now],
        )?;
        tx.execute(
            "UPDATE turns SET state = ?2, finished_at = ?3 WHERE id = ?1",
            params![turn_id, state, now],
        )?;
        tx.commit()?;
        Ok(Some(state))
    }

    /// The tool step for `call_id` in a conversation.
    pub fn tool_step(
        &self,
        conversation_id: &str,
        call_id: &str,
    ) -> Result<Option<Step>, AgentError> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {STEP_COLUMNS} FROM steps WHERE conversation_id = ?1 AND call_id = ?2 AND kind = 'tool'"
                ),
                params![conversation_id, call_id],
                read_step,
            )
            .optional()?)
    }

    /// Every step of a turn, oldest first.
    pub fn steps(&self, turn_id: &str) -> Result<Vec<Step>, AgentError> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT {STEP_COLUMNS} FROM steps WHERE turn_id = ?1 ORDER BY rowid"
        ))?;
        let rows = statement
            .query_map(params![turn_id], read_step)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Adds a park token for a parked call (a re-offer after reconnecting, A5). Every token
    /// issued for the call stays valid until the call has a result.
    pub fn add_park_token(
        &mut self,
        conversation_id: &str,
        call_id: &str,
        park_token_hash: &str,
    ) -> Result<(), AgentError> {
        self.conn.execute(
            "INSERT OR IGNORE INTO park_tokens(conversation_id, call_id, token_hash, created_at)
             SELECT ?1, ?2, ?3, ?4 WHERE EXISTS (SELECT 1 FROM steps WHERE conversation_id = ?1 AND call_id = ?2 AND kind = 'tool' AND state = 'parked')",
            params![conversation_id, call_id, park_token_hash, sql_now()],
        )?;
        Ok(())
    }

    /// The hashes of every valid park token of a call.
    pub fn park_token_hashes(
        &self,
        conversation_id: &str,
        call_id: &str,
    ) -> Result<Vec<String>, AgentError> {
        let mut statement = self.conn.prepare(
            "SELECT token_hash FROM park_tokens WHERE conversation_id = ?1 AND call_id = ?2",
        )?;
        let rows = statement
            .query_map(params![conversation_id, call_id], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(rows)
    }

    /// Rule 3: commits a client's tool result (a sealed `tool_result` block) for a parked call. A
    /// call already answered is a duplicate and changes nothing. The park token is checked by the
    /// caller against `Step::park_token_hash`.
    pub fn commit_tool_result(
        &mut self,
        conversation_id: &str,
        call_id: &str,
        key: &SealKey,
        block: &[u8],
        is_error: bool,
    ) -> Result<ToolResultCommit, AgentError> {
        let tx = self.conn.transaction()?;
        let step = tx
            .query_row(
                &format!(
                    "SELECT {STEP_COLUMNS} FROM steps WHERE conversation_id = ?1 AND call_id = ?2 AND kind = 'tool'"
                ),
                params![conversation_id, call_id],
                read_step,
            )
            .optional()?
            .ok_or_else(|| AgentError::not_found("no tool call with that call_id"))?;
        if step.state != "parked" {
            return Ok(ToolResultCommit::Duplicate);
        }
        let seq = append(
            &tx,
            key,
            conversation_id,
            Some(&step.turn_id),
            "tool_result",
            block,
            &serde_json::json!({"call_id": call_id, "name": step.name, "is_error": is_error, "client": true}),
        )?;
        let now = sql_now();
        tx.execute(
            "UPDATE steps SET state = 'done', entry_seq = ?2, park_token_hash = NULL, updated_at = ?3 WHERE id = ?1",
            params![step.id, seq, now],
        )?;
        tx.execute(
            "DELETE FROM park_tokens WHERE conversation_id = ?1 AND call_id = ?2",
            params![conversation_id, call_id],
        )?;
        let open: i64 = tx.query_row(
            "SELECT COUNT(*) FROM steps WHERE turn_id = ?1 AND kind = 'tool' AND state = 'parked'",
            params![step.turn_id],
            |row| row.get(0),
        )?;
        if open == 0 {
            tx.execute(
                "UPDATE turns SET state = 'running' WHERE id = ?1 AND state = 'parked'",
                params![step.turn_id],
            )?;
        }
        tx.commit()?;
        Ok(ToolResultCommit::Committed {
            turn_id: step.turn_id,
            round_complete: open == 0,
        })
    }

    /// Every entry of a conversation in sequence order, still sealed.
    pub fn entries(&self, conversation_id: &str) -> Result<Vec<Entry>, AgentError> {
        let mut statement = self.conn.prepare(
            "SELECT seq, turn_id, kind, sealed, meta FROM entries WHERE conversation_id = ?1 ORDER BY seq",
        )?;
        let rows = statement
            .query_map(params![conversation_id], |row| {
                let meta: String = row.get(4)?;
                Ok(Entry {
                    seq: row.get(0)?,
                    turn_id: row.get(1)?,
                    kind: row.get(2)?,
                    sealed: row.get(3)?,
                    meta: serde_json::from_str(&meta).unwrap_or(Value::Null),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Removes every row of a conversation and records only a tombstone (id, profile, time).
    /// `secure_delete` overwrites the freed pages and a WAL checkpoint moves them into the file.
    pub fn delete(&mut self, conversation_id: &str, profile: &str) -> Result<(), AgentError> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM park_tokens WHERE conversation_id = ?1",
            params![conversation_id],
        )?;
        tx.execute(
            "DELETE FROM steps WHERE conversation_id = ?1",
            params![conversation_id],
        )?;
        tx.execute(
            "DELETE FROM entries WHERE conversation_id = ?1",
            params![conversation_id],
        )?;
        tx.execute(
            "DELETE FROM turns WHERE conversation_id = ?1",
            params![conversation_id],
        )?;
        tx.execute(
            "DELETE FROM conversations WHERE id = ?1",
            params![conversation_id],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO tombstones(conversation_id, profile, deleted_at) VALUES (?1, ?2, ?3)",
            params![conversation_id, profile, sql_now()],
        )?;
        tx.commit()?;
        self.conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }

    /// Counts of active turns by state, for the startup log line.
    pub fn active_counts(&self) -> Result<(i64, i64), AgentError> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(SUM(state = 'running'), 0), COALESCE(SUM(state = 'parked'), 0) FROM turns",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_1_journal_migrates_with_its_rows_and_park_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATIONS[0].1).unwrap();
            conn.execute_batch(
                "PRAGMA user_version = 1;
                 INSERT INTO conversations VALUES ('c', 'p', 'h', 'f', 'm', 't');
                 INSERT INTO turns(id, conversation_id, request_id, state, created_at) VALUES ('t1', 'c', 'r', 'parked', 't');
                 INSERT INTO steps(id, conversation_id, turn_id, round, kind, call_id, name, state, park_token_hash, created_at, updated_at)
                    VALUES ('s1', 'c', 't1', 1, 'tool', 'call', 'search', 'parked', 'abc', 't', 't');",
            )
            .unwrap();
        }
        let mut journal = Journal::open(&path).unwrap();
        let version: u32 = journal
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(journal.turn("t1").unwrap().unwrap().state, "parked");
        assert_eq!(journal.park_token_hashes("c", "call").unwrap(), ["abc"]);
        assert_eq!(
            journal.conversation("c").unwrap().unwrap().max_tool_rounds,
            None
        );
        // The widened CHECK accepts the new state, and foreign keys still hold.
        journal
            .conn
            .execute(
                "UPDATE turns SET state = 'cancelled_partial' WHERE id = 't1'",
                [],
            )
            .unwrap();
        let fk: i64 = journal
            .conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        assert_eq!(fk, 1);
        assert!(journal
            .conn
            .execute("DELETE FROM turns WHERE id = 't1'", [])
            .is_err());
        journal.set_max_tool_rounds("c", 3).unwrap();
    }
}
