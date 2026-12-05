//! The Git tab (ADR 0096): everyday Git in a registered checkout, for the
//! developer in the terminal or desktop and for an agent through `lu repos git-do`.
//!
//! Same environment as inspection: no hooks, filesystem monitor, prompts,
//! inherited `GIT_*` state or repository-selected content filters, and every
//! path is a literal pathspec. Nothing here discards work: there is no reset,
//! checkout of a path, clean or force push. Changes stay recoverable from the
//! index, the reflog or a stash.
use crate::{GitError, GitInspector, Upstream};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Duration};

/// Commits listed in the log.
const LOG_LIMIT: usize = 40;
/// Local branches listed.
const BRANCH_LIMIT: usize = 200;
/// Changed paths listed; a checkout with more says how many were left out.
const FILE_LIMIT: usize = 2000;
/// A diff past this many bytes is cut, with a note.
pub const DIFF_LIMIT: usize = 256 * 1024;
const NETWORK_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_PATHS: usize = 1000;

/// One changed path, as `git status` sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitFile {
    pub path: String,
    /// The index (staged) status letter, `.` for none, `?` for untracked.
    pub index: String,
    /// The working-tree (unstaged) status letter, `.` for none, `?` for untracked.
    pub worktree: String,
    /// `changed`, `renamed`, `untracked` or `conflicted`.
    pub kind: String,
    /// The path before a staged rename.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
}

impl GitFile {
    pub fn staged(&self) -> bool {
        self.index != "." && self.index != "?" && self.kind != "conflicted"
    }
    pub fn unstaged(&self) -> bool {
        self.worktree != "." || self.kind == "untracked"
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitCommitLine {
    pub commit: String,
    pub author: String,
    /// Relative, as Git words it (`3 hours ago`).
    pub when: String,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitBranch {
    pub name: String,
    pub current: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitStash {
    /// `stash@{n}`.
    pub reference: String,
    pub subject: String,
}

/// What the Git tab shows for one checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitPanel {
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
    /// Short HEAD commit; `None` before the first commit.
    pub head: Option<String>,
    pub upstream: Option<Upstream>,
    pub files: Vec<GitFile>,
    /// Changed paths beyond the listed ones.
    pub files_omitted: usize,
    pub branches: Vec<GitBranch>,
    pub log: Vec<GitCommitLine>,
    pub stashes: Vec<GitStash>,
    /// The operation in progress (`a merge`, `a rebase`, ...), if any.
    pub in_progress: Option<String>,
}

/// One Git action. Every one keeps the developer's work recoverable.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum GitAction {
    /// `git add` the paths, or every change when none are given.
    Stage {
        #[serde(default)]
        paths: Vec<String>,
    },
    /// Take the paths (or everything) out of the index; the working tree is untouched.
    Unstage {
        #[serde(default)]
        paths: Vec<String>,
    },
    /// Commit what is staged.
    Commit { message: String },
    /// Switch to an existing local branch; Git refuses when it would overwrite changes.
    Switch { branch: String },
    /// Create a branch at HEAD and switch to it.
    CreateBranch { branch: String },
    /// `git fetch --prune` from every remote.
    Fetch,
    /// Fast-forward only: a pull never creates a merge or rewrites history.
    Pull,
    /// Push the current branch; sets its upstream on `origin` the first time. Never forced.
    Push,
    /// Save every change, untracked files included, in a stash.
    Stash {
        #[serde(default)]
        message: Option<String>,
    },
    /// Apply and drop the newest stash; Git keeps the stash when applying conflicts.
    StashPop,
}

impl GitAction {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Stage { .. } => "stage",
            Self::Unstage { .. } => "unstage",
            Self::Commit { .. } => "commit",
            Self::Switch { .. } => "switch",
            Self::CreateBranch { .. } => "create_branch",
            Self::Fetch => "fetch",
            Self::Pull => "pull",
            Self::Push => "push",
            Self::Stash { .. } => "stash",
            Self::StashPop => "stash_pop",
        }
    }

