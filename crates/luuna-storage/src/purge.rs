//! Purging a project for good (ADR 0087, amending ADR 0063).
//!
//! Removal hides a project and keeps every record. A purge deletes them: every
//! row of the project in one IMMEDIATE transaction, and the Luuna-owned folders
//! named for it, which are moved (never deleted) into a backup folder
//! `<data>/backups/purge-<id>-<timestamp>/` together with a consistent snapshot
//! of the whole database taken before any row is deleted. The folders move
//! before the commit and move back on any failure; `purge.json` in the backup
//! folder records `staged`, `complete` or `rolled_back`, so an interrupted
//! purge is finished or undone by [`recover_interrupted_purges`] at the next
//! open, decided by the database. Registered checkouts, repository-mode
//! `.luuna/` stores and anything outside the allowlisted folders are never
//! touched. A durable `project.purged` event is appended to
//! `<data>/backups/purges.jsonl`, because the project's own stream is among
//! what is deleted.
use crate::backup::{self, backups_directory, private_directory, sync_directory, unique_directory};
use crate::project_files::is_link;
use crate::project_index::PROJECT_RECORDS;
use crate::{now, state_json, RepositoryRegistration, Result, StorageError, Store};
use luuna_domain::{valid_project_id, EventEnvelope, RunState, SCHEMA_VERSION};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

const MANIFEST: &str = "purge.json";
const MANIFEST_TEMP: &str = "purge.json.tmp";
const SNAPSHOT: &str = "luuna.sqlite3";
const FILES: &str = "files";
const LOG: &str = "purges.jsonl";
const KIND: &str = "luuna-project-purge";
const STREAM: &str = "purges";
const FOLDER_PREFIX: &str = "purge-";
/// Largest `purge.json` or `purges.jsonl` read.
const MAX_READ_BYTES: u64 = 16 * 1024 * 1024;

/// The data folder's top-level folders a purge may move an entry of: one level
/// below them, an entry named for the project, one of its runs, attempts,
/// reviewer sessions or Orbit executions.
const ROOTS: [&str; 8] = [
    PROJECT_RECORDS,
    "projects",
    "worktrees",
    "artifacts",
    "attempts",
    "reviews",
    "orbit",
    "sandboxes",
];

/// The delete-immutability triggers, dropped and re-created from their exact
/// stored SQL inside the purge's transaction.
const DELETE_TRIGGERS: [&str; 6] = [
    "immutable_plans_delete",
    "immutable_approvals_delete",
    "immutable_manifests_delete",
    "immutable_check_results_delete",
    "immutable_candidate_checks_delete",
    "immutable_candidate_reviews_delete",
];

