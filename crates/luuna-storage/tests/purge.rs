//! Purging a project for good (ADR 0087). Private synthetic temporary
//! databases and folders only; no git, model or environment mutation.
//!
//! Fixture rows go in through a second SQLite connection, so every table of
//! the schema gets an alpha row and a beta row. A table added later fails
//! `every_table_has_an_alpha_and_a_beta_row` until this file and the purge
//! cover it.
use luuna_domain::{DirtyState, RepositoryIdentity, RepositoryObservation};
use luuna_storage::{KeptCheckout, StorageError, Store};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

/// The column that names the owner of each row: every fixture id of project
/// `p` starts with `p`.
const OWNERS: [(&str, &str); 30] = [
    ("approvals", "id"),
    ("attempts", "id"),
    ("baselines", "id"),
    ("candidate_check_results", "id"),
    ("candidate_reviews", "id"),
    ("candidates", "hash"),
    ("check_results", "id"),
    ("component_memories", "id"),
    ("component_operations", "project_id"),
    ("component_projects", "project_id"),
    ("discoveries", "id"),
    ("events", "run_id"),
    ("manifest_base_rebinds", "project_id"),
    ("manifest_revisions", "project_id"),
    ("memory_retention", "project_id"),
    ("plan_requests", "ticket_id"),
    ("plan_revisions", "id"),
    ("project_events", "project_id"),
    ("approval_policies", "project_id"),
    ("autonomy_settings", "project_id"),
    ("projects", "id"),
    ("publication_intents", "key"),
    ("publications", "run_id"),
    ("repositories", "project_id"),
    ("run_tasks", "run_id"),
    ("runs", "id"),
    ("ticket_delivery_attempts", "ticket_id"),
    ("ticket_sources", "ticket_id"),
    ("tickets", "id"),
    ("worktree_leases", "id"),
];

const BUSY: [&str; 6] = [
    "queued",
    "running",
    "exploring",
    "implementing",
    "validating",
    "reviewing",
];

