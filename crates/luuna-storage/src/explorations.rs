//! Exploration record files (ADR 0088):
//! `<data_dir>/project-records/<project>/explorations/<exploration_id>.json`.
//!
//! One human-readable file per exploration holds its request, the explorers'
//! outcomes, the synthesized proposals and every decision on them. The files
//! are the authority: the database keeps only the exploration's run and its
//! events, so a lost database loses no proposal (as for ADR 0057's discovery
//! files). Nothing here follows a link: every path element is checked, the
//! read opens without following a link or blocking on a FIFO, folders are
//! created one at a time and re-checked, and writes are private and atomic.
//! The runtime writes under its store lock, so writers never race on the
//! temporary file.
use crate::{project_files::existing, project_index::PROJECT_RECORDS, Result, StorageError};
use luuna_domain::{valid_project_id, Discovery};
use rusqlite::OptionalExtension;
use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// The `schema_version` every exploration file carries.
pub const EXPLORATION_SCHEMA_VERSION: &str = "luuna-exploration/1";
/// Largest exploration file accepted, read or written.
pub const MAX_EXPLORATION_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Most exploration files one listing returns, newest first.
pub const MAX_LISTED_EXPLORATIONS: usize = 200;

const FOLDER: &str = "explorations";
const ID_PREFIX: &str = "exploration-";

fn refused(path: &Path, detail: impl Into<String>) -> StorageError {
    StorageError::ProjectFile {
        path: path.display().to_string(),
        detail: detail.into(),
    }
}

/// `exploration-` followed by a lowercase hyphenated UUID.
pub fn valid_exploration_id(id: &str) -> bool {
    let Some(uuid) = id.strip_prefix(ID_PREFIX) else {
        return false;
    };
    let groups: Vec<&str> = uuid.split('-').collect();
    groups.len() == 5
        && groups.iter().map(|g| g.len()).eq([8, 4, 4, 4, 12])
        && groups.iter().all(|g| {
            g.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

fn folders(data_dir: &Path, project_id: &str) -> Result<[PathBuf; 3]> {
    if !valid_project_id(project_id) {
        return Err(StorageError::Invalid(
            "exploration project id is not valid".into(),
        ));
    }
    let records = data_dir.join(PROJECT_RECORDS);
    let project = records.join(project_id);
    let explorations = project.join(FOLDER);
    Ok([records, project, explorations])
}

/// `<data_dir>/project-records/<project>/explorations/<exploration_id>.json`,
/// for valid identities only.
pub fn exploration_file_path(
    data_dir: &Path,
    project_id: &str,
    exploration_id: &str,
) -> Result<PathBuf> {
    if !valid_exploration_id(exploration_id) {
        return Err(StorageError::Invalid("exploration id is not valid".into()));
    }
    let [_, _, explorations] = folders(data_dir, project_id)?;
    Ok(explorations.join(format!("{exploration_id}.json")))
}

/// The document's identity fields, or why it cannot be an exploration file
/// of this project.
fn identity<'a>(document: &'a Value, project_id: &str) -> std::result::Result<&'a str, String> {
    let object = document
        .as_object()
        .ok_or("the document is not a JSON object")?;
    if object.get("schema_version").and_then(Value::as_str) != Some(EXPLORATION_SCHEMA_VERSION) {
        return Err(format!(
            "schema_version is not {EXPLORATION_SCHEMA_VERSION}"
        ));
    }
    if object.get("project_id").and_then(Value::as_str) != Some(project_id) {
        return Err("the document belongs to another project".into());
    }
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| valid_exploration_id(id))
        .ok_or("the document has no valid exploration id")?;
    if object.get("created_at").and_then(Value::as_str).is_none() {
        return Err("the document has no created_at".into());
    }
    Ok(id)
}