    /// Refuses input Git could read as an option or a pattern before anything runs.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Stage { paths } | Self::Unstage { paths } => {
                if paths.len() > MAX_PATHS {
                    return Err(format!("at most {MAX_PATHS} paths at once"));
                }
                paths.iter().try_for_each(|path| valid_path(path))
            }
            Self::Commit { message } => {
                if message.trim().is_empty() {
                    Err("a commit needs a message".into())
                } else if message.len() > MAX_MESSAGE_BYTES {
                    Err(format!(
                        "a commit message is at most {MAX_MESSAGE_BYTES} bytes"
                    ))
                } else if message.contains('\0') {
                    Err("a commit message cannot hold a NUL byte".into())
                } else {
                    Ok(())
                }
            }
            Self::Switch { branch } | Self::CreateBranch { branch } => valid_branch(branch),
            Self::Stash {
                message: Some(message),
            } if message.len() > MAX_MESSAGE_BYTES => Err(format!(
                "a stash message is at most {MAX_MESSAGE_BYTES} bytes"
            )),
            _ => Ok(()),
        }
    }

    /// True for the actions that reach a remote.
    pub fn uses_network(&self) -> bool {
        matches!(self, Self::Fetch | Self::Pull | Self::Push)
    }
}

/// A path relative to the checkout root that stays inside it.
fn valid_path(path: &str) -> Result<(), String> {
    let invalid = path.is_empty()
        || path.contains('\0')
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.chars().nth(1) == Some(':')
        || path
            .split(['/', '\\'])
            .any(|part| part == ".." || part == ".git");
    if invalid {
        Err(format!(
            "{path:?} is not a path inside the checkout (relative, no .. or .git)"
        ))
    } else {
        Ok(())
    }
}

/// A branch name Git accepts that cannot be read as an option.
fn valid_branch(branch: &str) -> Result<(), String> {
    let bad = branch.is_empty()
        || branch.len() > 255
        || branch.starts_with('-')
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch.ends_with('.')
        || branch.ends_with(".lock")
        || branch.contains("..")
        || branch.contains("@{")
        || branch.contains("//")
        || branch == "@"
        || branch.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
        || branch.split('/').any(|part| part.starts_with('.'));
    if bad {
        Err(format!("{branch:?} is not a valid branch name"))
    } else {
        Ok(())
    }
}

/// Parses `git status --porcelain=v2 -z` into changed paths.
pub fn parse_panel_status(bytes: &[u8]) -> Vec<GitFile> {
    let mut files = Vec::new();
    let mut entries = bytes.split(|b| *b == 0).filter(|e| !e.is_empty());
    while let Some(entry) = entries.next() {
        let line = String::from_utf8_lossy(entry);
        let file = |xy: &str, path: &str, kind: &str, original: Option<String>| {
            let mut letters = xy.chars();
            GitFile {
                path: path.to_owned(),
                index: letters.next().unwrap_or('.').to_string(),
                worktree: letters.next().unwrap_or('.').to_string(),
                kind: kind.to_owned(),
                original,
            }
        };
        match line.as_bytes().first() {
            Some(b'1') => {
                let parts: Vec<&str> = line.splitn(9, ' ').collect();
                if parts.len() == 9 {
                    files.push(file(parts[1], parts[8], "changed", None));
                }
            }
            Some(b'2') => {
                let parts: Vec<&str> = line.splitn(10, ' ').collect();
                let original = entries
                    .next()
                    .map(|o| String::from_utf8_lossy(o).into_owned());
                if parts.len() == 10 {
                    files.push(file(parts[1], parts[9], "renamed", original));
                }
            }
            Some(b'u') => {
                let parts: Vec<&str> = line.splitn(11, ' ').collect();
                if parts.len() == 11 {
                    files.push(file(parts[1], parts[10], "conflicted", None));
                }
            }
            Some(b'?') => files.push(GitFile {
                path: line[2..].to_owned(),
                index: "?".into(),
                worktree: "?".into(),
                kind: "untracked".into(),
                original: None,
            }),
            _ => {}
        }
    }
    files
}

fn fields(text: &str, record: char) -> Vec<Vec<String>> {
    text.split(record)
        .map(|r| r.trim_matches(['\n', '\r']))
        .filter(|r| !r.is_empty())
        .map(|r| r.split('\u{1f}').map(str::to_owned).collect())
        .collect()
}

