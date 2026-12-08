//! A project's autonomy setting (ADR 0106 point 1). Every revision is kept in
//! `autonomy_settings`; the current one is also written, for people to read,
//! to `<data_dir>/projects/<id>/autonomy.json`. Only the runtime's
//! human-acknowledged routes write it.
use crate::{
    now, project_files::write_private_project_file, projects::append_project_event,
    projects::get_project_in, Result, StorageError, Store,
};
use luuna_domain::{valid_policy_acknowledgement, AutonomyRecord, AutonomySetting};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::path::Path;

const AUTONOMY_FILE: &str = "autonomy.json";
const AUTONOMY_TEMP_FILE: &str = "autonomy.json.tmp";

pub(crate) fn latest(connection: &Connection, project_id: &str) -> Result<Option<AutonomyRecord>> {
    let payload: Option<String> = connection
        .query_row(
            "SELECT payload FROM autonomy_settings WHERE project_id=?1 ORDER BY revision DESC LIMIT 1",
            [project_id],
            |r| r.get(0),
        )
        .optional()?;
    payload
        .map(|p| serde_json::from_str(&p).map_err(Into::into))
        .transpose()
}

/// How a revision changes the setting.
#[allow(clippy::large_enum_variant)] // one short-lived value per write
enum Change {
    /// Replace or clear it, when `expected_revision` is current.
    Set {
        expected_revision: u64,
        setting: Option<AutonomySetting>,
    },
    /// Flip `paused` on the current setting, whatever its revision.
    Pause {
        paused: bool,
        reason: Option<String>,
    },
}

impl Store {
    /// The project's current autonomy revision, `None` when none was ever set.
    pub fn autonomy(&self, project_id: &str) -> Result<Option<AutonomyRecord>> {
        latest(&self.connection, project_id)
    }

    /// Record the next revision when `expected_revision` is the current one
    /// (0 when none). `setting: None` clears it. The acknowledgement must be a
    /// person's name, never an agent's or a policy's.
    pub fn set_autonomy(
        &mut self,
        project_id: &str,
        expected_revision: u64,
        setting: Option<AutonomySetting>,
        acknowledged_by: &str,
    ) -> Result<AutonomyRecord> {
        self.change_autonomy(
            project_id,
            Change::Set {
                expected_revision,
                setting,
            },
            acknowledged_by,
        )
    }

    /// Pause or resume the current setting as a new revision, recording
    /// `autonomy.paused` or `autonomy.resumed`. Needs no expected revision;
    /// refused when no setting exists.
    pub fn pause_autonomy(
        &mut self,
        project_id: &str,
        paused: bool,
        by: &str,
        reason: Option<&str>,
    ) -> Result<AutonomyRecord> {
        self.change_autonomy(
            project_id,
            Change::Pause {
                paused,
                reason: reason
                    .map(|r| r.trim().to_owned())
                    .filter(|r| !r.is_empty()),
            },
            by,
        )
    }

