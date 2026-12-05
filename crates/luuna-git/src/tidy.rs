//! Getting a developer checkout ready for a baseline (ADR 0079).
//!
//! A baseline binds to an exact commit, so changes in the checkout block it.
//! Luuna's own `.luuna/` store never counts: it holds tickets, memory and
//! prompts, not code a check reads. What is left is the developer's work, and
//! nothing here discards it: changes are saved in a named stash that
//! [`GitInspector::restore_tidy_stash`] brings back, and untracked output is
//! ignored only in the checkout's local `info/exclude`, which is never
//! committed. Hooks, filesystem monitors and content filters are neutralised
//! as for inspection, so a stash round-trip restores the exact bytes.
use crate::{parse_porcelain_v2, GitError, GitInspector, STORE_AUTHOR_EMAIL, STORE_AUTHOR_NAME};
use luuna_domain::DirtyState;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Every tidy stash's message starts with this, which is how restore finds it.
pub const TIDY_STASH_PREFIX: &str = "luuna tidy";
/// The store whose changes never block a baseline and are never stashed.
const STORE_EXCLUDE: &str = ":(exclude,top).luuna";
/// Files whose presence in the Git directory means an operation is in progress.
const IN_PROGRESS: [(&str, &str); 6] = [
    ("MERGE_HEAD", "a merge"),
    ("CHERRY_PICK_HEAD", "a cherry-pick"),
    ("REVERT_HEAD", "a revert"),
    ("BISECT_LOG", "a bisect"),
    ("rebase-merge", "a rebase"),
    ("rebase-apply", "a rebase or am"),
];

/// What stands between a checkout and a baseline.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TidyState {
    /// Changes outside `.luuna/`: these block a baseline.
    pub dirty: DirtyState,
    /// `git status --short` lines for those changes, for a preview.
    pub status: Vec<String>,
    /// Changed or untracked paths under `.luuna/`, which never block.
    pub store_changes: u64,
    /// The operation in progress (`a merge`, `a rebase`, ...), if any.
    pub in_progress: Option<&'static str>,
}

/// A stash that tidy made, newest first in [`GitInspector::tidy_stashes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TidyStash {
    /// `stash@{n}` at the time it was listed.
    pub reference: String,
    /// The stash commit, which names it stably.
    pub commit: String,
    /// Git's subject: `On <branch>: luuna tidy ...`.
    pub subject: String,
}

/// Escape one path as an anchored, literal `info/exclude` pattern.
pub fn exclude_pattern(path: &str) -> String {
    let mut out = String::from("/");
    let body = path.strip_suffix('/').unwrap_or(path);
    for c in body.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\' | '!' | '#') {
            out.push('\\');
        }
        out.push(c);
    }
    // Trailing spaces are dropped by Git unless escaped.
    let trailing = out.len() - out.trim_end_matches(' ').len();
    if trailing > 0 {
        out.truncate(out.len() - trailing);
        for _ in 0..trailing {
            out.push_str("\\ ");
        }
    }
    if path.ends_with('/') {
        out.push('/');
    }
    out
}

impl GitInspector {
    async fn tidy_expect(
        &self,
        root: &Path,
        args: &[&str],
        overrides: &[String],
    ) -> Result<Vec<u8>, GitError> {
        let output = self.git(Some(root), args, overrides).await?;
        if output.status != Some(0) {
            return Err(GitError::Command {
                command: args.iter().take(2).copied().collect::<Vec<_>>().join(" "),
                detail: output.stderr.trim().to_owned(),
            });
        }
        Ok(output.stdout)
    }

    /// The checkout's Git directory (a linked worktree has its own).
    async fn git_dir(&self, root: &Path) -> Result<PathBuf, GitError> {
        let out = self
            .tidy_expect(root, &["rev-parse", "--absolute-git-dir"], &[])
            .await?;
        Ok(PathBuf::from(String::from_utf8_lossy(&out).trim()))
    }