/// One row of project `{p}` in every table, children after parents.
const ROWS: &str = r#"
INSERT INTO projects(id,name,revision,manifest_hash,created_at,updated_at) VALUES ('{p}','{p}',1,'h-{p}','2026-12-01T00:00:00.000Z','2026-12-01T00:00:00.000Z');
INSERT INTO manifest_revisions(project_id,revision,hash,payload,base_commits,confirmed_at) VALUES ('{p}',1,'h-{p}','{}','{}','2026-12-01T00:00:00.000Z');
INSERT INTO manifest_base_rebinds(project_id,revision,repository_id,from_commit,to_commit,recorded_at) VALUES ('{p}',1,'app','a','b','2026-12-01T00:00:00.000Z');
INSERT INTO discoveries(id,project_id,created_at,payload) VALUES ('{p}-discovery','{p}','2026-12-01T00:00:00.000Z','{}');
INSERT INTO project_events(project_id,sequence,event_id,envelope) VALUES ('{p}',1,'project:{p}:1','{"type":"orbit.executed","payload":{"id":"{p}-orbit"}}');
INSERT INTO project_events(project_id,sequence,event_id,envelope) VALUES ('{p}',2,'project:{p}:2','{"type":"project.registered","payload":{"id":"not-an-orbit"}}');
INSERT INTO plan_revisions(id,revision,hash,payload) VALUES ('{p}-plan',1,'ph-{p}','{"project_id":"{p}"}');
INSERT INTO approvals(id,plan_id,plan_revision,payload) VALUES ('{p}-approval','{p}-plan',1,'{}');
INSERT INTO runs(id,project_id,state,revision,metadata,created_at,updated_at,approval_id,plan_id,plan_revision) VALUES ('{p}-run','{p}','"completed"',1,'{}','2026-12-01T00:00:00.000Z','2026-12-01T00:00:00.000Z','{p}-approval','{p}-plan',1);
INSERT INTO events(run_id,sequence,event_id,envelope) VALUES ('{p}-run',1,'{p}-run:1','{"type":"review.started","payload":{"reviewer_session":"{p}-review-event"}}');
INSERT INTO baselines(id,project_id,repository_id,run_id,status,payload,started_at,finished_at) VALUES ('{p}-baseline','{p}','app','{p}-run','passed','{}','2026-12-01T00:00:00.000Z',NULL);
INSERT INTO check_results(id,baseline_id,recipe_id,payload) VALUES ('{p}-check','{p}-baseline','unit','{}');
INSERT INTO tickets(id,project_id,revision,idempotency_key,payload,created_at,updated_at) VALUES ('{p}-ticket','{p}',1,'key','{}','2026-12-01T00:00:00.000Z','2026-12-01T00:00:00.000Z');
INSERT INTO worktree_leases(id,run_id,project_id,repository_id,path,base_commit,state,payload,created_at,released_at) VALUES ('{p}-lease','{p}-run','{p}','app','/srv/{p}/lease','c','released','{}','2026-12-01T00:00:00.000Z',NULL);
INSERT INTO attempts(id,run_id,task_id,number,state,payload,started_at,finished_at) VALUES ('{p}-attempt','{p}-run','task',1,'"completed"','{}','2026-12-01T00:00:00.000Z',NULL);
INSERT INTO candidates(hash,run_id,id,revision,status,payload,created_at) VALUES ('{p}-hash','{p}-run','candidate',1,'reviewed','{}','2026-12-01T00:00:00.000Z');
INSERT INTO candidate_check_results(id,candidate_hash,generation,recipe_id,payload) VALUES ('{p}-candidate-check','{p}-hash',1,'unit','{}');
INSERT INTO candidate_reviews(id,candidate_hash,generation,payload) VALUES ('{p}-candidate-review','{p}-hash',1,'{"reviewer_session":"{p}-review"}');
INSERT INTO ticket_sources(ticket_id,project_id,source_id,source_revision,original_payload) VALUES ('{p}-ticket','{p}',NULL,NULL,'{}');
INSERT INTO ticket_delivery_attempts(ticket_id) VALUES ('{p}-ticket');
INSERT INTO plan_requests(ticket_id,idempotency_key,request_hash,plan_id,plan_revision,run_id,created_at) VALUES ('{p}-ticket','key','rh','{p}-plan',1,'{p}-run','2026-12-01T00:00:00.000Z');
INSERT INTO run_tasks(run_id,task_id,repository_id,state,depends_on,updated_at) VALUES ('{p}-run','task','app','completed','[]','2026-12-01T00:00:00.000Z');
INSERT INTO publications(run_id,candidate_hash,ticket_id,idempotency_key,state,payload,created_at,updated_at) VALUES ('{p}-run','{p}-hash','{p}-ticket','key','published','{}','2026-12-01T00:00:00.000Z','2026-12-01T00:00:00.000Z');
INSERT INTO publication_intents(key,run_id,candidate_hash,repository_id,step,state,payload,created_at,updated_at) VALUES ('{p}-intent','{p}-run','{p}-hash','app','push','done','{}','2026-12-01T00:00:00.000Z','2026-12-01T00:00:00.000Z');
INSERT INTO component_projects(project_id,state,updated_at) VALUES ('{p}','enabled','2026-12-01T00:00:00.000Z');
INSERT INTO component_operations(project_id,operation_key,kind,request_hash,record_id,created_at) VALUES ('{p}','key','memory.create','rh','record','2026-12-01T00:00:00.000Z');
INSERT INTO component_memories(id,project_id,scope,source_id,domain,created_at) VALUES ('{p}-memory','{p}','project','source','domain','2026-12-01T00:00:00.000Z');
INSERT INTO memory_retention(project_id,policy,updated_at) VALUES ('{p}','{}','2026-12-01T00:00:00.000Z');
INSERT INTO approval_policies(project_id,revision,hash,payload,created_at) VALUES ('{p}',1,NULL,'{}','2026-12-01T00:00:00.000Z');
INSERT INTO autonomy_settings(project_id,revision,hash,payload,created_at) VALUES ('{p}',1,NULL,'{}','2026-12-01T00:00:00.000Z');
"#;

fn observation(path: &Path) -> RepositoryObservation {
    RepositoryObservation {
        local_path: path.to_string_lossy().into_owned(),
        identity: RepositoryIdentity {
            remote: Some("https://example.invalid/app.git".into()),
            push_remote: None,
            root_commits: vec!["1".repeat(40)],
            shallow: false,
        },
        head_commit: "2".repeat(40),
        branch: Some("main".into()),
        remote_default_branch: None,
        local_branches: vec!["main".into()],
        dirty: DirtyState::default(),
        git_version: "git version 2.43.0".into(),
        observed_at: "2026-12-01T00:00:00.000Z".into(),
    }
}

