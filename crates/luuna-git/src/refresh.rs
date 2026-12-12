//! Re-applying a published candidate onto the default branch's newer base
//! (luuna-5d9d). A pull request that GitHub reports as conflicting after
//! another merge is refreshed by a three-way merge computed entirely in the
//! object database (`git merge-tree --write-tree`): no ref, index or file of
//! the developer's checkout changes. A clean merge yields the tree the next
//! candidate revision starts from; a conflict yields the conflicting paths.
use crate::{GitError, GitInspector};
use std::collections::BTreeSet;
use std::path::Path;

/// What re-applying a candidate onto a newer base gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reapplied {
    /// The merge is clean: the tree holding the new base with the
    /// candidate's change on top.
    Clean(String),
    /// The merge conflicts in these paths (sorted, deduplicated).
    Conflicted(Vec<String>),
}

fn object_id(value: &str) -> Result<(), GitError> {
    if (value.len() == 40 || value.len() == 64) && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(GitError::Command {
            command: "merge-tree".into(),
            detail: format!("{value:?} is not a full object id"),
        })
    }
}

impl GitInspector {
    /// The three-way merge of `onto` and `candidate` over `base` (the commit
    /// the candidate was built on), computed in the repository at `root`
    /// without touching its refs, index or files. Configured merge drivers
    /// are switched off, so no command runs: a path that needs one is
    /// reported as conflicting. Content filters are off as for inspection.
    pub async fn reapply_onto(
        &self,
        root: &Path,
        base: &str,
        onto: &str,
        candidate: &str,
    ) -> Result<Reapplied, GitError> {
        object_id(base)?;
        object_id(onto)?;
        object_id(candidate)?;
        let mut overrides = self.filter_overrides(root).await?;
        overrides.extend(self.merge_driver_overrides(root).await?);
        let merge_base = format!("--merge-base={base}");
        let output = self
            .git(
                Some(root),
                &[
                    "merge-tree",
                    "--write-tree",
                    "--name-only",
                    "--no-messages",
                    "-z",
                    &merge_base,
                    onto,
                    candidate,
                ],
                &overrides,
            )
            .await?;
        // Exit 0 is a clean merge, 1 a conflicted one; anything else failed.
        let clean = match output.status {
            Some(0) => true,
            Some(1) => false,
            _ => {
                return Err(GitError::Command {
                    command: "merge-tree".into(),
                    detail: output.stderr.trim().to_owned(),
                })
            }
        };
        let mut fields = output.stdout.split(|byte| *byte == 0);
        let tree = String::from_utf8_lossy(fields.next().unwrap_or_default())
            .trim()
            .to_owned();
        object_id(&tree)?;
        if clean {
            return Ok(Reapplied::Clean(tree));
        }
        let paths: BTreeSet<String> = fields
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .collect();
        if paths.is_empty() {
            return Err(GitError::Command {
                command: "merge-tree".into(),
                detail: "the merge conflicted but named no path".into(),
            });
        }
        Ok(Reapplied::Conflicted(paths.into_iter().collect()))
    }

    /// `merge.<driver>.driver=` for every merge driver configured for the
    /// repository at `root`: an empty driver cannot run, so Git reports the
    /// path as conflicting instead of executing a command.
    async fn merge_driver_overrides(&self, root: &Path) -> Result<Vec<String>, GitError> {
        let listed = self
            .git(
                Some(root),
                &["config", "-z", "--get-regexp", r"^merge\..+\.driver$"],
                &[],
            )
            .await?;
        // Exit status 1 means no merge driver is configured.
        if listed.status == Some(1) {
            return Ok(Vec::new());
        }
        if listed.status != Some(0) {
            return Err(GitError::Command {
                command: "config".into(),
                detail: listed.stderr,
            });
        }
        let mut keys = BTreeSet::new();
        for entry in listed.stdout.split(|byte| *byte == 0) {
            let key = entry.split(|byte| *byte == b'\n').next().unwrap_or(entry);
            if key.is_empty() {
                continue;
            }
            let key = String::from_utf8_lossy(key).into_owned();
            if key.contains('=') {
                return Err(GitError::UnsafeConfiguration(format!(
                    "merge driver {key:?} cannot be disabled because its name contains '='; remove or rename that merge.<driver> configuration"
                )));
            }
            keys.insert(key);
        }
        Ok(keys.into_iter().map(|key| format!("{key}=")).collect())
    }
}
