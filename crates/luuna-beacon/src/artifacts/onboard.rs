//! `onboard` (`cli.go:1339-1399`): the Luuna section (ADR 0086) in the project's agent
//! instructions files, the ones rule R86 picks.
//!
//! It never runs the legacy move (GD70). Go discards the error of reading
//! the target and then writes the snippet over the whole file; the library
//! refuses to do that in Apply mode (RD55).

use super::ArtifactsError;
use crate::paths;
use crate::{Beacon, BeaconError};
use std::fs;
use std::io;
use std::path::PathBuf;

/// The Luuna section, its markers and rule R86, shared with Missions, Atlas and the terminal
/// client (ADR 0086).
#[path = "../../../luuna-missions/src/agent_onboarding.rs"]
#[allow(
    dead_code,
    reason = "the file is shared with Missions, Atlas and the terminal client (ADR 0086); Beacon uses part of it"
)]
mod section;

/// The block `onboard` writes: the one Luuna section every component writes (ADR 0086).
pub const ONBOARD_SNIPPET: &str = section::SECTION;

/// What `onboard` does: `--stdout` is [`OnboardMode::Stdout`], `--check` is
/// [`OnboardMode::Check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardMode {
    Apply,
    Check,
    Stdout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardStatus {
    Missing,
    Outdated,
    Current,
}

impl OnboardStatus {
    /// The word Go prints.
    pub fn as_str(self) -> &'static str {
        match self {
            OnboardStatus::Missing => "missing",
            OnboardStatus::Outdated => "outdated",
            OnboardStatus::Current => "current",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardAction {
    Created,
    Appended,
    Updated,
    Unchanged,
}

impl OnboardAction {
    /// The word Go prints.
    pub fn as_str(self) -> &'static str {
        match self {
            OnboardAction::Created => "created",
            OnboardAction::Appended => "appended",
            OnboardAction::Updated => "updated",
            OnboardAction::Unchanged => "unchanged",
        }
    }
}

/// The result of `onboard`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Onboarded {
    Snippet(String),
    Checked {
        file: PathBuf,
        status: OnboardStatus,
    },
    Applied {
        file: PathBuf,
        action: OnboardAction,
    },
}

