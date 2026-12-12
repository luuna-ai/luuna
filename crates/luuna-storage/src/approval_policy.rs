//! A project's standing approval policy (ADR 0103). Every revision is kept in
//! `approval_policies`; the current one is also written, for people to read,
//! to `<data_dir>/projects/<id>/approval-policy.json`. Only the runtime's
//! human-acknowledged PUT route calls [`Store::set_approval_policy`].
use crate::{
    now, project_files::write_private_project_file, projects::append_project_event,
    projects::get_project_in, Result, StorageError, Store,
};
use luuna_domain::{valid_policy_acknowledgement, ApprovalPolicy, ApprovalPolicyRecord};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::path::Path;

const POLICY_FILE: &str = "approval-policy.json";
const POLICY_TEMP_FILE: &str = "approval-policy.json.tmp";

pub(crate) fn latest(
    connection: &Connection,
    project_id: &str,
) -> Result<Option<ApprovalPolicyRecord>> {
    let payload: Option<String> = connection
        .query_row(
            "SELECT payload FROM approval_policies WHERE project_id=?1 ORDER BY revision DESC LIMIT 1",
            [project_id],
            |r| r.get(0),
        )
        .optional()?;
    payload
        .map(|p| serde_json::from_str(&p).map_err(Into::into))
        .transpose()
}

impl Store {
    /// The project's current policy revision, `None` when none was ever set.
    pub fn approval_policy(&self, project_id: &str) -> Result<Option<ApprovalPolicyRecord>> {
        latest(&self.connection, project_id)
    }

    /// The newest revision of the project's policy with content hash `hash`:
    /// the policy an approval names, even after a person changed or cleared
    /// it (every revision is kept).
    pub fn approval_policy_with_hash(
        &self,
        project_id: &str,
        hash: &str,
    ) -> Result<Option<ApprovalPolicyRecord>> {
        let payload: Option<String> = self
            .connection
            .query_row(
                "SELECT payload FROM approval_policies WHERE project_id=?1 AND hash=?2 ORDER BY revision DESC LIMIT 1",
                params![project_id, hash],
                |r| r.get(0),
            )
            .optional()?;
        payload
            .map(|p| serde_json::from_str(&p).map_err(Into::into))
            .transpose()
    }

    /// Record the next revision when `expected_revision` is the current one
    /// (0 when none). `policy: None` clears it. The acknowledgement must be a
    /// person's name, never an agent's or a policy's.
    pub fn set_approval_policy(
        &mut self,
        project_id: &str,
        expected_revision: u64,
        policy: Option<ApprovalPolicy>,
        acknowledged_by: &str,
    ) -> Result<ApprovalPolicyRecord> {
        if !valid_policy_acknowledgement(acknowledged_by) {
            return Err(StorageError::Invalid(
                "acknowledged_by must name the person acknowledging the policy, not an agent or a policy".into(),
            ));
        }
        let hash = match &policy {
            Some(policy) => {
                policy.validate()?;
                Some(policy.hash()?)
            }
            None => None,
        };
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        get_project_in(&tx, project_id)?
            .ok_or_else(|| StorageError::NotFound(project_id.into()))?;
        let current = latest(&tx, project_id)?.map_or(0, |r| r.revision);
        if current != expected_revision {
            return Err(StorageError::RevisionConflict {
                expected: expected_revision,
                actual: current,
            });
        }
        let record = ApprovalPolicyRecord {
            project_id: project_id.to_owned(),
            revision: current + 1,
            hash,
            policy,
            acknowledged_by: acknowledged_by.trim().to_owned(),
            updated_at: now(),
        };
        tx.execute(
            "INSERT INTO approval_policies(project_id,revision,hash,payload,created_at) VALUES (?1,?2,?3,?4,?5)",
            params![
                project_id,
                record.revision,
                record.hash,
                serde_json::to_string(&record)?,
                record.updated_at
            ],
        )?;
        append_project_event(
            &tx,
            project_id,
            "approval_policy.set",
            serde_json::json!({
                "revision": record.revision,
                "hash": record.hash,
                "acknowledged_by": record.acknowledged_by,
                "cleared": record.policy.is_none(),
            }),
        )?;
        tx.commit()?;
        self.mirror_logs(&[project_id]);
        Ok(record)
    }
}

/// Write the current revision as the project's readable policy file.
pub fn write_approval_policy_file(data_dir: &Path, record: &ApprovalPolicyRecord) -> Result<()> {
    let mut json = serde_json::to_string_pretty(record)?;
    json.push('\n');
    write_private_project_file(
        data_dir,
        &record.project_id,
        POLICY_FILE,
        POLICY_TEMP_FILE,
        json.as_bytes(),
    )
}