impl GitInspector {
    /// Runs one panel command with filters neutralised; paths after `--` are literal.
    async fn panel_git(
        &self,
        root: &Path,
        args: &[&str],
        overrides: &[String],
        timeout: Option<Duration>,
    ) -> Result<(Option<i32>, String, String), GitError> {
        let inspector = match timeout {
            Some(timeout) => GitInspector {
                command_timeout: timeout,
                ..self.clone()
            },
            None => self.clone(),
        };
        let mut command = inspector.command(Some(root), args, overrides);
        // Only commands given a developer's paths: Git's own internal pathspecs
        // (stash's `:/` clean, for one) need their magic.
        if args.contains(&"--") {
            command.env("GIT_LITERAL_PATHSPECS", "1");
        }
        let name = args.first().copied().unwrap_or("git");
        let output = inspector.run(command, name).await?;
        Ok((
            output.status,
            String::from_utf8_lossy(&output.stdout).into_owned(),
            output.stderr,
        ))
    }

    async fn panel_expect(
        &self,
        root: &Path,
        args: &[&str],
        overrides: &[String],
        timeout: Option<Duration>,
    ) -> Result<String, GitError> {
        let (status, stdout, stderr) = self.panel_git(root, args, overrides, timeout).await?;
        if status != Some(0) {
            return Err(GitError::Command {
                command: args.iter().take(2).copied().collect::<Vec<_>>().join(" "),
                detail: stderr.trim().to_owned(),
            });
        }
        Ok(if stdout.trim().is_empty() {
            stderr
        } else {
            stdout
        })
    }

    /// Everything the Git tab shows for one checkout. Read-only.
    pub async fn panel(&self, root: &Path) -> Result<GitPanel, GitError> {
        let overrides = self.filter_overrides(root).await?;
        let status = self
            .panel_expect(
                root,
                &[
                    "status",
                    "--porcelain=v2",
                    "-z",
                    "--untracked-files=all",
                    "--find-renames",
                ],
                &overrides,
                None,
            )
            .await?;
        let mut files = parse_panel_status(status.as_bytes());
        let files_omitted = files.len().saturating_sub(FILE_LIMIT);
        files.truncate(FILE_LIMIT);
        let branch = self
            .optional(root, &["symbolic-ref", "--quiet", "--short", "HEAD"], &[])
            .await?
            .filter(|b| !b.is_empty());
        let head = self
            .optional(
                root,
                &["rev-parse", "--short", "--verify", "--quiet", "HEAD"],
                &[],
            )
            .await?
            .filter(|h| !h.is_empty());
        let upstream = if head.is_some() {
            self.upstream(root).await.ok().flatten()
        } else {
            None
        };
        let log = if head.is_some() {
            let text = self
                .expect(
                    root,
                    &[
                        "log",
                        &format!("--max-count={LOG_LIMIT}"),
                        "--no-color",
                        "--format=%h%x1f%an%x1f%ar%x1f%s%x1e",
                    ],
                    &[],
                )
                .await?;
            fields(&text, '\u{1e}')
                .into_iter()
                .filter(|f| f.len() == 4)
                .map(|f| GitCommitLine {
                    commit: f[0].clone(),
                    author: f[1].clone(),
                    when: f[2].clone(),
                    subject: f[3].clone(),
                })
                .collect()
        } else {
            Vec::new()
        };
        let text = self
            .expect(
                root,
                &[
                    "for-each-ref",
                    &format!("--count={BRANCH_LIMIT}"),
                    "--sort=-committerdate",
                    "--format=%(refname:short)%1f%(HEAD)%1f%(upstream:short)%1e",
                    "refs/heads",
                ],
                &[],
            )
            .await?;
        let branches = fields(&text, '\u{1e}')
            .into_iter()
            .filter(|f| f.len() == 3)
            .map(|f| GitBranch {
                name: f[0].clone(),
                current: f[1] == "*",
                upstream: Some(f[2].clone()).filter(|u| !u.is_empty()),
            })
            .collect();
        let stashes = if head.is_some() {
            let text = self
                .optional(root, &["stash", "list", "--format=%gd%x1f%s%x1e"], &[])
                .await?
                .unwrap_or_default();
            fields(&text, '\u{1e}')
                .into_iter()
                .filter(|f| f.len() == 2)
                .map(|f| GitStash {
                    reference: f[0].clone(),
                    subject: f[1].clone(),
                })
                .collect()
        } else {
            Vec::new()
        };
        let in_progress = self.in_progress(root).await?.map(str::to_owned);
        Ok(GitPanel {
            branch,
            head,
            upstream,
            files,
            files_omitted,
            branches,
            log,
            stashes,
            in_progress,
        })
    }