    fn change_autonomy(
        &mut self,
        project_id: &str,
        change: Change,
        acknowledged_by: &str,
    ) -> Result<AutonomyRecord> {
        if !valid_policy_acknowledgement(acknowledged_by) {
            return Err(StorageError::Invalid(
                "the name must be the person changing the autonomy setting, not an agent or a policy".into(),
            ));
        }
        if let Change::Set {
            setting: Some(s), ..
        } = &change
        {
            s.validate()?;
        }
        if let Change::Pause {
            reason: Some(r), ..
        } = &change
        {
            if r.len() > 2000 || r.chars().any(|c| c.is_control() && c != '\n') {
                return Err(StorageError::Invalid(
                    "reason is too long or not text".into(),
                ));
            }
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        get_project_in(&tx, project_id)?
            .ok_or_else(|| StorageError::NotFound(project_id.into()))?;
        let previous = latest(&tx, project_id)?;
        let current = previous.as_ref().map_or(0, |r| r.revision);
        let (setting, kind, extra) = match change {
            Change::Set {
                expected_revision,
                setting,
            } => {
                if current != expected_revision {
                    return Err(StorageError::RevisionConflict {
                        expected: expected_revision,
                        actual: current,
                    });
                }
                let cleared = setting.is_none();
                (
                    setting,
                    "autonomy.set",
                    serde_json::json!({ "cleared": cleared }),
                )
            }
            Change::Pause { paused, reason } => {
                let Some(mut setting) = previous.and_then(|r| r.setting) else {
                    return Err(StorageError::Invalid(
                        "the project has no autonomy setting to pause or resume".into(),
                    ));
                };
                setting.paused = paused;
                let kind = if paused {
                    "autonomy.paused"
                } else {
                    "autonomy.resumed"
                };
                (Some(setting), kind, serde_json::json!({ "reason": reason }))
            }
        };
        let hash = setting.as_ref().map(AutonomySetting::hash).transpose()?;
        let record = AutonomyRecord {
            project_id: project_id.to_owned(),
            revision: current + 1,
            hash,
            setting,
            acknowledged_by: acknowledged_by.trim().to_owned(),
            updated_at: now(),
        };
        tx.execute(
            "INSERT INTO autonomy_settings(project_id,revision,hash,payload,created_at) VALUES (?1,?2,?3,?4,?5)",
            params![
                project_id,
                record.revision,
                record.hash,
                serde_json::to_string(&record)?,
                record.updated_at
            ],
        )?;
        let mut payload = serde_json::json!({
            "revision": record.revision,
            "hash": record.hash,
            "acknowledged_by": record.acknowledged_by,
        });
        if let (Some(map), serde_json::Value::Object(more)) = (payload.as_object_mut(), extra) {
            map.extend(more);
        }
        append_project_event(&tx, project_id, kind, payload)?;
        tx.commit()?;
        self.mirror_logs(&[project_id]);
        Ok(record)
    }
}

/// Write the current revision as the project's readable autonomy file.
pub fn write_autonomy_file(data_dir: &Path, record: &AutonomyRecord) -> Result<()> {
    let mut json = serde_json::to_string_pretty(record)?;
    json.push('\n');
    write_private_project_file(
        data_dir,
        &record.project_id,
        AUTONOMY_FILE,
        AUTONOMY_TEMP_FILE,
        json.as_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use luuna_domain::{DirtyState, RepositoryIdentity, RepositoryObservation};

    fn store() -> Store {
        let mut store = Store::open(":memory:").unwrap();
        let observation = RepositoryObservation {
            local_path: "/srv/app".into(),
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
            observed_at: "2026-10-21T00:00:00.000Z".into(),
        };
        store
            .register_project("p", "P", &[("app".into(), observation)])
            .unwrap();
        store
    }

    #[test]
    fn revisions_pause_and_resume() {
        let mut store = store();
        assert!(store.autonomy("p").unwrap().is_none());
        assert!(matches!(
            store.pause_autonomy("p", true, "Ada", None),
            Err(StorageError::Invalid(_))
        ));
        assert!(matches!(
            store.set_autonomy("p", 0, Some(AutonomySetting::default()), "agent:x"),
            Err(StorageError::Invalid(_))
        ));
        let first = store
            .set_autonomy("p", 0, Some(AutonomySetting::default()), "Ada")
            .unwrap();
        assert_eq!(first.revision, 1);
        assert!(matches!(
            store.set_autonomy("p", 0, None, "Ada"),
            Err(StorageError::RevisionConflict { actual: 1, .. })
        ));
        let paused = store
            .pause_autonomy("p", true, "Ada", Some("lunch"))
            .unwrap();
        assert_eq!(paused.revision, 2);
        assert!(paused.setting.as_ref().unwrap().paused);
        assert_ne!(paused.hash, first.hash);
        let resumed = store.pause_autonomy("p", false, "Ada", None).unwrap();
        assert_eq!(resumed.hash, first.hash);
        let kinds: Vec<String> = store
            .project_events_after("p", 0)
            .unwrap()
            .into_iter()
            .map(|e| e.event_type)
            .filter(|k| k.starts_with("autonomy."))
            .collect();
        assert_eq!(
            kinds,
            ["autonomy.set", "autonomy.paused", "autonomy.resumed"]
        );
        assert_eq!(store.autonomy("p").unwrap().unwrap().revision, 3);
    }
}