    /// The operation in progress in the checkout (`a merge`, `a rebase`, ...), if any.
    pub(crate) async fn in_progress(&self, root: &Path) -> Result<Option<&'static str>, GitError> {
        let git_dir = self.git_dir(root).await?;
        Ok(IN_PROGRESS
            .iter()
            .find(|(name, _)| std::fs::symlink_metadata(git_dir.join(name)).is_ok())
            .map(|(_, what)| *what))
    }

    /// Changes outside `.luuna/` only: what blocks a baseline. Read-only.
    pub async fn code_changes(&self, root: &Path) -> Result<DirtyState, GitError> {
        let overrides = self.filter_overrides(root).await?;
        let out = self
            .tidy_expect(
                root,
                &[
                    "status",
                    "--porcelain=v2",
                    "-z",
                    "--untracked-files=normal",
                    "--no-renames",
                    "--",
                    ".",
                    STORE_EXCLUDE,
                ],
                &overrides,
            )
            .await?;
        Ok(parse_porcelain_v2(&out))
    }

    /// Everything a tidy preview shows. Read-only.
    pub async fn tidy_state(&self, root: &Path) -> Result<TidyState, GitError> {
        let overrides = self.filter_overrides(root).await?;
        let dirty = self.code_changes(root).await?;
        let short = self
            .tidy_expect(
                root,
                &[
                    "status",
                    "--porcelain=v1",
                    "--untracked-files=normal",
                    "--no-renames",
                    "--",
                    ".",
                    STORE_EXCLUDE,
                ],
                &overrides,
            )
            .await?;
        let status = String::from_utf8_lossy(&short)
            .lines()
            .filter(|l| !l.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        let store = self
            .tidy_expect(
                root,
                &[
                    "status",
                    "--porcelain=v2",
                    "-z",
                    "--untracked-files=normal",
                    "--no-renames",
                    "--",
                    ":(top).luuna",
                ],
                &overrides,
            )
            .await?;
        let store = parse_porcelain_v2(&store);
        let in_progress = self.in_progress(root).await?;
        Ok(TidyState {
            dirty,
            status,
            store_changes: store.staged + store.unstaged + store.untracked + store.conflicted,
            in_progress,
        })
    }

    /// Save every change outside `.luuna/` (staged, unstaged and untracked;
    /// never Git-ignored files) in a stash named `luuna tidy <label>`, leaving
    /// the checkout at HEAD. Returns the stash commit, or `None` when there was
    /// nothing to save. The caller refuses conflicts and operations in progress
    /// first; Git refuses them too.
    pub async fn stash_for_tidy(
        &self,
        root: &Path,
        label: &str,
    ) -> Result<Option<String>, GitError> {
        let mut overrides = self.filter_overrides(root).await?;
        overrides.extend(["commit.gpgsign=false".to_owned(), "gc.auto=0".to_owned()]);
        let message = format!("{TIDY_STASH_PREFIX} {label}");
        let before = self.stash_top(root).await?;
        let args = [
            "stash",
            "push",
            "--include-untracked",
            "-m",
            message.as_str(),
            "--",
            ".",
            STORE_EXCLUDE,
        ];
        match self.tidy_expect(root, &args, &overrides).await {
            Ok(_) => {}
            // No identity is configured for this checkout: record Luuna's.
            Err(GitError::Command { detail, .. })
                if detail.contains("ident") || detail.contains("tell me who you are") =>
            {
                overrides.extend([
                    format!("user.name={STORE_AUTHOR_NAME}"),
                    format!("user.email={STORE_AUTHOR_EMAIL}"),
                ]);
                self.tidy_expect(root, &args, &overrides).await?;
            }
            Err(error) => return Err(error),
        }
        let after = self.stash_top(root).await?;
        Ok((after != before).then_some(after).flatten())
    }

    /// The newest stash commit, if any.
    async fn stash_top(&self, root: &Path) -> Result<Option<String>, GitError> {
        let output = self
            .git(
                Some(root),
                &["rev-parse", "--verify", "-q", "refs/stash"],
                &[],
            )
            .await?;
        Ok((output.status == Some(0))
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()))
    }

    /// The stashes tidy made, newest first.
    pub async fn tidy_stashes(&self, root: &Path) -> Result<Vec<TidyStash>, GitError> {
        let out = self
            .tidy_expect(
                root,
                &["stash", "list", "-z", "--format=%gd%x09%H%x09%gs"],
                &[],
            )
            .await?;
        Ok(out
            .split(|b| *b == 0)
            .filter(|e| !e.is_empty())
            .filter_map(|entry| {
                let text = String::from_utf8_lossy(entry);
                let mut parts = text.splitn(3, '\t');
                let reference = parts.next()?.trim().to_owned();
                let commit = parts.next()?.to_owned();
                let subject = parts.next()?.to_owned();
                let marked = subject.starts_with(TIDY_STASH_PREFIX)
                    || subject.contains(&format!(": {TIDY_STASH_PREFIX} "));
                marked.then_some(TidyStash {
                    reference,
                    commit,
                    subject,
                })
            })
            .collect())
    }

    /// Apply a tidy stash back onto the checkout, staged changes staged again,
    /// and drop it once applied. When Git cannot apply it (local changes in the
    /// way, a conflict), the stash is kept and the error says why.
    pub async fn restore_tidy_stash(&self, root: &Path, stash: &TidyStash) -> Result<(), GitError> {
        let overrides = self.filter_overrides(root).await?;
        // The reference may have moved since it was listed; find it by commit.
        let current = self
            .tidy_stashes(root)
            .await?
            .into_iter()
            .find(|s| s.commit == stash.commit)
            .ok_or_else(|| GitError::Command {
                command: "stash pop".into(),
                detail: format!("the stash {} is no longer in the stash list", stash.commit),
            })?;
        let indexed = self
            .tidy_expect(
                root,
                &["stash", "apply", "--index", &current.commit],
                &overrides,
            )
            .await;
        if let Err(error) = indexed {
            // A staged state that no longer applies: Git applies nothing then,
            // so the plain apply restores the files as unstaged changes.
            let index_only = matches!(&error, GitError::Command { detail, .. } if detail.contains("--index") || detail.contains("Conflicts in index"));
            if !index_only {
                return Err(error);
            }
            self.tidy_expect(root, &["stash", "apply", &current.commit], &overrides)
                .await?;
        }
        self.tidy_expect(root, &["stash", "drop", "-q", &current.reference], &[])
            .await?;
        Ok(())
    }

    /// The untracked paths outside `.luuna/`, directories collapsed (`out/`).
    pub async fn untracked_paths(&self, root: &Path) -> Result<Vec<String>, GitError> {
        let out = self
            .tidy_expect(
                root,
                &[
                    "ls-files",
                    "-z",
                    "--others",
                    "--exclude-standard",
                    "--directory",
                    "--no-empty-directory",
                    "--",
                    ".",
                    STORE_EXCLUDE,
                ],
                &[],
            )
            .await?;
        Ok(out
            .split(|b| *b == 0)
            .filter(|e| !e.is_empty())
            .map(|e| String::from_utf8_lossy(e).into_owned())
            .collect())
    }

    /// Ignore `paths` in this checkout only, by appending anchored literal
    /// patterns to the Git directory's `info/exclude` under a dated comment.
    /// Nothing is committed and no file in the work tree changes.
    pub async fn ignore_locally(
        &self,
        root: &Path,
        paths: &[String],
        label: &str,
    ) -> Result<PathBuf, GitError> {
        let out = self
            .tidy_expect(root, &["rev-parse", "--git-path", "info/exclude"], &[])
            .await?;
        let mut exclude = PathBuf::from(String::from_utf8_lossy(&out).trim());
        if exclude.is_relative() {
            exclude = root.join(exclude);
        }
        if paths.is_empty() {
            return Ok(exclude);
        }
        if let Some(parent) = exclude.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let existing = std::fs::read(&exclude).unwrap_or_default();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&exclude)?;
        let mut block = String::new();
        if !existing.is_empty() && !existing.ends_with(b"\n") {
            block.push('\n');
        }
        block.push_str(&format!(
            "# Added by lu repos tidy {label} (this checkout only, never committed)\n"
        ));
        for path in paths {
            block.push_str(&exclude_pattern(path));
            block.push('\n');
        }
        file.write_all(block.as_bytes())?;
        Ok(exclude)
    }
}

#[cfg(test)]
mod tests {
    use super::exclude_pattern;

    #[test]
    fn exclude_patterns_are_anchored_and_literal() {
        assert_eq!(exclude_pattern("out/"), "/out/");
        assert_eq!(exclude_pattern("a b.txt"), "/a b.txt");
        assert_eq!(exclude_pattern("#x[1]*?.log"), "/\\#x\\[1\\]\\*\\?.log");
        assert_eq!(exclude_pattern("!keep"), "/\\!keep");
        assert_eq!(exclude_pattern("trail  "), "/trail\\ \\ ");
        assert_eq!(exclude_pattern("dir/sub/"), "/dir/sub/");
    }
}