/// A data folder inside a temporary directory, beside the checkouts.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let data = root.join("data");
        fs::create_dir_all(&data).unwrap();
        Self {
            _dir: dir,
            root,
            data,
        }
    }
    fn store(&self) -> Store {
        Store::open(self.data.join("luuna.sqlite3")).unwrap()
    }
    /// A second connection to the same database, for fixture rows.
    fn side(&self) -> Connection {
        let connection = Connection::open(self.data.join("luuna.sqlite3")).unwrap();
        connection.busy_timeout(Duration::from_secs(5)).unwrap();
        connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        connection
    }
    fn checkout(&self, p: &str) -> PathBuf {
        self.root.join(format!("{p}-checkout"))
    }
    /// Rows of `p` in every table, its checkout and its Luuna-owned folders.
    fn project(&self, side: &Connection, p: &str) {
        side.execute_batch(&ROWS.replace("{p}", p)).unwrap();
        let checkout = self.checkout(p);
        fs::create_dir_all(checkout.join(".git")).unwrap();
        fs::write(checkout.join("README.md"), format!("{p} checkout\n")).unwrap();
        fs::write(checkout.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        side.execute(
            "INSERT INTO repositories(project_id,id,local_path,observation,registered_at) VALUES (?1,'app',?2,?3,'2026-12-01T00:00:00.000Z')",
            rusqlite::params![
                p,
                checkout.to_string_lossy(),
                serde_json::to_string(&observation(&checkout)).unwrap()
            ],
        )
        .unwrap();
        for entry in folders(p) {
            let folder = self.data.join(&entry);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("marker"), &entry).unwrap();
        }
    }
    fn purge_folders(&self) -> Vec<PathBuf> {
        match fs::read_dir(self.data.join("backups")) {
            Ok(entries) => entries
                .map(|entry| entry.unwrap().path())
                .filter(|path| {
                    path.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("purge-")
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

/// The Luuna-owned folders of project `p` the fixture creates.
fn folders(p: &str) -> Vec<String> {
    vec![
        format!("project-records/{p}"),
        format!("projects/{p}"),
        format!("components/projects/{p}"),
        format!("sandboxes/{p}"),
        format!("worktrees/{p}-run"),
        format!("artifacts/{p}-run"),
        format!("attempts/{p}-attempt"),
        format!("reviews/{p}-review"),
        format!("orbit/{p}-orbit"),
    ]
}

/// What the runtime passes for project `p`: its folders beyond the two the
/// store always adds, and one that does not exist.
fn paths(p: &str) -> Vec<String> {
    let mut paths: Vec<String> = folders(p).into_iter().skip(2).collect();
    paths.push(format!("reviews/{p}-review-event"));
    paths
}

fn tables(connection: &Connection) -> Vec<String> {
    let mut statement = connection
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name!='schema_migrations' ORDER BY name")
        .unwrap();
    statement
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

fn owned(connection: &Connection, table: &str, p: &str) -> u64 {
    let column = OWNERS
        .iter()
        .find(|(name, _)| *name == table)
        .map(|(_, column)| *column)
        .unwrap_or_else(|| {
            panic!("table {table} is not covered by the purge tests (crates/luuna-storage/tests/purge.rs) or by the purge itself (crates/luuna-storage/src/purge.rs)")
        });
    connection
        .query_row(
            &format!("SELECT count(*) FROM {table} WHERE {column} LIKE ?1 || '%'"),
            [p],
            |r| r.get(0),
        )
        .unwrap()
}

fn counts(connection: &Connection, p: &str) -> Vec<(String, u64)> {
    tables(connection)
        .into_iter()
        .map(|table| {
            let count = owned(connection, &table, p);
            (table, count)
        })
        .collect()
}

fn triggers(connection: &Connection) -> Vec<(String, String)> {
    let mut statement = connection
        .prepare("SELECT name,sql FROM sqlite_master WHERE type='trigger' ORDER BY name")
        .unwrap();
    statement
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn every_table_has_an_alpha_and_a_beta_row() {
    let fixture = Fixture::new();
    let _store = fixture.store();
    let side = fixture.side();
    fixture.project(&side, "alpha");
    fixture.project(&side, "beta");
    let tables = tables(&side);
    assert_eq!(tables.len(), OWNERS.len(), "{tables:?}");
    for table in &tables {
        assert!(
            owned(&side, table, "alpha") >= 1,
            "alpha has no {table} row"
        );
        assert!(owned(&side, table, "beta") >= 1, "beta has no {table} row");
    }
}

#[test]
fn a_purge_deletes_every_row_of_the_project_and_nothing_else() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let side = fixture.side();
    fixture.project(&side, "alpha");
    fixture.project(&side, "beta");
    let beta = counts(&side, "beta");
    let before = triggers(&side);
    for name in [
        "immutable_plans_delete",
        "immutable_approvals_delete",
        "immutable_manifests_delete",
        "immutable_check_results_delete",
        "immutable_candidate_checks_delete",
        "immutable_candidate_reviews_delete",
    ] {
        assert!(before.iter().any(|(held, _)| held == name), "{name}");
    }

    let report = store.purge_project("alpha", &paths("alpha")).unwrap();

    for (table, count) in counts(&side, "alpha") {
        assert_eq!(count, 0, "alpha still has {count} {table} row(s)");
    }
    assert_eq!(counts(&side, "beta"), beta);
    // Every table had an alpha row, so every table is reported.
    assert_eq!(report.deleted.len(), OWNERS.len(), "{:?}", report.deleted);
    assert_eq!(report.deleted["projects"], 1);
    assert_eq!(report.deleted["project_events"], 2);
    assert!(!report.was_removed);
    // The delete-immutability triggers are back exactly as they were.
    assert_eq!(triggers(&side), before);
    let refused = side
        .execute("DELETE FROM plan_revisions WHERE id='beta-plan'", [])
        .unwrap_err();
    assert!(
        refused.to_string().contains("immutable plan revision"),
        "{refused}"
    );
    let refused = side
        .execute(
            "DELETE FROM candidate_reviews WHERE id='beta-candidate-review'",
            [],
        )
        .unwrap_err();
    assert!(
        refused.to_string().contains("immutable candidate review"),
        "{refused}"
    );
    assert!(store.get_project("beta").unwrap().is_some());
    assert!(store.get_run("beta-run").unwrap().is_some());
}

#[test]
fn a_busy_run_refuses_the_purge_with_nothing_changed() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let side = fixture.side();
    fixture.project(&side, "alpha");
    let before = counts(&side, "alpha");
    for state in BUSY {
        side.execute(
            "UPDATE runs SET state=?1 WHERE id='alpha-run'",
            [format!("\"{state}\"")],
        )
        .unwrap();
        let inventory = store.purge_inventory("alpha").unwrap().unwrap();
        assert_eq!(inventory.busy_runs, ["alpha-run"], "{state}");
        match store.purge_project("alpha", &paths("alpha")) {
            Err(StorageError::Invalid(reason)) => {
                assert!(reason.contains("alpha-run"), "{state}: {reason}")
            }
            other => panic!("{state}: {other:?}"),
        }
        assert_eq!(counts(&side, "alpha"), before, "{state}");
        for entry in folders("alpha") {
            assert!(
                fixture.data.join(&entry).join("marker").is_file(),
                "{entry}"
            );
        }
        assert!(fixture.purge_folders().is_empty(), "{state}");
    }
    side.execute(
        "UPDATE runs SET state='\"cancelled\"' WHERE id='alpha-run'",
        [],
    )
    .unwrap();
    assert!(store
        .purge_inventory("alpha")
        .unwrap()
        .unwrap()
        .busy_runs
        .is_empty());
    store.purge_project("alpha", &paths("alpha")).unwrap();
}

#[test]
fn the_folders_move_into_a_backup_with_a_snapshot_and_a_durable_event() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let side = fixture.side();
    fixture.project(&side, "alpha");
    fixture.project(&side, "beta");
    let checkout = fixture.checkout("alpha");

    let report = store.purge_project("alpha", &paths("alpha")).unwrap();

    let backups = fixture.purge_folders();
    assert_eq!(backups.len(), 1);
    let backup = &backups[0];
    assert_eq!(&report.backup, backup);
    let name = backup.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with("purge-alpha-"), "{name}");
    assert_eq!(report.moved, folders("alpha"));
    for entry in folders("alpha") {
        assert!(
            !fixture.data.join(&entry).exists(),
            "{entry} is still there"
        );
        assert_eq!(
            fs::read_to_string(backup.join("files").join(&entry).join("marker")).unwrap(),
            entry
        );
    }
    for entry in folders("beta") {
        assert_eq!(
            fs::read_to_string(fixture.data.join(&entry).join("marker")).unwrap(),
            entry
        );
    }
    // The checkout is never touched.
    assert_eq!(
        fs::read_to_string(checkout.join("README.md")).unwrap(),
        "alpha checkout\n"
    );
    assert!(checkout.join(".git").join("HEAD").is_file());
    assert_eq!(
        report.kept_checkouts,
        [KeptCheckout {
            repository_id: "app".into(),
            local_path: checkout.to_string_lossy().into_owned(),
        }]
    );
    // The snapshot holds the rows as they were before the purge.
    let snapshot = Connection::open(backup.join("luuna.sqlite3")).unwrap();
    for table in tables(&snapshot) {
        assert!(owned(&snapshot, &table, "alpha") >= 1, "{table}");
    }
    drop(snapshot);
    let manifest = read_json(&backup.join("purge.json"));
    assert_eq!(manifest["kind"], "luuna-project-purge");
    assert_eq!(manifest["schema_version"], 1);
    assert_eq!(manifest["project_id"], "alpha");
    assert_eq!(manifest["state"], "complete");
    assert_eq!(manifest["database_snapshot"], "luuna.sqlite3");
    assert_eq!(manifest["deleted"]["runs"], 1);
    assert_eq!(manifest["moves"][0]["from"], "project-records/alpha");
    assert_eq!(manifest["moves"][0]["to"], "files/project-records/alpha");
    assert_eq!(manifest["event"]["type"], "project.purged");
    // The durable event, outside the deleted project stream.
    let log = fs::read_to_string(fixture.data.join("backups").join("purges.jsonl")).unwrap();
    let lines: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["type"], "project.purged");
    assert_eq!(lines[0]["project_id"], "alpha");
    assert_eq!(lines[0]["run_id"], "purges");
    assert_eq!(lines[0]["event_id"], "purges:1");
    assert_eq!(lines[0]["payload"]["backup"], name);
    assert_eq!(lines[0], serde_json::to_value(&report.event).unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(backup), 0o700);
        assert_eq!(mode(&backup.join("purge.json")), 0o600);
        assert_eq!(
            mode(&fixture.data.join("backups").join("purges.jsonl")),
            0o600
        );
    }
    // A second purge of beta appends the next event.
    let second = store.purge_project("beta", &paths("beta")).unwrap();
    assert_eq!(second.event.event_id, "purges:2");
}