/// Write one exploration's document: pretty JSON, private (0600 in 0700
/// folders on Unix), written to a temporary file, synced and renamed over
/// the previous file. Nothing is touched when an identity is invalid, the
/// document is too large or a link is in the way.
pub fn write_exploration_file(data_dir: &Path, project_id: &str, document: &Value) -> Result<()> {
    let id = identity(document, project_id).map_err(StorageError::Invalid)?;
    let path = exploration_file_path(data_dir, project_id, id)?;
    let mut text = serde_json::to_string_pretty(document)?;
    text.push('\n');
    if text.len() as u64 > MAX_EXPLORATION_FILE_BYTES {
        return Err(StorageError::Invalid(
            "exploration document is larger than 8 MiB".into(),
        ));
    }
    let folders = folders(data_dir, project_id)?;
    let temporary = folders[2].join(format!("{id}.json.tmp"));
    // Every check happens before anything is created or removed.
    for folder in &folders {
        existing(folder, true)
            .map_err(|_| refused(folder, "a folder is linked or not a folder"))?;
    }
    existing(&path, false).map_err(|_| refused(&path, "the file is linked or not a file"))?;
    let stale = existing(&temporary, false)
        .map_err(|_| refused(&temporary, "the temporary file is linked or not a file"))?
        .is_some();
    // One folder at a time, re-checked after creation, so a link made after
    // the check is refused rather than followed.
    for (index, folder) in folders.iter().enumerate() {
        if existing(folder, true)?.is_none() {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(false);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(folder) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        if existing(folder, true)
            .map_err(|_| refused(folder, "a folder is linked or not a folder"))?
            .is_none()
        {
            return Err(refused(folder, "the folder could not be created"));
        }
        // The exploration folder is this module's own and always private.
        #[cfg(unix)]
        if index == 2 {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
        }
        #[cfg(not(unix))]
        let _ = index;
    }
    if stale {
        fs::remove_file(&temporary)?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| -> std::io::Result<()> {
        let mut handle = options.open(&temporary)?;
        handle.write_all(text.as_bytes())?;
        handle.sync_all()?;
        drop(handle);
        fs::rename(&temporary, &path)
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error.into());
    }
    #[cfg(unix)]
    fs::File::open(&folders[2])?.sync_all()?;
    Ok(())
}

/// Read one file that exists at `path`: without following a link or
/// blocking on a FIFO, at most 8 MiB, an object of this project with the
/// expected id. `Ok(None)` when it is absent.
fn read_file(path: &Path, project_id: &str, exploration_id: &str) -> Result<Option<Value>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: open a reparse point itself.
        options.custom_flags(0x0020_0000);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(refused(
                path,
                "the file cannot be opened without following a link",
            ))
        }
    };
    let opened = file.metadata()?;
    if !opened.is_file() || crate::project_files::is_link(&opened) {
        return Err(refused(path, "the file is not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_EXPLORATION_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_EXPLORATION_FILE_BYTES {
        return Err(refused(path, "the file is larger than 8 MiB"));
    }
    let document: Value =
        serde_json::from_slice(&bytes).map_err(|_| refused(path, "the file is not JSON"))?;
    match identity(&document, project_id) {
        Ok(id) if id == exploration_id => Ok(Some(document)),
        Ok(_) => Err(refused(path, "the file names another exploration")),
        Err(detail) => Err(refused(path, detail)),
    }
}

/// One exploration's document, or `None` when no file records it.
pub fn read_exploration_file(
    data_dir: &Path,
    project_id: &str,
    exploration_id: &str,
) -> Result<Option<Value>> {
    let path = exploration_file_path(data_dir, project_id, exploration_id)?;
    for folder in folders(data_dir, project_id)? {
        match existing(&folder, true) {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(None),
            Err(_) => return Err(refused(&folder, "a folder is linked or not a folder")),
        }
    }
    match existing(&path, false) {
        Ok(Some(_)) => {}
        Ok(None) => return Ok(None),
        Err(_) => return Err(refused(&path, "the file is linked or not a file")),
    }
    read_file(&path, project_id, exploration_id)
}

/// Every exploration file of a project, newest first by `created_at` (then
/// id), at most [`MAX_LISTED_EXPLORATIONS`]: the listing clients see. Only
/// `exploration-<uuid>.json` names are read; a linked or invalid file
/// refuses the listing.
pub fn list_exploration_files(data_dir: &Path, project_id: &str) -> Result<Vec<Value>> {
    let mut documents = all_exploration_files(data_dir, project_id)?;
    documents.truncate(MAX_LISTED_EXPLORATIONS);
    Ok(documents)
}

/// Every exploration file of a project, newest first, with no bound: what
/// the runtime decides on (a replayed idempotency key, the exploration still
/// running, leftovers to remove) must see an exploration however old it is.
pub fn all_exploration_files(data_dir: &Path, project_id: &str) -> Result<Vec<Value>> {
    let folders = folders(data_dir, project_id)?;
    for folder in &folders {
        match existing(folder, true) {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(Vec::new()),
            Err(_) => return Err(refused(folder, "a folder is linked or not a folder")),
        }
    }
    let mut documents = Vec::new();
    for entry in fs::read_dir(&folders[2])? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        if !valid_exploration_id(id) {
            continue;
        }
        let path = entry.path();
        match existing(&path, false) {
            Ok(Some(_)) => {}
            Ok(None) => continue,
            Err(_) => return Err(refused(&path, "the file is linked or not a file")),
        }
        if let Some(document) = read_file(&path, project_id, id)? {
            documents.push(document);
        }
    }
    let key = |document: &Value| {
        (
            document["created_at"].as_str().unwrap_or("").to_owned(),
            document["id"].as_str().unwrap_or("").to_owned(),
        )
    };
    documents.sort_by_key(|document| std::cmp::Reverse(key(document)));
    Ok(documents)
}

impl crate::Store {
    /// One recorded discovery of the project by its id, whatever was
    /// recorded after it. An accepted exploration check is delivered as a
    /// discovery with a deterministic id, so a retry whose first delivery
    /// was recorded but whose decision was not saved finds it here even
    /// after other discoveries became the latest.
    pub fn discovery(&self, project_id: &str, id: &str) -> Result<Option<Discovery>> {
        let payload: Option<String> = self
            .connection
            .query_row(
                "SELECT payload FROM discoveries WHERE project_id=?1 AND id=?2",
                [project_id, id],
                |row| row.get(0),
            )
            .optional()?;
        payload
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .transpose()
    }
}