impl Beacon {
    /// Go's `onboard`, on the files rule R86 picks; the result names the first of them.
    pub fn onboard(&self, mode: OnboardMode) -> Result<Onboarded, BeaconError> {
        if mode == OnboardMode::Stdout {
            return Ok(Onboarded::Snippet(ONBOARD_SNIPPET.to_owned()));
        }
        let root = self.project_root();
        // `os.Stat` follows symbolic links, as `fs::metadata` does.
        let targets = section::targets(root, &|path| fs::metadata(path).is_ok(), &|path| {
            fs::read(path)
        });
        let file = section::join(root, targets.write[0]);
        if mode == OnboardMode::Check {
            // Go treats a read error as an empty file.
            let read = |name: &&str| fs::read(section::join(root, name)).unwrap_or_default();
            let write: Vec<_> = targets
                .write
                .iter()
                .map(|name| section::status(&read(name)))
                .collect();
            let clean = targets
                .clean
                .iter()
                .any(|name| section::has_block(&read(name)));
            let status = match section::combined(&write, clean) {
                section::Status::Missing => OnboardStatus::Missing,
                section::Status::Outdated => OnboardStatus::Outdated,
                section::Status::Current => OnboardStatus::Current,
            };
            return Ok(Onboarded::Checked { file, status });
        }
        // Every target is read before anything is written.
        let read = |path: PathBuf| match fs::read(&path) {
            Ok(old) => Ok((path, old)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok((path, Vec::new())),
            // RD55: Go would take this file as empty and replace it.
            Err(error) => Err(ArtifactsError::OnboardUnreadable {
                file: path,
                cause: error.to_string(),
            }),
        };
        let mut changes = Vec::new();
        let mut action = OnboardAction::Unchanged;
        for (index, name) in targets.write.iter().enumerate() {
            let (path, old) = read(section::join(root, name))?;
            let (next, done) = section::apply(&old);
            if index == 0 {
                action = match done {
                    section::Action::Created => OnboardAction::Created,
                    section::Action::Appended => OnboardAction::Appended,
                    section::Action::Updated => OnboardAction::Updated,
                    section::Action::Unchanged => OnboardAction::Unchanged,
                };
            }
            if done != section::Action::Unchanged {
                changes.push((path, next));
            }
        }
        for name in &targets.clean {
            let (path, old) = read(section::join(root, name))?;
            let next = section::strip(&old);
            if next != old {
                changes.push((path, next));
            }
        }
        if action == OnboardAction::Unchanged && !changes.is_empty() {
            action = OnboardAction::Updated;
        }
        for (path, next) in changes {
            paths::write_file(&path, &next)?;
        }
        Ok(Onboarded::Applied { file, action })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The markers of the Beacon section written before ADR 0086.
    const START: &str = "<!-- luuna-beacon:start -->";
    const END: &str = "<!-- luuna-beacon:end -->";

    /// The section as it stands in place of a block: without its final newline.
    fn block() -> &'static str {
        &ONBOARD_SNIPPET[..ONBOARD_SNIPPET.len() - 1]
    }

    fn setup() -> (tempfile::TempDir, Beacon) {
        let dir = tempfile::tempdir().unwrap();
        let beacon = Beacon::open(dir.path()).unwrap();
        (dir, beacon)
    }

    #[test]
    fn snippet_is_built_from_the_markers() {
        assert_eq!(ONBOARD_SNIPPET, section::SECTION);
        assert!(ONBOARD_SNIPPET.starts_with(&format!("{}\n", section::START)));
        assert!(ONBOARD_SNIPPET.ends_with(&format!("{}\n", section::END)));
        assert!(ONBOARD_SNIPPET.contains("`lu prompts update <name>`"));
    }

    #[test]
    fn create_append_update_and_unchanged() {
        let (dir, beacon) = setup();
        let file = dir.path().join("CLAUDE.md");
        let action = |beacon: &Beacon| match beacon.onboard(OnboardMode::Apply).unwrap() {
            Onboarded::Applied { action, .. } => action,
            other => panic!("{other:?}"),
        };
        assert_eq!(action(&beacon), OnboardAction::Created);
        assert_eq!(fs::read_to_string(&file).unwrap(), ONBOARD_SNIPPET);
        assert_eq!(action(&beacon), OnboardAction::Unchanged);

        fs::write(&file, b"notes").unwrap();
        assert_eq!(action(&beacon), OnboardAction::Appended);
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            format!("notes\n\n{ONBOARD_SNIPPET}")
        );

        let mut old = b"a\xff\n".to_vec();
        old.extend_from_slice(format!("{START}\nold\n{END}\n").as_bytes());
        old.extend_from_slice(b"tail\xfe");
        fs::write(&file, &old).unwrap();
        assert_eq!(action(&beacon), OnboardAction::Updated);
        let mut expected = b"a\xff\n".to_vec();
        expected.extend_from_slice(block().as_bytes());
        expected.extend_from_slice(b"\ntail\xfe");
        assert_eq!(fs::read(&file).unwrap(), expected);
    }

    #[test]
    fn check_and_stdout_write_nothing() {
        let (dir, beacon) = setup();
        let checked = beacon.onboard(OnboardMode::Check).unwrap();
        assert_eq!(
            checked,
            Onboarded::Checked {
                file: dir.path().join("CLAUDE.md"),
                status: OnboardStatus::Missing
            }
        );
        assert_eq!(
            beacon.onboard(OnboardMode::Stdout).unwrap(),
            Onboarded::Snippet(ONBOARD_SNIPPET.to_owned())
        );
        assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
    }