#[test]
fn an_unsafe_path_refuses_the_purge_with_nothing_changed() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let side = fixture.side();
    fixture.project(&side, "alpha");
    let before = counts(&side, "alpha");
    let absolute = fixture
        .root
        .join("elsewhere")
        .to_string_lossy()
        .into_owned();
    for bad in [
        "../alpha-checkout",
        "worktrees/../../alpha-checkout",
        absolute.as_str(),
        "secrets/alpha",
        "components/user",
        "components/user/alpha",
        "worktrees",
        "worktrees/alpha-run/1",
        "backups/alpha",
    ] {
        let mut paths = paths("alpha");
        paths.push(bad.into());
        assert!(
            matches!(
                store.purge_project("alpha", &paths),
                Err(StorageError::Invalid(_))
            ),
            "{bad}"
        );
        assert_eq!(counts(&side, "alpha"), before, "{bad}");
        for entry in folders("alpha") {
            assert!(
                fixture.data.join(&entry).join("marker").is_file(),
                "{entry}"
            );
        }
        assert!(fixture.purge_folders().is_empty(), "{bad}");
    }
    #[cfg(unix)]
    {
        // A link on the way to an entry is never followed.
        let outside = fixture.root.join("outside");
        fs::create_dir_all(outside.join("alpha-run")).unwrap();
        fs::write(outside.join("alpha-run").join("marker"), "outside").unwrap();
        fs::remove_dir_all(fixture.data.join("artifacts")).unwrap();
        std::os::unix::fs::symlink(&outside, fixture.data.join("artifacts")).unwrap();
        assert!(matches!(
            store.purge_project("alpha", &paths("alpha")),
            Err(StorageError::Invalid(_))
        ));
        assert!(outside.join("alpha-run").join("marker").is_file());
        assert_eq!(counts(&side, "alpha"), before);
        assert!(fixture.purge_folders().is_empty());
        fs::remove_file(fixture.data.join("artifacts")).unwrap();
        fs::create_dir_all(fixture.data.join("artifacts/alpha-run")).unwrap();
        fs::write(
            fixture.data.join("artifacts/alpha-run/marker"),
            "artifacts/alpha-run",
        )
        .unwrap();
        // A linked backups folder is refused too.
        let elsewhere = fixture.root.join("elsewhere-backups");
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, fixture.data.join("backups")).unwrap();
        assert!(matches!(
            store.purge_project("alpha", &paths("alpha")),
            Err(StorageError::Invalid(_))
        ));
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        assert_eq!(counts(&side, "alpha"), before);
        for entry in folders("alpha") {
            assert!(
                fixture.data.join(&entry).join("marker").is_file(),
                "{entry}"
            );
        }
    }
}