/// Every row of project `?1`, children before parents (foreign keys are on).
/// `R` is the project's runs, `C` their candidates, `T` its tickets and `P`
/// the plans whose payload names the project.
const DELETES: [(&str, &str); 30] = [
    ("publication_intents", "DELETE FROM publication_intents WHERE run_id IN (SELECT id FROM runs WHERE project_id=?1)"),
    ("publications", "DELETE FROM publications WHERE run_id IN (SELECT id FROM runs WHERE project_id=?1)"),
    ("candidate_reviews", "DELETE FROM candidate_reviews WHERE candidate_hash IN (SELECT hash FROM candidates WHERE run_id IN (SELECT id FROM runs WHERE project_id=?1))"),
    ("candidate_check_results", "DELETE FROM candidate_check_results WHERE candidate_hash IN (SELECT hash FROM candidates WHERE run_id IN (SELECT id FROM runs WHERE project_id=?1))"),
    ("candidates", "DELETE FROM candidates WHERE run_id IN (SELECT id FROM runs WHERE project_id=?1)"),
    ("run_tasks", "DELETE FROM run_tasks WHERE run_id IN (SELECT id FROM runs WHERE project_id=?1)"),
    ("attempts", "DELETE FROM attempts WHERE run_id IN (SELECT id FROM runs WHERE project_id=?1)"),
    ("worktree_leases", "DELETE FROM worktree_leases WHERE project_id=?1 OR run_id IN (SELECT id FROM runs WHERE project_id=?1)"),
    ("check_results", "DELETE FROM check_results WHERE baseline_id IN (SELECT id FROM baselines WHERE project_id=?1 OR run_id IN (SELECT id FROM runs WHERE project_id=?1))"),
    ("baselines", "DELETE FROM baselines WHERE project_id=?1 OR run_id IN (SELECT id FROM runs WHERE project_id=?1)"),
    ("plan_requests", "DELETE FROM plan_requests WHERE ticket_id IN (SELECT id FROM tickets WHERE project_id=?1) OR run_id IN (SELECT id FROM runs WHERE project_id=?1)"),
    ("events", "DELETE FROM events WHERE run_id IN (SELECT id FROM runs WHERE project_id=?1)"),
    ("runs", "DELETE FROM runs WHERE project_id=?1"),
    ("approvals", "DELETE FROM approvals WHERE plan_id IN (SELECT id FROM plan_revisions WHERE json_extract(payload,'$.project_id')=?1)"),
    ("plan_revisions", "DELETE FROM plan_revisions WHERE json_extract(payload,'$.project_id')=?1"),
    ("ticket_delivery_attempts", "DELETE FROM ticket_delivery_attempts WHERE ticket_id IN (SELECT ticket_id FROM ticket_sources WHERE project_id=?1) OR ticket_id IN (SELECT id FROM tickets WHERE project_id=?1)"),
    ("ticket_sources", "DELETE FROM ticket_sources WHERE project_id=?1 OR ticket_id IN (SELECT id FROM tickets WHERE project_id=?1)"),
    ("tickets", "DELETE FROM tickets WHERE project_id=?1"),
    ("component_operations", "DELETE FROM component_operations WHERE project_id=?1"),
    ("component_memories", "DELETE FROM component_memories WHERE project_id=?1"),
    ("component_projects", "DELETE FROM component_projects WHERE project_id=?1"),
    ("memory_retention", "DELETE FROM memory_retention WHERE project_id=?1"),
    ("discoveries", "DELETE FROM discoveries WHERE project_id=?1"),
    ("approval_policies", "DELETE FROM approval_policies WHERE project_id=?1"),
    ("autonomy_settings", "DELETE FROM autonomy_settings WHERE project_id=?1"),
    ("project_events", "DELETE FROM project_events WHERE project_id=?1"),
    ("manifest_base_rebinds", "DELETE FROM manifest_base_rebinds WHERE project_id=?1"),
    ("manifest_revisions", "DELETE FROM manifest_revisions WHERE project_id=?1"),
    ("repositories", "DELETE FROM repositories WHERE project_id=?1"),
    ("projects", "DELETE FROM projects WHERE id=?1"),
];

/// What a purge of one project would delete, read without changing anything.
#[derive(Debug, Clone, Serialize)]
pub struct PurgeInventory {
    pub project_id: String,
    /// Whether the project was removed (ADR 0063) rather than listed.
    pub was_removed: bool,
    /// Its registered checkouts, which a purge never touches.
    pub repositories: Vec<RepositoryRegistration>,
    /// Every run of the project, oldest first.
    pub runs: Vec<String>,
    /// The attempts of those runs.
    pub attempts: Vec<String>,
    /// Reviewer sessions named by the runs' reviews and events.
    pub review_sessions: Vec<String>,
    /// Orbit executions named by the project's events.
    pub orbit_executions: Vec<String>,
    /// Runs that may still be working (queued, running, exploring,
    /// implementing, validating or reviewing); a purge refuses while any is.
    pub busy_runs: Vec<String>,
}

/// A registered checkout a purge left exactly where and as it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeptCheckout {
    pub repository_id: String,
    pub local_path: String,
}