    /// The diff of one path: staged against HEAD, or the working tree against
    /// the index (an untracked file against nothing). Cut past [`DIFF_LIMIT`].
    pub async fn panel_diff(
        &self,
        root: &Path,
        path: &str,
        staged: bool,
    ) -> Result<String, GitError> {
        valid_path(path).map_err(|detail| GitError::Command {
            command: "diff".into(),
            detail,
        })?;
        let overrides = self.filter_overrides(root).await?;
        let untracked = !staged
            && self
                .panel_git(
                    root,
                    &[
                        "ls-files",
                        "-z",
                        "--others",
                        "--exclude-standard",
                        "--",
                        path,
                    ],
                    &overrides,
                    None,
                )
                .await?
                .1
                .split('\0')
                .any(|entry| entry == path);
        let mut args = vec![
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--find-renames",
        ];
        if staged {
            args.push("--cached");
        }
        if untracked {
            args.extend(["--no-index", "--", "/dev/null", path]);
        } else {
            args.extend(["--", path]);
        }
        let (status, bytes, cut, stderr) = self.bounded_diff(root, &args, &overrides).await?;
        // `--no-index` exits 1 when the files differ, which they always do here. A
        // diff cut short was stopped on purpose, so its exit status says nothing.
        let ok = cut || status == Some(0) || (untracked && status == Some(1));
        if !ok {
            return Err(GitError::Command {
                command: "diff".into(),
                detail: stderr.trim().to_owned(),
            });
        }
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        if cut {
            text.push_str(&format!(
                "\n… diff cut at {DIFF_LIMIT} bytes; open the file in your editor for the rest\n"
            ));
        }
        Ok(text)
    }

    /// Runs a diff, keeping at most [`DIFF_LIMIT`] bytes of its output: past
    /// that the command is stopped and the preview is kept, so a huge diff
    /// still shows its start instead of failing the generic output cap.
    /// Returns (exit status, preview, whether it was cut, stderr).
    async fn bounded_diff(
        &self,
        root: &Path,
        args: &[&str],
        overrides: &[String],
    ) -> Result<(Option<i32>, Vec<u8>, bool, String), GitError> {
        use tokio::io::AsyncReadExt;
        let mut command = self.command(Some(root), args, overrides);
        command.env("GIT_LITERAL_PATHSPECS", "1");
        let mut child = command.spawn()?;
        let mut stdout = child.stdout.take().expect("stdout is piped");
        let mut stderr = child.stderr.take().expect("stderr is piped");
        let read = async {
            let mut out = Vec::new();
            (&mut stdout)
                .take(DIFF_LIMIT as u64 + 1)
                .read_to_end(&mut out)
                .await?;
            Ok::<_, std::io::Error>(out)
        };
        let mut out = match tokio::time::timeout(self.command_timeout, read).await {
            Ok(out) => out?,
            Err(_) => {
                let _ = child.kill().await;
                return Err(GitError::Timeout("diff".into()));
            }
        };
        let cut = out.len() > DIFF_LIMIT;
        if cut {
            let _ = child.kill().await;
            out.truncate(DIFF_LIMIT);
            // Never end inside a UTF-8 sequence.
            if let Err(error) = std::str::from_utf8(&out) {
                if error.error_len().is_none() {
                    out.truncate(error.valid_up_to());
                }
            }
            return Ok((None, out, true, String::new()));
        }
        let mut err = Vec::new();
        let _ = tokio::time::timeout(
            self.command_timeout,
            (&mut stderr).take(64 * 1024).read_to_end(&mut err),
        )
        .await;
        let status = match tokio::time::timeout(self.command_timeout, child.wait()).await {
            Ok(status) => status?.code(),
            Err(_) => {
                let _ = child.kill().await;
                return Err(GitError::Timeout("diff".into()));
            }
        };
        Ok((
            status,
            out,
            false,
            String::from_utf8_lossy(&err).chars().take(400).collect(),
        ))
    }