/// A folder that cannot be moved, after the rows were deleted and other
/// folders moved: the transaction rolls back and every folder moves back.
#[cfg(unix)]
#[test]
fn a_failure_before_the_commit_moves_everything_back() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let side = fixture.side();
    fixture.project(&side, "alpha");
    let before = counts(&side, "alpha");
    let triggers_before = triggers(&side);
    let locked = fixture.data.join("sandboxes");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
    // Root (or any process with CAP_DAC_OVERRIDE, as in cloud VMs) writes
    // through a 0o500 folder, so the injected failure never happens there.
    let probe = locked.join("probe");
    if fs::write(&probe, b"probe").is_ok() {
        fs::remove_file(&probe).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        eprintln!("skipping: file modes do not bind this process (for example as root), so a folder cannot be made unmovable");
        return;
    }
    let result = store.purge_project("alpha", &paths("alpha"));
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(result.is_err(), "{result:?}");
    assert_eq!(counts(&side, "alpha"), before);
    assert_eq!(triggers(&side), triggers_before);
    for entry in folders("alpha") {
        assert_eq!(
            fs::read_to_string(fixture.data.join(&entry).join("marker")).unwrap(),
            entry
        );
    }
    let backups = fixture.purge_folders();
    assert_eq!(backups.len(), 1);
    assert_eq!(
        read_json(&backups[0].join("purge.json"))["state"],
        "rolled_back"
    );
    assert!(!fixture.data.join("backups/purges.jsonl").exists());
    // The purge succeeds once it can.
    store.purge_project("alpha", &paths("alpha")).unwrap();
    assert_eq!(fixture.purge_folders().len(), 2);
}