    #[test]
    fn a_target_that_cannot_be_read_is_refused() {
        let (dir, beacon) = setup();
        let target = dir.path().join("CLAUDE.md");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("inner.md"), b"inner").unwrap();
        let cause = fs::read(&target).unwrap_err().to_string();
        match beacon.onboard(OnboardMode::Apply) {
            Err(BeaconError::Artifacts(ArtifactsError::OnboardUnreadable { file, cause: got })) => {
                assert_eq!(file, target);
                assert_eq!(got, cause);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(fs::read(target.join("inner.md")).unwrap(), b"inner");
    }

    #[test]
    fn the_section_names_no_archived_repository() {
        assert!(!ONBOARD_SNIPPET.contains(START));
        assert!(!ONBOARD_SNIPPET.contains("github.com/luuna-ai/luuna-"));
        assert!(!ONBOARD_SNIPPET.contains("SPEC.md"));
    }

    #[test]
    fn every_earlier_block_is_replaced_in_place_once() {
        let prefix = "# Repo\n\n";
        let suffix = "\n## After\nkeep\n";
        for n in 1..=4 {
            let (dir, beacon) = setup();
            let file = dir.path().join("CLAUDE.md");
            let old = format!(
                "{prefix}{START}\n## Prompt Management (Luuna Beacon)\n<!-- luuna-beacon-onboard-v:{n} -->\n\nold\n{END}{suffix}"
            );
            fs::write(&file, &old).unwrap();
            assert!(matches!(
                beacon.onboard(OnboardMode::Check).unwrap(),
                Onboarded::Checked {
                    status: OnboardStatus::Outdated,
                    ..
                }
            ));
            let apply = |beacon: &Beacon| match beacon.onboard(OnboardMode::Apply).unwrap() {
                Onboarded::Applied { action, .. } => action,
                other => panic!("{other:?}"),
            };
            assert_eq!(apply(&beacon), OnboardAction::Updated);
            let once = fs::read_to_string(&file).unwrap();
            assert_eq!(once, format!("{prefix}{}{suffix}", block()));
            assert_eq!(once.matches(START).count(), 0);
            assert_eq!(once.matches(section::START).count(), 1);
            assert_eq!(apply(&beacon), OnboardAction::Unchanged);
            assert_eq!(fs::read_to_string(&file).unwrap(), once);
            assert!(matches!(
                beacon.onboard(OnboardMode::Check).unwrap(),
                Onboarded::Checked {
                    status: OnboardStatus::Current,
                    ..
                }
            ));
        }
    }

    #[test]
    fn the_long_v4_block_is_replaced() {
        let (dir, beacon) = setup();
        let file = dir.path().join("AGENTS.md");
        let long = r####"<!-- luuna-beacon:start -->
## Prompt Management (Luuna Beacon)
<!-- luuna-beacon-onboard-v:4 -->

This project uses Luuna Beacon (`lu prompts`) for git-native prompt management.

**At the start of every session**, run:
```
lu prompts prime
```

This injects prompt workflow context: commands, conventions, and common workflows.

**Quick reference:**
- `lu prompts query` — List all prompts
- `lu prompts resolve <name>` — View rendered prompt (resolves inheritance)
- `lu prompts emit --all` — Render prompts to files
- `lu prompts update <name>` — Update a prompt (creates new version)
- `lu prompts sync` — Stage and commit .luuna/beacon/ changes

**Do not manually edit emitted files.** Use `lu prompts update` to modify prompts, then `lu prompts emit` to regenerate.

**Atlas metadata:** Prompts can declare expertise dependencies via `atlas.prime.domains`, `atlas.prime.files`, `atlas.budget`, `atlas.on_empty`, plus a top-level `extends_atlas` flag (override-by-default; merge with parent when `true`). Luuna Beacon never shells out to `lu memory` — `lu prompts resolve --json` surfaces the resolved declaration in a top-level `atlas` field for consumers to act on. See SPEC.md "Atlas Metadata".
<!-- luuna-beacon:end -->"####;
        fs::write(&file, format!("# Top\n\n{long}\n\n# Tail\n")).unwrap();
        assert!(matches!(
            beacon.onboard(OnboardMode::Check).unwrap(),
            Onboarded::Checked {
                status: OnboardStatus::Outdated,
                ..
            }
        ));
        match beacon.onboard(OnboardMode::Apply).unwrap() {
            Onboarded::Applied { action, file: f } => {
                assert_eq!(action, OnboardAction::Updated);
                assert_eq!(f, file);
            }
            other => panic!("{other:?}"),
        }
        let text = fs::read_to_string(&file).unwrap();
        assert!(!text.contains("SPEC.md"));
        assert_eq!(text, format!("# Top\n\n{}\n\n# Tail\n", block()));
        match beacon.onboard(OnboardMode::Apply).unwrap() {
            Onboarded::Applied { action, .. } => assert_eq!(action, OnboardAction::Unchanged),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_pointer_claude_md_sends_the_section_to_agents_md() {
        let (dir, beacon) = setup();
        let claude = dir.path().join("CLAUDE.md");
        let agents = dir.path().join("AGENTS.md");
        fs::write(&claude, format!("@AGENTS.md\n\n{START}\nold\n{END}\n")).unwrap();
        assert_eq!(
            beacon.onboard(OnboardMode::Check).unwrap(),
            Onboarded::Checked {
                file: agents.clone(),
                status: OnboardStatus::Outdated
            }
        );
        assert_eq!(
            beacon.onboard(OnboardMode::Apply).unwrap(),
            Onboarded::Applied {
                file: agents.clone(),
                action: OnboardAction::Created
            }
        );
        assert_eq!(fs::read(&claude).unwrap(), b"@AGENTS.md\n");
        assert_eq!(fs::read_to_string(&agents).unwrap(), ONBOARD_SNIPPET);
        assert_eq!(
            beacon.onboard(OnboardMode::Apply).unwrap(),
            Onboarded::Applied {
                file: agents.clone(),
                action: OnboardAction::Unchanged
            }
        );
        assert_eq!(
            beacon.onboard(OnboardMode::Check).unwrap(),
            Onboarded::Checked {
                file: agents,
                status: OnboardStatus::Current
            }
        );
    }
}