/// What a completed purge deleted and where its backup is.
#[derive(Debug, Clone, Serialize)]
pub struct PurgeReport {
    pub project_id: String,
    pub was_removed: bool,
    /// The backup folder: the database snapshot, `files/` and `purge.json`.
    pub backup: PathBuf,
    /// Rows deleted per table; tables without a deleted row are left out.
    pub deleted: BTreeMap<String, u64>,
    /// Data-folder-relative folders moved into the backup's `files/`.
    pub moved: Vec<String>,
    pub kept_checkouts: Vec<KeptCheckout>,
    /// The durable `project.purged` event appended to `backups/purges.jsonl`.
    pub event: EventEnvelope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PurgeState {
    Staged,
    Complete,
    RolledBack,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Move {
    from: String,
    to: String,
}

/// `purge.json`: the purge's own record, kept with its backup.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PurgeManifest {
    schema_version: u32,
    kind: String,
    project_id: String,
    state: PurgeState,
    created_at: String,
    /// The purged project row's `created_at`: recovery rolls back only while
    /// that same row is present, never over a project registered again since.
    project_created_at: String,
    was_removed: bool,
    database_snapshot: String,
    moves: Vec<Move>,
    deleted: BTreeMap<String, u64>,
    kept_checkouts: Vec<KeptCheckout>,
    event: Option<EventEnvelope>,
}

impl Store {
    /// What a purge of `id` would delete, or `None` when no project, listed or
    /// removed, has that id.
    pub fn purge_inventory(&self, id: &str) -> Result<Option<PurgeInventory>> {
        inventory(&self.connection, id)
    }