#[test]
fn a_purged_project_stays_gone_and_its_id_and_folders_are_free() {
    let fixture = Fixture::new();
    let alpha = fixture.checkout("alpha");
    let beta = fixture.checkout("beta");
    {
        let mut store = fixture.store();
        store
            .register_project("alpha", "Alpha", &[("app".into(), observation(&alpha))])
            .unwrap();
        store
            .register_project("beta", "Beta", &[("app".into(), observation(&beta))])
            .unwrap();
        store
            .create_workflow_run("alpha-run", "alpha", json!({}))
            .unwrap();
        store
            .record_project_event("alpha", "orbit.executed", json!({"id": "alpha-orbit"}))
            .unwrap();
        assert!(fixture
            .data
            .join("project-records/alpha/project.json")
            .is_file());
        store.purge_project("alpha", &[]).unwrap();
    }
    let mut store = fixture.store();
    assert!(store.get_project("alpha").unwrap().is_none());
    assert!(store.removed_project("alpha").unwrap().is_none());
    assert!(store.purge_inventory("alpha").unwrap().is_none());
    assert!(store.get_run("alpha-run").unwrap().is_none());
    assert!(!fixture.data.join("project-records/alpha").exists());
    assert!(store.get_project("beta").unwrap().is_some());
    assert_eq!(
        store
            .registration_at_path(&alpha.to_string_lossy())
            .unwrap(),
        None
    );
    // The same id and folder register a new project, with nothing restored.
    store
        .register_project(
            "alpha",
            "Alpha again",
            &[("app".into(), observation(&alpha))],
        )
        .unwrap();
    let types: Vec<String> = store
        .project_events_after("alpha", 0)
        .unwrap()
        .into_iter()
        .map(|event| event.event_type)
        .collect();
    assert_eq!(types, ["project.registered", "repository.registered"]);
    assert!(matches!(
        store.purge_project("ghost", &[]),
        Err(StorageError::NotFound(_))
    ));
}

