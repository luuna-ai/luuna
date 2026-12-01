//! Native project commands: config, templates, doctor, sync, beads migration,
//! prime, onboard, Claude setup, guard and upgrade. Handlers preserve the pinned
//! Go behavior except documented A8 data-loss refusals. Discovery and external
//! project-file writes are controlled by the caller's invocation and root.

#[cfg(test)]
use crate::error::PLAN_3;
mod config;
mod doctor;
mod doctor_fix;
mod guard;
mod lossy;
mod migrate_beads;
mod onboard;
mod prime;
mod setup;
mod stale_lock;
mod sync;
mod template_record;
mod tpl;
mod upgrade;

/// `sync`.
pub(super) const SYNC: super::Entry = super::Entry::Ported(sync::run);
/// `doctor`.
pub(super) const DOCTOR: super::Entry = super::Entry::Ported(doctor::run);
/// `tpl`.
pub(super) const TPL: super::Entry = super::Entry::Ported(tpl::run);
/// `migrate-from-beads`.
pub(super) const MIGRATE_FROM_BEADS: super::Entry = super::Entry::Ported(migrate_beads::run);
/// `prime`.
pub(super) const PRIME: super::Entry = super::Entry::Ported(prime::run);
/// `onboard`.
pub(super) const ONBOARD: super::Entry = super::Entry::Ported(onboard::run);
/// `upgrade`.
pub(super) const UPGRADE: super::Entry = super::Entry::Ported(upgrade::run);
/// `config`.
pub(super) const CONFIG: super::Entry = super::Entry::Ported(config::run);
/// `setup`.
pub(super) const SETUP: super::Entry = super::Entry::Ported(setup::run);
/// `guard`.
pub(super) const GUARD: super::Entry = super::Entry::Ported(guard::run);

/// The expectations of `every_other_go_command_answers_as_its_plan_states`
/// in `command/mod.rs` for this module's commands, whose names stay there.
#[cfg(test)]
pub(super) mod checks {
    use super::super::{run, Entry, Invocation};
    use crate::error::{Error, PLAN_3};

    fn invocation(args: &[&str]) -> Invocation {
        Invocation::new(std::env::temp_dir(), args.iter().copied())
    }

    fn plan_of(error: Error) -> String {
        match error {
            Error::Unsupported { plan, .. } => plan,
            other => panic!("expected Unsupported, got {other}"),
        }
    }