    /// Where the current branch pushes, and the push arguments: an explicit
    /// `refs/heads/<branch>:<destination>` refspec without `+`, to the tracked
    /// branch when there is one, else to the same name on `origin` (setting it as
    /// the upstream).
    async fn push_plan(&self, root: &Path) -> Result<(String, Vec<String>), GitError> {
        let refused = |detail: &str| GitError::Command {
            command: "push".into(),
            detail: detail.to_owned(),
        };
        let branch = self
            .optional(root, &["symbolic-ref", "--quiet", "--short", "HEAD"], &[])
            .await?
            .filter(|b| !b.is_empty())
            .ok_or_else(|| refused("HEAD is detached; switch to a branch before pushing"))?;
        valid_branch(&branch).map_err(|detail| refused(&detail))?;
        let remote = self
            .optional(
                root,
                &["config", "--get", &format!("branch.{branch}.remote")],
                &[],
            )
            .await?
            .filter(|v| !v.is_empty());
        let merge = self
            .optional(
                root,
                &["config", "--get", &format!("branch.{branch}.merge")],
                &[],
            )
            .await?
            .filter(|v| !v.is_empty());
        let source = format!("refs/heads/{branch}");
        let (remote, destination, set_upstream) = match (remote, merge) {
            (Some(remote), Some(merge)) if remote != "." && merge.starts_with("refs/heads/") => {
                (remote, merge, false)
            }
            _ => ("origin".to_owned(), source.clone(), true),
        };
        let remote_ok = !remote.starts_with('-')
            && remote
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !remote_ok || destination.contains(['+', ':', '*']) {
            return Err(refused(&format!(
                "the branch tracks {remote:?} {destination:?}, which Luuna does not push to; push it from your terminal"
            )));
        }
        let mut args = vec!["push".to_owned(), "--no-recurse-submodules".to_owned()];
        if set_upstream {
            args.push("--set-upstream".into());
        }
        args.push(remote.clone());
        args.push(format!("{source}:{destination}"));
        Ok((remote, args))
    }

