//! Exploration record files (ADR 0088): one private, human-readable file per
//! exploration under `project-records/<project>/explorations/`, written
//! atomically, read without following a link and listed newest first.
use luuna_storage::{
    exploration_file_path, list_exploration_files, read_exploration_file, valid_exploration_id,
    write_exploration_file, StorageError, EXPLORATION_SCHEMA_VERSION,
};
use serde_json::{json, Value};
use std::{fs, path::Path};

const A: &str = "exploration-00000000-0000-4000-8000-00000000000a";
const B: &str = "exploration-00000000-0000-4000-8000-00000000000b";

fn document(id: &str, created_at: &str) -> Value {
    json!({
        "schema_version": EXPLORATION_SCHEMA_VERSION,
        "id": id,
        "project_id": "app",
        "created_at": created_at,
        "proposals": [{"id": "check-1", "status": "open"}],
    })
}

fn folder(data: &Path) -> std::path::PathBuf {
    data.join("project-records")
        .join("app")
        .join("explorations")
}

#[test]
fn identities_are_exact() {
    assert!(valid_exploration_id(A));
    for bad in [
        "",
        "exploration-",
        "exploration-1",
        "workflow-00000000-0000-4000-8000-00000000000a",
        "exploration-00000000-0000-4000-8000-00000000000A",
        "exploration-00000000-0000-4000-8000-00000000000a/..",
        "exploration-../../x",
    ] {
        assert!(!valid_exploration_id(bad), "{bad}");
    }
    let data = tempfile::tempdir().unwrap();
    assert!(exploration_file_path(data.path(), "app", "exploration-1").is_err());
    assert!(exploration_file_path(data.path(), "../app", A).is_err());
    assert_eq!(
        exploration_file_path(data.path(), "app", A).unwrap(),
        folder(data.path()).join(format!("{A}.json"))
    );
}

#[test]
fn a_document_round_trips_and_lists_newest_first() {
    let data = tempfile::tempdir().unwrap();
    assert!(read_exploration_file(data.path(), "app", A)
        .unwrap()
        .is_none());
    assert!(list_exploration_files(data.path(), "app")
        .unwrap()
        .is_empty());
    let older = document(A, "2026-12-01T10:00:00.000Z");
    let newer = document(B, "2026-12-01T11:00:00.000Z");
    write_exploration_file(data.path(), "app", &older).unwrap();
    write_exploration_file(data.path(), "app", &newer).unwrap();
    assert_eq!(
        read_exploration_file(data.path(), "app", A).unwrap(),
        Some(older.clone())
    );
    let listed = list_exploration_files(data.path(), "app").unwrap();
    assert_eq!(listed, vec![newer.clone(), older.clone()]);
    // The file is human-readable JSON, rewritten in place.
    let mut changed = older.clone();
    changed["proposals"][0]["status"] = json!("rejected");
    write_exploration_file(data.path(), "app", &changed).unwrap();
    let text = fs::read_to_string(folder(data.path()).join(format!("{A}.json"))).unwrap();
    assert!(text.contains("\n  \"proposals\": ["), "{text}");
    assert_eq!(
        read_exploration_file(data.path(), "app", A).unwrap(),
        Some(changed)
    );
    // No temporary file is left behind, and none would ever be listed.
    fs::write(folder(data.path()).join(format!("{B}.json.tmp")), "{").unwrap();
    fs::write(folder(data.path()).join("notes.txt"), "ignored").unwrap();
    assert_eq!(list_exploration_files(data.path(), "app").unwrap().len(), 2);
    write_exploration_file(data.path(), "app", &newer).unwrap();
    assert!(!folder(data.path()).join(format!("{B}.json.tmp")).exists());
}

#[test]
fn documents_of_another_identity_are_refused() {
    let data = tempfile::tempdir().unwrap();
    for bad in [
        json!([]),
        json!({"schema_version": "other", "id": A, "project_id": "app", "created_at": "x"}),
        json!({"schema_version": EXPLORATION_SCHEMA_VERSION, "id": A, "project_id": "web", "created_at": "x"}),
        json!({"schema_version": EXPLORATION_SCHEMA_VERSION, "id": "exploration-1", "project_id": "app", "created_at": "x"}),
        json!({"schema_version": EXPLORATION_SCHEMA_VERSION, "id": A, "project_id": "app"}),
    ] {
        assert!(matches!(
            write_exploration_file(data.path(), "app", &bad),
            Err(StorageError::Invalid(_))
        ));
    }
    assert!(!data.path().join("project-records").exists());
    // A file whose content names another exploration is refused on read.
    write_exploration_file(data.path(), "app", &document(A, "t")).unwrap();
    fs::copy(
        folder(data.path()).join(format!("{A}.json")),
        folder(data.path()).join(format!("{B}.json")),
    )
    .unwrap();
    assert!(matches!(
        read_exploration_file(data.path(), "app", B),
        Err(StorageError::ProjectFile { .. })
    ));
    assert!(matches!(
        list_exploration_files(data.path(), "app"),
        Err(StorageError::ProjectFile { .. })
    ));
    fs::write(folder(data.path()).join(format!("{B}.json")), "not json").unwrap();
    assert!(matches!(
        read_exploration_file(data.path(), "app", B),
        Err(StorageError::ProjectFile { .. })
    ));
}

#[test]
fn an_oversized_file_is_refused() {
    let data = tempfile::tempdir().unwrap();
    let mut large = document(A, "t");
    large["padding"] = json!("x".repeat(8 * 1024 * 1024));
    assert!(matches!(
        write_exploration_file(data.path(), "app", &large),
        Err(StorageError::Invalid(_))
    ));
    write_exploration_file(data.path(), "app", &document(A, "t")).unwrap();
    let path = folder(data.path()).join(format!("{A}.json"));
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(8 * 1024 * 1024 + 1).unwrap();
    assert!(matches!(
        read_exploration_file(data.path(), "app", A),
        Err(StorageError::ProjectFile { .. })
    ));
}

#[cfg(unix)]
#[test]
fn files_are_private_and_links_are_never_followed() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let data = tempfile::tempdir().unwrap();
    write_exploration_file(data.path(), "app", &document(A, "t")).unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&folder(data.path())), 0o700);
    assert_eq!(mode(&folder(data.path()).join(format!("{A}.json"))), 0o600);
    // A linked file is refused on read and on listing, and never written through.
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("target.json");
    fs::write(&target, document(B, "t").to_string()).unwrap();
    symlink(&target, folder(data.path()).join(format!("{B}.json"))).unwrap();
    assert!(matches!(
        read_exploration_file(data.path(), "app", B),
        Err(StorageError::ProjectFile { .. })
    ));
    assert!(matches!(
        list_exploration_files(data.path(), "app"),
        Err(StorageError::ProjectFile { .. })
    ));
    assert!(write_exploration_file(data.path(), "app", &document(B, "t")).is_err());
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        document(B, "t").to_string()
    );
    // A linked exploration folder is refused before anything is written.
    let other = tempfile::tempdir().unwrap();
    let linked = other.path().join("project-records").join("app");
    fs::create_dir_all(&linked).unwrap();
    symlink(outside.path(), linked.join("explorations")).unwrap();
    assert!(write_exploration_file(other.path(), "app", &document(A, "t")).is_err());
    assert!(matches!(
        list_exploration_files(other.path(), "app"),
        Err(StorageError::ProjectFile { .. })
    ));
    assert!(!outside.path().join(format!("{A}.json")).exists());
}