    /// Delete project `id`'s records for good (ADR 0087). Refused while any of
    /// its runs may be working. `paths` are further data-folder-relative
    /// folders of the project (its runs' worktrees, artifacts and so on);
    /// `project-records/<id>` and `projects/<id>` are always included. Every
    /// path is validated before anything changes. The whole database is
    /// snapshotted into the backup folder first, then the rows are deleted and
    /// the folders moved into the backup in one transaction; any failure
    /// before the commit moves them back and changes no row.
    pub fn purge_project(&mut self, id: &str, paths: &[String]) -> Result<PurgeReport> {
        let Some(data_dir) = self.data_dir.clone() else {
            return Err(StorageError::Invalid(
                "a purge needs the data folder for its backup".into(),
            ));
        };
        let database = self
            .connection
            .path()
            .and_then(|path| Path::new(path).file_name())
            .map(|name| data_dir.join(name))
            .ok_or_else(|| {
                StorageError::Invalid("a purge needs the data folder for its backup".into())
            })?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inventory = inventory(&tx, id)?.ok_or_else(|| StorageError::NotFound(id.into()))?;
        if !inventory.busy_runs.is_empty() {
            return Err(StorageError::Invalid(format!(
                "project {id} has runs that may still be working ({}); cancel them or let them finish, then purge the project",
                inventory.busy_runs.join(", ")
            )));
        }
        let project_created_at: String =
            tx.query_row("SELECT created_at FROM projects WHERE id=?1", [id], |r| {
                r.get(0)
            })?;
        // Every check happens before anything is created, moved or deleted.
        let entries = planned_entries(&data_dir, id, paths)?;
        refuse_linked_backups(&data_dir)?;
        let backups = backups_directory(&database)?;
        let folder = unique_directory(&backups, &format!("{FOLDER_PREFIX}{id}"))?;
        // A consistent snapshot of the whole database while this transaction
        // holds the write lock and has deleted nothing yet.
        if let Err(error) = backup::backup_database(&database, &folder.join(SNAPSHOT)) {
            discard(&folder);
            return Err(error);
        }
        let kept_checkouts: Vec<KeptCheckout> = inventory
            .repositories
            .iter()
            .map(|r| KeptCheckout {
                repository_id: r.repository_id.clone(),
                local_path: r.local_path.clone(),
            })
            .collect();
        let mut manifest = PurgeManifest {
            schema_version: 1,
            kind: KIND.into(),
            project_id: id.into(),
            state: PurgeState::Staged,
            created_at: now(),
            project_created_at,
            was_removed: inventory.was_removed,
            database_snapshot: SNAPSHOT.into(),
            moves: entries
                .iter()
                .map(|entry| Move {
                    from: entry.clone(),
                    to: files_entry(entry),
                })
                .collect(),
            deleted: BTreeMap::new(),
            kept_checkouts: kept_checkouts.clone(),
            event: None,
        };
        if let Err(error) = write_manifest(&folder, &manifest) {
            discard(&folder);
            return Err(error);
        }
        let mut moved: Vec<String> = Vec::new();
        let outcome = (|| -> Result<BTreeMap<String, u64>> {
            let deleted = delete_rows(&tx, id)?;
            for entry in &entries {
                move_entry(&data_dir, &folder.join(FILES), entry)?;
                moved.push(entry.clone());
            }
            Ok(deleted)
        })();
        let committed = match outcome {
            Ok(deleted) => tx.commit().map(|()| deleted).map_err(StorageError::from),
            Err(error) => {
                drop(tx);
                Err(error)
            }
        };
        let deleted = match committed {
            Ok(deleted) => deleted,
            Err(error) => {
                return Err(roll_back(&data_dir, &folder, &mut manifest, &moved, error));
            }
        };
        // Committed: the records are gone. What follows records the purge;
        // a failure is logged and finished by the next open's recovery.
        manifest.deleted = deleted.clone();
        let payload = event_payload(&folder, &manifest, false);
        let event = match log_event(&backups, &folder, &manifest, payload.clone()) {
            Ok(event) => {
                manifest.state = PurgeState::Complete;
                manifest.event = Some(event.clone());
                if let Err(error) = write_manifest(&folder, &manifest) {
                    eprintln!(
                        "luuna-storage: purge of project {id} committed and logged, but {} could not be marked complete ({error}); the next start marks it",
                        folder.join(MANIFEST).display()
                    );
                }
                event
            }
            Err(error) => {
                eprintln!(
                    "luuna-storage: purge of project {id} committed, but its event could not be logged in {} ({error}); the next start logs it",
                    backups.join(LOG).display()
                );
                purge_event(id, 0, payload)
            }
        };
        Ok(PurgeReport {
            project_id: id.into(),
            was_removed: inventory.was_removed,
            backup: folder,
            deleted,
            moved,
            kept_checkouts,
            event,
        })
    }
}

/// The inventory as `connection` sees it, which may be an open transaction.
fn inventory(connection: &Connection, id: &str) -> Result<Option<PurgeInventory>> {
    let removed: Option<bool> = connection
        .query_row(
            "SELECT removed_at IS NOT NULL FROM projects WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(was_removed) = removed else {
        return Ok(None);
    };
    let repositories = crate::projects::repositories_in(connection, id)?;
    let runs = strings(
        connection,
        "SELECT id FROM runs WHERE project_id=?1 ORDER BY created_at,id",
        id,
    )?;
    let states = [
        RunState::Queued,
        RunState::Running,
        RunState::Exploring,
        RunState::Implementing,
        RunState::Validating,
        RunState::Reviewing,
    ]
    .into_iter()
    .map(state_json)
    .collect::<Result<Vec<_>>>()?;
    let mut statement = connection.prepare(
        "SELECT id FROM runs WHERE project_id=?1 AND state IN (?2,?3,?4,?5,?6,?7) ORDER BY created_at,id",
    )?;
    let busy_runs = statement
        .query_map(
            params![id, states[0], states[1], states[2], states[3], states[4], states[5]],
            |r| r.get::<_, String>(0),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let attempts = strings(
        connection,
        "SELECT a.id FROM attempts a JOIN runs r ON r.id=a.run_id WHERE r.project_id=?1 ORDER BY a.started_at,a.id",
        id,
    )?;
    // `instr` first: only envelopes that mention a reviewer session are parsed.
    let review_sessions = strings(
        connection,
        "SELECT session FROM (
            SELECT json_extract(cr.payload,'$.reviewer_session') AS session FROM candidate_reviews cr
              JOIN candidates c ON c.hash=cr.candidate_hash JOIN runs r ON r.id=c.run_id WHERE r.project_id=?1
            UNION
            SELECT json_extract(e.envelope,'$.payload.reviewer_session') FROM events e JOIN runs r ON r.id=e.run_id
              WHERE r.project_id=?1 AND instr(e.envelope,'reviewer_session')>0)
         WHERE typeof(session)='text' ORDER BY session",
        id,
    )?;
    let orbit_executions = strings(
        connection,
        "SELECT DISTINCT json_extract(envelope,'$.payload.id') AS execution FROM project_events
         WHERE project_id=?1 AND json_extract(envelope,'$.type') LIKE 'orbit.%'
           AND typeof(json_extract(envelope,'$.payload.id'))='text' ORDER BY execution",
        id,
    )?;
    Ok(Some(PurgeInventory {
        project_id: id.into(),
        was_removed,
        repositories,
        runs,
        attempts,
        review_sessions,
        orbit_executions,
        busy_runs,
    }))
}

fn strings(connection: &Connection, sql: &str, id: &str) -> Result<Vec<String>> {
    let mut statement = connection.prepare(sql)?;
    let rows = statement
        .query_map([id], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Delete every row of the project with the delete-immutability triggers
/// dropped, then re-create them from their exact stored SQL. All of it is in
/// the caller's transaction, so a failure leaves the triggers as they were.
fn delete_rows(tx: &Transaction<'_>, id: &str) -> Result<BTreeMap<String, u64>> {
    let mut triggers = Vec::new();
    for name in DELETE_TRIGGERS {
        let sql: Option<String> = tx
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='trigger' AND name=?1",
                [name],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(sql) = sql {
            tx.execute_batch(&format!("DROP TRIGGER \"{name}\";"))?;
            triggers.push(sql);
        }
    }
    let mut deleted = BTreeMap::new();
    for (table, sql) in DELETES {
        let count = tx.execute(sql, [id])?;
        if count > 0 {
            deleted.insert(table.to_owned(), count as u64);
        }
    }
    for sql in &triggers {
        tx.execute_batch(sql)?;
    }
    Ok(deleted)
}

/// Whether `entry` is a data-folder-relative path a purge may move: `/`
/// separated normal names, one level below an allowlisted folder, or
/// `components/projects/<name>`.
fn valid_entry(entry: &str) -> bool {
    let parts: Vec<&str> = entry.split('/').collect();
    let normal = |part: &&str| {
        let mut components = Path::new(part).components();
        !part.is_empty()
            && !part.contains(['\\', '\0', ':'])
            && matches!(
                (components.next(), components.next()),
                (Some(Component::Normal(_)), None)
            )
    };
    if !parts.iter().all(normal) {
        return false;
    }
    match parts.as_slice() {
        [root, _] => ROOTS.contains(root),
        ["components", "projects", _] => true,
        _ => false,
    }
}

fn under(root: &Path, entry: &str) -> PathBuf {
    entry
        .split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

fn files_entry(entry: &str) -> String {
    format!("{FILES}/{entry}")
}

/// Whether `entry` exists under `root`. Every folder strictly between `root`
/// and the entry must be a real folder: a link on the way refuses the purge.
/// The entry itself may be anything; a link is moved as a link.
fn present(root: &Path, entry: &str) -> Result<bool> {
    let parts: Vec<&str> = entry.split('/').collect();
    let mut path = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        path.push(part);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if index + 1 < parts.len() && (is_link(&metadata) || !metadata.is_dir()) {
            return Err(StorageError::Invalid(format!(
                "{} is a link or not a folder, so a purge will not move {entry}; nothing was changed",
                path.display()
            )));
        }
    }
    Ok(true)
}

/// The project's own folders plus `paths`, validated and deduplicated; only
/// the entries that exist are returned.
fn planned_entries(data_dir: &Path, id: &str, paths: &[String]) -> Result<Vec<String>> {
    if !valid_project_id(id) {
        return Err(StorageError::Invalid("project id is not valid".into()));
    }
    let mut all = vec![format!("{PROJECT_RECORDS}/{id}"), format!("projects/{id}")];
    all.extend(paths.iter().cloned());
    for entry in &all {
        if !valid_entry(entry) {
            return Err(StorageError::Invalid(format!(
                "{entry:?} is not a folder a purge may move; nothing was changed"
            )));
        }
    }
    let mut seen = BTreeSet::new();
    let mut planned = Vec::new();
    for entry in all {
        if seen.insert(entry.clone()) && present(data_dir, &entry)? {
            planned.push(entry);
        }
    }
    Ok(planned)
}

fn refuse_linked_backups(data_dir: &Path) -> Result<()> {
    match fs::symlink_metadata(data_dir.join("backups")) {
        Ok(metadata) if is_link(&metadata) || !metadata.is_dir() => Err(StorageError::Invalid(
            "the data folder's backups is a link or not a folder, so a purge has nowhere safe for its backup; nothing was changed".into(),
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Move `<data_dir>/<entry>` to `<files>/<entry>`, creating private parents.
fn move_entry(data_dir: &Path, files: &Path, entry: &str) -> Result<()> {
    let source = under(data_dir, entry);
    let target = under(files, entry);
    if let Some(parent) = target.parent() {
        private_directory(parent, true)?;
    }
    fs::rename(&source, &target)?;
    sync_directory(&source);
    sync_directory(&target);
    Ok(())
}

/// Remove a backup folder this purge created before it moved anything.
fn discard(folder: &Path) {
    for name in [SNAPSHOT, MANIFEST, MANIFEST_TEMP] {
        let _ = fs::remove_file(folder.join(name));
    }
    let _ = fs::remove_dir(folder);
}

/// The transaction is already rolled back: move what was moved back, newest
/// first, and record `rolled_back`. The returned error names the backup
/// folder when a folder could not be moved back.
fn roll_back(
    data_dir: &Path,
    folder: &Path,
    manifest: &mut PurgeManifest,
    moved: &[String],
    error: StorageError,
) -> StorageError {
    let files = folder.join(FILES);
    let mut stranded = Vec::new();
    for entry in moved.iter().rev() {
        let source = under(&files, entry);
        let target = under(data_dir, entry);
        match fs::rename(&source, &target) {
            Ok(()) => {
                sync_directory(&source);
                sync_directory(&target);
            }
            Err(_) => stranded.push(entry.clone()),
        }
    }
    if stranded.is_empty() {
        manifest.state = PurgeState::RolledBack;
        if let Err(record) = write_manifest(folder, manifest) {
            eprintln!(
                "luuna-storage: a failed purge was rolled back, but {} could not record it ({record})",
                folder.join(MANIFEST).display()
            );
        }
        return error;
    }
    StorageError::Io(std::io::Error::other(format!(
        "the purge failed ({error}), its database changes were rolled back, but {} could not be moved back; they are in {}, and the next start moves them back",
        stranded.join(", "),
        folder.join(FILES).display()
    )))
}

fn write_manifest(folder: &Path, manifest: &PurgeManifest) -> Result<()> {
    let path = folder.join(MANIFEST);
    let temporary = folder.join(MANIFEST_TEMP);
    match fs::symlink_metadata(&temporary) {
        Ok(_) => fs::remove_file(&temporary)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let mut bytes = serde_json::to_vec_pretty(manifest)?;
    bytes.push(b'\n');
    let result = (|| -> std::io::Result<()> {
        let mut file = backup::create_private_file(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, &path)
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error.into());
    }
    sync_directory(&path);
    Ok(())
}

/// `Ok(None)` when the folder holds no `purge.json` this build can use.
fn read_manifest(folder: &Path) -> Result<Option<PurgeManifest>> {
    let path = folder.join(MANIFEST);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if is_link(&metadata) || !metadata.is_file() => return Ok(None),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let bytes = read_bounded(&path)?;
    let Ok(manifest) = serde_json::from_slice::<PurgeManifest>(&bytes) else {
        return Ok(None);
    };
    if manifest.schema_version != 1
        || manifest.kind != KIND
        || !valid_project_id(&manifest.project_id)
        || manifest.moves.iter().any(|m| !valid_entry(&m.from))
    {
        return Ok(None);
    }
    Ok(Some(manifest))
}

fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_READ_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_READ_BYTES {
        return Err(StorageError::Invalid(format!(
            "{} is larger than 16 MiB",
            path.display()
        )));
    }
    Ok(bytes)
}

fn event_payload(folder: &Path, manifest: &PurgeManifest, recovered: bool) -> Value {
    let mut payload = json!({
        "backup": folder_name(folder),
        "was_removed": manifest.was_removed,
        "deleted": manifest.deleted,
        "moved": manifest.moves.iter().map(|m| m.from.clone()).collect::<Vec<_>>(),
        "kept_checkouts": manifest.kept_checkouts,
    });
    if recovered {
        payload["recovered"] = json!(true);
    }
    payload
}

fn folder_name(folder: &Path) -> String {
    folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The valid records of `purges.jsonl`; an absent file has none. A crash
/// during an append can leave a last record without its newline. Before
/// anything is appended after it, that record is repaired: one that parses is
/// completed with its newline, anything else is cut off (the purge it belonged
/// to is still `staged`, so recovery logs it again). A complete line that does
/// not parse is left as it is and is not a record.
fn log_records(backups: &Path) -> Result<Vec<EventEnvelope>> {
    let path = backups.join(LOG);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if is_link(&metadata) || !metadata.is_file() => {
            return Err(StorageError::Invalid(format!(
                "{} is a link or not a file",
                path.display()
            )))
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    }
    let mut bytes = read_bounded(&path)?;
    let complete = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |newline| newline + 1);
    if complete < bytes.len() {
        if serde_json::from_slice::<EventEnvelope>(&bytes[complete..]).is_ok() {
            let mut file = open_log(&path, false)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            bytes.push(b'\n');
        } else {
            let mut options = fs::OpenOptions::new();
            options.write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW);
            }
            let file = options.open(&path)?;
            file.set_len(complete as u64)?;
            file.sync_all()?;
            bytes.truncate(complete);
        }
    }
    Ok(String::from_utf8_lossy(&bytes)
        .lines()
        .filter_map(|line| serde_json::from_str::<EventEnvelope>(line).ok())
        .collect())
}

/// `purges.jsonl` opened for appending, never through a link.
fn open_log(path: &Path, create: bool) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.append(true).create(create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn append_log(backups: &Path, event: &EventEnvelope) -> Result<()> {
    let path = backups.join(LOG);
    let mut file = open_log(&path, true)?;
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    file.write_all(&line)?;
    file.sync_all()?;
    sync_directory(&path);
    Ok(())
}

/// One `project.purged` envelope of the `purges` stream.
fn purge_event(project_id: &str, sequence: u64, payload: Value) -> EventEnvelope {
    EventEnvelope {
        schema_version: SCHEMA_VERSION.into(),
        event_id: format!("{STREAM}:{sequence}"),
        sequence,
        timestamp: now(),
        project_id: project_id.into(),
        run_id: STREAM.into(),
        event_type: "project.purged".into(),
        payload,
    }
}

/// Append the purge's event to `purges.jsonl` unless a record already names
/// this backup folder, and return the logged event. The log is written before
/// `purge.json` is marked complete, so a crash in between is completed by
/// recovery without a duplicate line. The event's sequence follows the
/// highest of the valid records.
fn log_event(
    backups: &Path,
    folder: &Path,
    manifest: &PurgeManifest,
    payload: Value,
) -> Result<EventEnvelope> {
    let records = log_records(backups)?;
    let name = folder_name(folder);
    if let Some(event) = records
        .iter()
        .find(|event| event.payload["backup"] == name.as_str())
    {
        return Ok(event.clone());
    }
    let sequence = records
        .iter()
        .map(|event| event.sequence)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let event = purge_event(&manifest.project_id, sequence, payload);
    append_log(backups, &event)?;
    Ok(event)
}

/// Record a committed purge: its logged event, then `purge.json` complete.
fn finish(
    backups: &Path,
    folder: &Path,
    manifest: &mut PurgeManifest,
    payload: Value,
) -> Result<EventEnvelope> {
    let event = log_event(backups, folder, manifest, payload)?;
    manifest.state = PurgeState::Complete;
    manifest.event = Some(event.clone());
    write_manifest(folder, manifest)?;
    Ok(event)
}

/// Finish or undo every purge a crash left `staged`, before project files are
/// reconciled (a left-behind `project.json` would otherwise be indexed again).
/// The database decides: while the purged project's row is still present the
/// purge never committed, so its folders move back and it is `rolled_back`;
/// once the row is gone it is `complete`. A backup folder without a usable
/// `purge.json` is left as it is and logged. A folder that cannot be moved
/// back refuses the open, naming the backup folder.
pub(crate) fn recover_interrupted_purges(connection: &Connection, data_dir: &Path) -> Result<()> {
    let backups = data_dir.join("backups");
    match fs::symlink_metadata(&backups) {
        Ok(metadata) if is_link(&metadata) || !metadata.is_dir() => return Ok(()),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    let mut folders = Vec::new();
    for entry in fs::read_dir(&backups)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(FOLDER_PREFIX) {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path())?;
        if is_link(&metadata) || !metadata.is_dir() {
            continue;
        }
        folders.push(entry.path());
    }
    folders.sort();
    for folder in folders {
        let manifest = match read_manifest(&folder) {
            Ok(Some(manifest)) => manifest,
            Ok(None) | Err(_) => {
                eprintln!(
                    "luuna-storage: purge backup {} has no usable {MANIFEST}; it is left as it is",
                    folder.display()
                );
                continue;
            }
        };
        if manifest.state != PurgeState::Staged {
            continue;
        }
        let present: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1 AND created_at=?2)",
            params![manifest.project_id, manifest.project_created_at],
            |r| r.get(0),
        )?;
        let mut manifest = manifest;
        if present {
            move_back(data_dir, &folder, &manifest)?;
            manifest.state = PurgeState::RolledBack;
            write_manifest(&folder, &manifest)?;
        } else {
            let payload = event_payload(&folder, &manifest, true);
            finish(&backups, &folder, &mut manifest, payload)?;
        }
    }
    Ok(())
}

/// Move each recorded folder back from `files/`, newest first. A folder that
/// was never moved is skipped; one whose place is taken refuses.
fn move_back(data_dir: &Path, folder: &Path, manifest: &PurgeManifest) -> Result<()> {
    let files = folder.join(FILES);
    let refused = |entry: &str, why: String| {
        StorageError::Invalid(format!(
            "an interrupted purge in {} could not move {entry} back to the data folder ({why}); move it back by hand or move the other one aside, then start again",
            folder.display()
        ))
    };
    for movement in manifest.moves.iter().rev() {
        let entry = movement.from.as_str();
        if !present(&files, entry).map_err(|error| refused(entry, error.to_string()))? {
            continue;
        }
        if present(data_dir, entry).map_err(|error| refused(entry, error.to_string()))? {
            return Err(refused(entry, "its place is taken".into()));
        }
        let target = under(data_dir, entry);
        if let Some(parent) = target.parent() {
            private_directory(parent, true).map_err(|error| refused(entry, error.to_string()))?;
        }
        let source = under(&files, entry);
        fs::rename(&source, &target).map_err(|error| refused(entry, error.to_string()))?;
        sync_directory(&source);
        sync_directory(&target);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_allowlisted_single_names_are_entries() {
        for good in [
            "project-records/alpha",
            "projects/alpha",
            "worktrees/run-1",
            "artifacts/run-1",
            "attempts/attempt-1",
            "reviews/review-1",
            "orbit/9f1c",
            "sandboxes/alpha",
            "components/projects/alpha",
        ] {
            assert!(valid_entry(good), "{good}");
        }
        for bad in [
            "",
            "/worktrees/run",
            "worktrees",
            "worktrees/",
            "worktrees/run/1",
            "worktrees/..",
            "worktrees/.",
            "../worktrees/run",
            "worktrees//run",
            "worktrees/a\\b",
            "worktrees/c:",
            "worktrees/a\0b",
            "components/user",
            "components/user/alpha",
            "components/projects",
            "components/projects/alpha/x",
            "scaffolds/alpha",
            "backups/alpha",
            "secrets/alpha",
        ] {
            assert!(!valid_entry(bad), "{bad:?}");
        }
    }
}