    /// Adds the original path of every staged rename among `paths`, so unstaging
    /// a rename restores both sides instead of leaving its deletion staged.
    async fn with_rename_sources(
        &self,
        root: &Path,
        paths: &[String],
        overrides: &[String],
    ) -> Result<Vec<String>, GitError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let status = self
            .panel_expect(
                root,
                &[
                    "status",
                    "--porcelain=v2",
                    "-z",
                    "--untracked-files=no",
                    "--find-renames",
                ],
                overrides,
                None,
            )
            .await?;
        let mut out = paths.to_vec();
        for file in parse_panel_status(status.as_bytes()) {
            if let Some(original) = file.original {
                if paths.contains(&file.path) && !out.contains(&original) {
                    out.push(original);
                }
            }
        }
        Ok(out)
    }

    /// Runs one action and returns Git's own summary of what it did.
    pub async fn panel_act(&self, root: &Path, action: &GitAction) -> Result<String, GitError> {
        action.validate().map_err(|detail| GitError::Command {
            command: action.name().into(),
            detail,
        })?;
        let overrides = self.filter_overrides(root).await?;
        let network = action.uses_network().then_some(NETWORK_TIMEOUT);
        let run = |args: Vec<String>| {
            let overrides = overrides.clone();
            async move {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                self.panel_expect(root, &args, &overrides, network).await
            }
        };
        let owned = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        let with_paths = |base: &[&str], paths: &[String]| {
            let mut args = owned(base);
            args.push("--".into());
            if paths.is_empty() {
                args.push(".".into());
            } else {
                args.extend(paths.iter().cloned());
            }
            args
        };
        let has_head = self
            .optional(root, &["rev-parse", "--verify", "--quiet", "HEAD"], &[])
            .await?
            .is_some();
        let output = match action {
            GitAction::Stage { paths } => run(with_paths(&["add", "--all"], paths)).await?,
            GitAction::Unstage { paths } if has_head => {
                let paths = self.with_rename_sources(root, paths, &overrides).await?;
                run(with_paths(&["restore", "--staged"], &paths)).await?
            }
            // Before the first commit there is no HEAD to restore the index from.
            // `--force` skips the up-to-date check, so a path edited after staging
            // still leaves the index; `--cached` keeps the working file.
            GitAction::Unstage { paths } => {
                run(with_paths(
                    &["rm", "--cached", "--force", "-r", "--quiet"],
                    paths,
                ))
                .await?
            }
            GitAction::Commit { message } => {
                run(vec!["commit".into(), "--message".into(), message.clone()]).await?
            }
            GitAction::Switch { branch } => run(owned(&["switch", "--no-guess", branch])).await?,
            GitAction::CreateBranch { branch } => {
                run(owned(&["switch", "--create", branch])).await?
            }
            GitAction::Fetch => {
                run(owned(&[
                    "fetch",
                    "--all",
                    "--prune",
                    "--no-recurse-submodules",
                ]))
                .await?
            }
            GitAction::Pull => {
                run(owned(&["pull", "--ff-only", "--no-recurse-submodules"])).await?
            }
            GitAction::Push => {
                let (remote, args) = self.push_plan(root).await?;
                // An explicit, non-forced refspec: a configured `remote.<name>.push`
                // (which may carry `+`) or `mirror` never decides what is pushed.
                let mut settings = overrides.clone();
                settings.push(format!("remote.{remote}.mirror=false"));
                settings.push("push.default=nothing".into());
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                self.panel_expect(root, &args, &settings, network).await?
            }
            GitAction::Stash { message } => {
                let mut args = owned(&["stash", "push", "--include-untracked"]);
                if let Some(message) = message.as_ref().filter(|m| !m.trim().is_empty()) {
                    args.push("--message".into());
                    args.push(message.clone());
                }
                run(args).await?
            }
            GitAction::StashPop => run(owned(&["stash", "pop"])).await?,
        };
        let summary = output.trim();
        Ok(if summary.is_empty() {
            format!("{} done", action.name().replace('_', " "))
        } else {
            summary.chars().take(2000).collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_entries_become_files() {
        let mut bytes = Vec::new();
        bytes.extend(b"1 M. N... 100644 100644 100644 abc def src/a.rs\0");
        bytes.extend(b"1 .M N... 100644 100644 100644 abc def has space.txt\0");
        bytes.extend(b"2 R. N... 100644 100644 100644 abc def R100 new.rs\0old.rs\0");
        bytes.extend(b"u UU N... 100644 100644 100644 100644 a b c both.rs\0");
        bytes.extend(b"? notes.md\0");
        let files = parse_panel_status(&bytes);
        assert_eq!(files.len(), 5);
        assert_eq!(files[0].path, "src/a.rs");
        assert!(files[0].staged() && !files[0].unstaged());
        assert_eq!(files[1].path, "has space.txt");
        assert!(!files[1].staged() && files[1].unstaged());
        assert_eq!(files[2].original.as_deref(), Some("old.rs"));
        assert_eq!(files[2].kind, "renamed");
        assert_eq!(files[3].kind, "conflicted");
        assert!(!files[3].staged());
        assert_eq!(files[4].kind, "untracked");
        assert!(files[4].unstaged());
    }

    #[test]
    fn options_patterns_and_escapes_are_refused() {
        for path in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../b",
            ".git/config",
            "C:\\x",
        ] {
            assert!(valid_path(path).is_err(), "{path}");
        }
        for path in ["src/main.rs", "-n", "*.rs", "dir/file name.txt"] {
            assert!(valid_path(path).is_ok(), "{path}");
        }
        for branch in ["-f", "a..b", "a b", "x.lock", "a/", "@", "a~1", ".hidden"] {
            assert!(valid_branch(branch).is_err(), "{branch}");
        }
        for branch in ["main", "feature/git-tab", "claude/x-1"] {
            assert!(valid_branch(branch).is_ok(), "{branch}");
        }
        assert!(GitAction::Commit {
            message: " ".into()
        }
        .validate()
        .is_err());
    }
}