    /// `<name> --json` in the system temp folder. While the command is
    /// deferred: Unsupported naming s4-missions-lib-3. Once ported, Go's exact
    /// outcome in a folder without a store, as literals.
    pub(in crate::command) fn command(name: &str) {
        let entry = match name {
            "sync" => super::SYNC,
            "doctor" => super::DOCTOR,
            "tpl" => super::TPL,
            "migrate-from-beads" => super::MIGRATE_FROM_BEADS,
            "prime" => super::PRIME,
            "onboard" => super::ONBOARD,
            "upgrade" => super::UPGRADE,
            "config" => super::CONFIG,
            "setup" => super::SETUP,
            "guard" => super::GUARD,
            other => panic!("{other} is not a command of this module"),
        };
        match entry {
            Entry::Deferred(plan) => {
                assert_eq!(plan, PLAN_3, "{name}");
                let error = run(&invocation(&[name, "--json"])).unwrap_err();
                assert_eq!(
                    error.to_string(),
                    format!(
                        "the {name} command is not supported yet; it is ported in s4-missions-lib-3"
                    ),
                    "{name}"
                );
                assert_eq!(plan_of(error), plan, "{name}");
            }
            Entry::Ported(_) => ported(name),
        }
    }
    fn ported(name: &str) {
        match name {
            "setup" => {
                let temp = tempfile::tempdir().unwrap();
                let out = run(&Invocation::new(temp.path(), ["setup", "--json"])).unwrap();
                // Literal stdout observed with the pinned Go reference in an empty project.
                assert_eq!(
                    out.stdout.as_slice(),
                    r####"{
  "success": false,
  "command": "setup",
  "error": "Unknown setup target \"\"; supported: claude"
}
"####
                        .as_bytes()
                );
                assert_eq!(out.stderr, b"");
                assert_eq!(out.exit_code, 1);
            }
            "guard" => {
                let temp = tempfile::tempdir().unwrap();
                let out = run(&Invocation::new(temp.path(), ["guard", "--json"])).unwrap();
                // Literal stdout observed with the pinned Go reference in an empty project.
                assert_eq!(
                    out.stdout.as_slice(),
                    r####"{
  "success": false,
  "command": "guard",
  "error": "too many arguments for 'guard'"
}
"####
                        .as_bytes()
                );
                assert_eq!(out.stderr, b"");
                assert_eq!(out.exit_code, 1);
            }
            "onboard" => {
                let temp = tempfile::tempdir().unwrap();
                let out = run(&Invocation::new(temp.path(), ["onboard", "--json"])).unwrap();
                // Literal stdout observed with the pinned Go reference in an empty project.
                assert_eq!(
                    out.stdout.as_slice(),
                    r####"{
  "success": false,
  "command": "onboard",
  "error": "Not in a missions project. Run `lu tickets init` first."
}
"####
                        .as_bytes()
                );
                assert_eq!(out.stderr, b"");
                assert_eq!(out.exit_code, 1);
            }
            "prime" => {
                let temp = tempfile::tempdir().unwrap();
                let out = run(&Invocation::new(temp.path(), ["prime", "--json"])).unwrap();
                // Literal stdout observed with the pinned Go reference in an empty project.
                assert_eq!(out.stdout.as_slice(),r####"{
  "success": true,
  "command": "prime",
  "sections": {
    "closeProtocol": {
      "footer": "Then push or open a PR as the repo's conventions say.",
      "steps": [
        "Close completed issues:    lu tickets close <id1> <id2> ...",
        "File remaining work:       lu tickets new-issue --title \"...\" --from <id>",
        "Run quality gates:         the project's quality gates (tests, lint, typecheck)",
        "Commit issue changes:      lu tickets sync"
      ],
      "warning": "Before saying \"done\", run this checklist:"
    },
    "commandGroups": [
      {
        "commands": [
          {
            "command": "lu tickets ready",
            "description": "Show issues ready to work (no blockers)"
          },
          {
            "command": "lu tickets query --status=in_progress",
            "description": "Active work"
          },
          {
            "command": "lu tickets show-issue <id> [<id2> ...]",
            "description": "Detailed issue view"
          },
          {
            "command": "lu tickets search <query>",
            "description": "Full-text search"
          }
        ],
        "name": "Finding Work"
      },
      {
        "commands": [
          {
            "command": "lu tickets new-issue --title=\"...\" --type=task|bug|feature|epic --priority=2",
            "description": "New issue (priority 0-4, 0=critical)"
          },
          {
            "command": "lu tickets update <id> --claim --as <agent>",
            "description": "Claim work atomically (fails if already taken)"
          },
          {
            "command": "lu tickets new-issue --title=\"...\" --from <id>",
            "description": "File work discovered while on <id> (non-blocking provenance)"
          },
          {
            "command": "lu tickets close <id1> <id2> ...",
            "description": "Close one or more issues"
          }
        ],
        "name": "Creating & Updating"
      },
      {
        "commands": [
          {
            "command": "lu tickets dep add <issue> <depends-on>",
            "description": "Add dependency"
          },
          {
            "command": "lu tickets blocked",
            "description": "Show all blocked issues"
          }
        ],
        "name": "Dependencies & Blocking"
      },
      {
        "commands": [
          {
            "command": "lu tickets label add <id> bug ui",
            "description": "Add labels to an issue"
          },
          {
            "command": "lu tickets query --label=bug",
            "description": "Filter by label"
          }
        ],
        "name": "Labels"
      },
      {
        "commands": [
          {
            "command": "lu tickets sync",
            "description": "Stage and commit .luuna/missions/ changes"
          },
          {
            "command": "lu tickets doctor",
            "description": "Check for data integrity issues"
          }
        ],
        "name": "Sync & Project Health"
      },
      {
        "commands": [
          {
            "command": "lu tickets breakdown prompt <seed-id>",
            "description": "Emit prompt JSON for the LLM to fill"
          },
          {
            "command": "lu tickets breakdown submit <seed-id> --plan <file>",
            "description": "Validate + spawn children"
          },
          {
            "command": "lu tickets breakdown show <pl-id>",
            "description": "Sections, children, nested sub-plans"
          }
        ],
        "name": "Planning",
        "notes": [
          "Use `lu tickets breakdown` when work is large or ambiguous; submit spawns one child seed per step. For small, well-scoped tasks, just `lu tickets new-issue`."
        ]
      }
    ],
    "contextRecovery": "Run `lu tickets prime` after compaction, clear, or new session",
    "mode": "full",
    "rules": [
      "**Track durable work in missions** (`lu tickets new-issue`, `lu tickets ready`, `lu tickets close`), not markdown task files. In-session checklists (TodoWrite) are fine.",
      "**Claim before starting**: `lu tickets update <id> --claim` (atomic; fails if someone else has it)",
      "**Never hand-edit `.luuna/missions/*.jsonl`**: `lu tickets` commands lock, validate, and dedup; hand edits skip all three"
    ],
    "title": "Missions Workflow Context",
    "workflows": [
      {
        "commands": [
          "lu tickets ready                    # Find available work",
          "lu tickets show-issue <id>                # Review issue details",
          "lu tickets update <id> --claim      # Claim it"
        ],
        "name": "Starting work"
      },
      {
        "commands": [
          "lu tickets close <id1> <id2> ...    # Close all completed issues at once",
          "lu tickets sync                     # Stage + commit .luuna/missions/"
        ],
        "name": "Completing work"
      }
    ]
  },
  "state": null,
  "content": "# Missions Workflow Context\n\n> **Context Recovery**: Run `lu tickets prime` after compaction, clear, or new session\n\n# Session Close Protocol\n\nBefore saying \"done\", run this checklist:\n\n```\n[ ] 1. Close completed issues:    lu tickets close <id1> <id2> ...\n[ ] 2. File remaining work:       lu tickets new-issue --title \"...\" --from <id>\n[ ] 3. Run quality gates:         the project's quality gates (tests, lint, typecheck)\n[ ] 4. Commit issue changes:      lu tickets sync\n```\n\nThen push or open a PR as the repo's conventions say.\n\n## Core Rules\n- **Track durable work in missions** (`lu tickets new-issue`, `lu tickets ready`, `lu tickets close`), not markdown task files. In-session checklists (TodoWrite) are fine.\n- **Claim before starting**: `lu tickets update <id> --claim` (atomic; fails if someone else has it)\n- **Never hand-edit `.luuna/missions/*.jsonl`**: `lu tickets` commands lock, validate, and dedup; hand edits skip all three\n\n## Essential Commands\n\n### Finding Work\n- `lu tickets ready` — Show issues ready to work (no blockers)\n- `lu tickets query --status=in_progress` — Active work\n- `lu tickets show-issue <id> [<id2> ...]` — Detailed issue view\n- `lu tickets search <query>` — Full-text search\n\n### Creating & Updating\n- `lu tickets new-issue --title=\"...\" --type=task|bug|feature|epic --priority=2` — New issue (priority 0-4, 0=critical)\n- `lu tickets update <id> --claim --as <agent>` — Claim work atomically (fails if already taken)\n- `lu tickets new-issue --title=\"...\" --from <id>` — File work discovered while on <id> (non-blocking provenance)\n- `lu tickets close <id1> <id2> ...` — Close one or more issues\n\n### Dependencies & Blocking\n- `lu tickets dep add <issue> <depends-on>` — Add dependency\n- `lu tickets blocked` — Show all blocked issues\n\n### Labels\n- `lu tickets label add <id> bug ui` — Add labels to an issue\n- `lu tickets query --label=bug` — Filter by label\n\n### Sync & Project Health\n- `lu tickets sync` — Stage and commit .luuna/missions/ changes\n- `lu tickets doctor` — Check for data integrity issues\n\n### Planning\nUse `lu tickets breakdown` when work is large or ambiguous; submit spawns one child seed per step. For small, well-scoped tasks, just `lu tickets new-issue`.\n\n- `lu tickets breakdown prompt <seed-id>` — Emit prompt JSON for the LLM to fill\n- `lu tickets breakdown submit <seed-id> --plan <file>` — Validate + spawn children\n- `lu tickets breakdown show <pl-id>` — Sections, children, nested sub-plans\n\n## Common Workflows\n\n**Starting work:**\n```bash\nlu tickets ready                    # Find available work\nlu tickets show-issue <id>                # Review issue details\nlu tickets update <id> --claim      # Claim it\n```\n\n**Completing work:**\n```bash\nlu tickets close <id1> <id2> ...    # Close all completed issues at once\nlu tickets sync                     # Stage + commit .luuna/missions/\n```\n"
}
"####.as_bytes());
                assert_eq!(out.stderr, b"");
                assert_eq!(out.exit_code, 0);
            }
            "config" | "tpl" => {
                let temp = tempfile::tempdir().unwrap();
                let out = run(&Invocation::new(temp.path(), [name, "--json"])).unwrap();
                assert_eq!(out.stdout, b"");
                assert_eq!(out.stderr, b"error: unknown option '--json'\n");
                assert_eq!(out.exit_code, 1);
            }
            "doctor" => {
                let temp = tempfile::tempdir().unwrap();
                let out = run(&Invocation::new(temp.path(), ["doctor", "--json"])).unwrap();
                assert_eq!(out.stdout,b"{\n  \"success\": false,\n  \"command\": \"doctor\",\n  \"error\": \"Not in a missions project. Run `lu tickets init` first.\"\n}\n");
                assert_eq!(out.stderr, b"");
                assert_eq!(out.exit_code, 1);
            }
            "sync" => {
                let temp = tempfile::tempdir().unwrap();
                let out = run(&Invocation::new(temp.path(), ["sync", "--json"])).unwrap();
                assert_eq!(out.stdout,b"{\n  \"success\": false,\n  \"command\": \"sync\",\n  \"error\": \"Not in a missions project. Run `lu tickets init` first.\"\n}\n");
                assert_eq!(out.stderr, b"");
                assert_eq!(out.exit_code, 1);
            }
            "migrate-from-beads" => {
                let temp = tempfile::tempdir().unwrap();
                let out = run(&Invocation::new(
                    temp.path(),
                    ["migrate-from-beads", "--json"],
                ))
                .unwrap();
                assert_eq!(out.stdout,b"{\n  \"success\": false,\n  \"command\": \"migrate-from-beads\",\n  \"error\": \"Not in a missions project. Run `lu tickets init` first.\"\n}\n");
                assert_eq!(out.stderr, b"");
                assert_eq!(out.exit_code, 1);
            }
            "upgrade" => {
                let temp = tempfile::tempdir().unwrap();
                let out = run(&Invocation::new(temp.path(), ["upgrade", "--json"])).unwrap();
                assert_eq!(out.stdout,b"{\n  \"success\": false,\n  \"command\": \"upgrade\",\n  \"error\": \"Luuna Missions is not published; update through a reviewed Luuna checkout.\",\n  \"updated\": false\n}\n");
                assert_eq!(out.stderr, b"");
                assert_eq!(out.exit_code, 1);
            }
            _ => panic!("no Go literal for {name}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{find, Entry};
    use super::*;

    #[test]
    fn its_routes_point_at_this_module() {
        for (name, constant) in [
            ("sync", SYNC),
            ("doctor", DOCTOR),
            ("tpl", TPL),
            ("migrate-from-beads", MIGRATE_FROM_BEADS),
            ("prime", PRIME),
            ("onboard", ONBOARD),
            ("upgrade", UPGRADE),
            ("config", CONFIG),
            ("setup", SETUP),
            ("guard", GUARD),
        ] {
            match (find(name), constant) {
                (Some(Entry::Deferred(routed)), Entry::Deferred(own)) => {
                    assert_eq!(routed, own, "{name}");
                    assert_eq!(own, PLAN_3, "{name}");
                }
                (Some(Entry::Ported(_)), Entry::Ported(_)) => {}
                (None, _) => panic!("{name} is not in the command table"),
                _ => panic!("{name}: the command table and this module differ in kind"),
            }
        }
    }
}