#[test]
fn an_interrupted_purge_is_undone_or_finished_by_the_next_open() {
    let fixture = Fixture::new();
    let alpha = fixture.checkout("alpha");
    {
        let mut store = fixture.store();
        store
            .register_project("alpha", "Alpha", &[("app".into(), observation(&alpha))])
            .unwrap();
    }
    let created_at = {
        let side = fixture.side();
        side.query_row(
            "SELECT created_at FROM projects WHERE id='alpha'",
            [],
            |r| r.get::<_, String>(0),
        )
        .unwrap()
    };
    let backups = fixture.data.join("backups");
    // Staged, the project row still present: the purge never committed, so
    // its folders move back, even the project file reconcile would re-index.
    let staged = backups.join("purge-alpha-20261201T000000000Z");
    let files = staged.join("files");
    fs::create_dir_all(files.join("worktrees").join("alpha-run")).unwrap();
    fs::write(files.join("worktrees/alpha-run/marker"), "work").unwrap();
    fs::create_dir_all(files.join("project-records")).unwrap();
    fs::rename(
        fixture.data.join("project-records/alpha"),
        files.join("project-records/alpha"),
    )
    .unwrap();
    let manifest = |state: &str, project: &str, created_at: &str| {
        json!({
            "schema_version": 1, "kind": "luuna-project-purge", "project_id": project,
            "state": state, "created_at": "2026-12-01T00:00:00.000Z", "project_created_at": created_at,
            "was_removed": false, "database_snapshot": "luuna.sqlite3",
            "moves": [
                {"from": "project-records/alpha", "to": "files/project-records/alpha"},
                {"from": "worktrees/alpha-run", "to": "files/worktrees/alpha-run"},
                {"from": "artifacts/alpha-run", "to": "files/artifacts/alpha-run"}
            ],
            "deleted": {}, "kept_checkouts": [], "event": null
        })
    };
    fs::write(
        staged.join("purge.json"),
        manifest("staged", "alpha", &created_at).to_string(),
    )
    .unwrap();
    // Staged, the project row gone: the purge committed.
    let committed = backups.join("purge-ghost-20261201T000000000Z");
    fs::create_dir_all(&committed).unwrap();
    let mut ghost = manifest("staged", "ghost", "2026-11-01T00:00:00.000Z");
    ghost["moves"] = json!([]);
    fs::write(committed.join("purge.json"), ghost.to_string()).unwrap();
    // A folder without a usable purge.json is left alone.
    let unusable = backups.join("purge-other-20261201T000000000Z");
    fs::create_dir_all(&unusable).unwrap();
    fs::write(unusable.join("purge.json"), b"not json").unwrap();

    let store = fixture.store();
    assert!(store.get_project("alpha").unwrap().is_some());
    assert!(fixture
        .data
        .join("project-records/alpha/project.json")
        .is_file());
    assert_eq!(
        fs::read_to_string(fixture.data.join("worktrees/alpha-run/marker")).unwrap(),
        "work"
    );
    assert!(!files.join("project-records/alpha").exists());
    assert_eq!(
        read_json(&staged.join("purge.json"))["state"],
        "rolled_back"
    );
    let completed = read_json(&committed.join("purge.json"));
    assert_eq!(completed["state"], "complete");
    assert_eq!(completed["event"]["type"], "project.purged");
    assert_eq!(completed["event"]["payload"]["recovered"], true);
    assert_eq!(fs::read(unusable.join("purge.json")).unwrap(), b"not json");
    let log = backups.join("purges.jsonl");
    let lines = || {
        fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(lines().len(), 1);
    assert_eq!(
        lines()[0]["payload"]["backup"],
        "purge-ghost-20261201T000000000Z"
    );
    drop(store);
    // Idempotent: a second open changes nothing and logs nothing more.
    drop(fixture.store());
    assert_eq!(lines().len(), 1);
    // A staged purge whose log line was written before the crash is
    // completed without a second line.
    fs::write(committed.join("purge.json"), ghost.to_string()).unwrap();
    drop(fixture.store());
    assert_eq!(lines().len(), 1);
    assert_eq!(
        read_json(&committed.join("purge.json"))["state"],
        "complete"
    );
    // A project registered again under a purged id is not rolled back over.
    fs::write(
        staged.join("purge.json"),
        manifest("staged", "alpha", "2026-01-01T00:00:00.000Z").to_string(),
    )
    .unwrap();
    drop(fixture.store());
    assert_eq!(read_json(&staged.join("purge.json"))["state"], "complete");
    assert_eq!(lines().len(), 2);
}

/// A crash in the middle of an append can leave the last record of
/// `purges.jsonl` without its newline. The next event, from a purge or from
/// recovery, starts a line of its own: an incomplete record is cut off, one
/// that parses is only completed, and the sequence follows the valid records.
#[test]
fn an_incomplete_last_log_record_is_repaired_before_the_next_event() {
    let fixture = Fixture::new();
    let log = fixture.data.join("backups").join("purges.jsonl");
    let append = |bytes: &[u8]| {
        let mut file = fs::OpenOptions::new().append(true).open(&log).unwrap();
        std::io::Write::write_all(&mut file, bytes).unwrap();
    };
    let records = || -> Vec<Value> {
        fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|line| {
                serde_json::from_str(line).unwrap_or_else(|error| {
                    panic!("purges.jsonl holds an invalid record {line:?}: {error}")
                })
            })
            .collect()
    };
    {
        let mut store = fixture.store();
        let side = fixture.side();
        for p in ["alpha", "beta", "gamma"] {
            fixture.project(&side, p);
        }
        store.purge_project("alpha", &paths("alpha")).unwrap();
        // Cut off in the middle of the next record.
        append(br#"{"schema_version":"0.1","event_id":"purges:2","sequ"#);
        let beta = store.purge_project("beta", &paths("beta")).unwrap();
        assert_eq!(beta.event.event_id, "purges:2");
        let logged = records();
        assert_eq!(logged.len(), 2, "{logged:?}");
        assert_eq!(logged[1], serde_json::to_value(&beta.event).unwrap());
        // A record that was written whole but lost its newline is kept, and
        // the next sequence follows the highest valid record.
        let mut whole = logged[1].clone();
        whole["event_id"] = json!("purges:7");
        whole["sequence"] = json!(7);
        whole["payload"]["backup"] = json!("purge-elsewhere-20261201T000000000Z");
        append(whole.to_string().as_bytes());
        let gamma = store.purge_project("gamma", &paths("gamma")).unwrap();
        assert_eq!(gamma.event.event_id, "purges:8");
        let logged = records();
        assert_eq!(logged.len(), 4, "{logged:?}");
        assert_eq!(logged[2], whole);
        assert_eq!(logged[3], serde_json::to_value(&gamma.event).unwrap());
    }
    // Recovery of a committed purge appends after a cut-off record too.
    append(br#"{"schema_version":"0.1","event_id":"purg"#);
    let committed = fixture
        .data
        .join("backups")
        .join("purge-ghost-20261201T000000000Z");
    fs::create_dir_all(&committed).unwrap();
    fs::write(
        committed.join("purge.json"),
        json!({
            "schema_version": 1, "kind": "luuna-project-purge", "project_id": "ghost",
            "state": "staged", "created_at": "2026-12-01T00:00:00.000Z",
            "project_created_at": "2026-11-01T00:00:00.000Z", "was_removed": false,
            "database_snapshot": "luuna.sqlite3", "moves": [], "deleted": {},
            "kept_checkouts": [], "event": null
        })
        .to_string(),
    )
    .unwrap();
    drop(fixture.store());
    let logged = records();
    assert_eq!(logged.len(), 5, "{logged:?}");
    assert_eq!(
        logged[4]["payload"]["backup"],
        "purge-ghost-20261201T000000000Z"
    );
    assert_eq!(logged[4]["event_id"], "purges:9");
    let completed = read_json(&committed.join("purge.json"));
    assert_eq!(completed["state"], "complete");
    assert_eq!(completed["event"], logged[4]);
}

#[test]
fn recovery_refuses_to_open_when_a_folder_cannot_move_back() {
    let fixture = Fixture::new();
    let alpha = fixture.checkout("alpha");
    {
        let mut store = fixture.store();
        store
            .register_project("alpha", "Alpha", &[("app".into(), observation(&alpha))])
            .unwrap();
    }
    let created_at: String = fixture
        .side()
        .query_row(
            "SELECT created_at FROM projects WHERE id='alpha'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let staged = fixture
        .data
        .join("backups")
        .join("purge-alpha-20261201T000000000Z");
    fs::create_dir_all(staged.join("files/worktrees/alpha-run")).unwrap();
    fs::create_dir_all(fixture.data.join("worktrees/alpha-run")).unwrap();
    fs::write(
        staged.join("purge.json"),
        json!({
            "schema_version": 1, "kind": "luuna-project-purge", "project_id": "alpha",
            "state": "staged", "created_at": "2026-12-01T00:00:00.000Z", "project_created_at": created_at,
            "was_removed": false, "database_snapshot": "luuna.sqlite3",
            "moves": [{"from": "worktrees/alpha-run", "to": "files/worktrees/alpha-run"}],
            "deleted": {}, "kept_checkouts": [], "event": null
        })
        .to_string(),
    )
    .unwrap();
    match Store::open(fixture.data.join("luuna.sqlite3")) {
        Err(StorageError::Invalid(reason)) => {
            assert!(
                reason.contains("purge-alpha-20261201T000000000Z"),
                "{reason}"
            );
            assert!(reason.contains("worktrees/alpha-run"), "{reason}");
        }
        Ok(_) => panic!("opened over a purge that cannot be undone"),
        Err(other) => panic!("{other:?}"),
    }
    assert_eq!(read_json(&staged.join("purge.json"))["state"], "staged");
}

#[test]
fn a_purge_needs_a_data_folder() {
    let mut store = Store::open(":memory:").unwrap();
    store
        .register_project(
            "alpha",
            "Alpha",
            &[("app".into(), observation(Path::new("/srv/alpha")))],
        )
        .unwrap();
    match store.purge_project("alpha", &[]) {
        Err(StorageError::Invalid(reason)) => assert!(reason.contains("data folder"), "{reason}"),
        other => panic!("{other:?}"),
    }
    assert!(store.get_project("alpha").unwrap().is_some());
}

#[test]
fn the_inventory_lists_what_a_purge_deletes_and_a_removed_project_purges() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let side = fixture.side();
    fixture.project(&side, "alpha");
    fixture.project(&side, "beta");
    side.execute(
        "UPDATE projects SET removed_at='2026-12-01T01:00:00.000Z' WHERE id='alpha'",
        [],
    )
    .unwrap();
    assert!(store.get_project("alpha").unwrap().is_none());
    let inventory = store.purge_inventory("alpha").unwrap().unwrap();
    assert!(inventory.was_removed);
    assert_eq!(inventory.project_id, "alpha");
    assert_eq!(inventory.runs, ["alpha-run"]);
    assert_eq!(inventory.attempts, ["alpha-attempt"]);
    assert_eq!(
        inventory.review_sessions,
        ["alpha-review", "alpha-review-event"]
    );
    assert_eq!(inventory.orbit_executions, ["alpha-orbit"]);
    assert!(inventory.busy_runs.is_empty());
    assert_eq!(inventory.repositories.len(), 1);
    assert_eq!(inventory.repositories[0].repository_id, "app");
    assert!(store.purge_inventory("gamma").unwrap().is_none());
    let report = store.purge_project("alpha", &paths("alpha")).unwrap();
    assert!(report.was_removed);
    assert_eq!(report.event.payload["was_removed"], true);
    assert!(store.purge_inventory("alpha").unwrap().is_none());
    assert!(store.purge_inventory("beta").unwrap().is_some());
}
