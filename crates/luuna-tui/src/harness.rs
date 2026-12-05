//! The coding-agent harness files `lu init` writes in a checkout (ADR 0094): AGENTS.md as the
//! one instructions file with a CLAUDE.md that imports it, a Pi extension that loads `lu prime`
//! into each Pi session, and an OpenCode command that does the same. Codex and Claude Code keep
//! their component setups (`lu memory setup codex`, `lu tickets setup claude`).
//!
//! Every file here is written by `lu` itself, needs no component CLI and no runtime, and is never
//! written over when someone else wrote it: a file Luuna wrote carries [`MARK`], and only such a
//! file is updated in place.
use crate::agent_onboarding::{join, AGENTS, CLAUDE, NESTED_CLAUDE};
use std::fs;
use std::io;
use std::path::Path;

/// The words every file Luuna writes here carries, so a re-run can tell its own file.
pub const MARK: &str = "Written by lu init (Luuna)";

/// The CLAUDE.md that points Claude Code at AGENTS.md. `@AGENTS.md` is Claude Code's import, and
/// rule R86 (ADR 0086) reads it as a pointer, so onboarding writes the Luuna section to AGENTS.md.
pub const POINTER: &str = "# CLAUDE.md\n\n\
Claude Code reads this file. The instructions for every coding agent in this repository\n\
(Claude Code, Codex, Pi, OpenCode) live in AGENTS.md, imported here:\n\n\
@AGENTS.md\n";

/// The head of a new AGENTS.md; onboarding appends the Luuna section after it.
pub const AGENTS_HEAD: &str = "# AGENTS.md\n\n\
Instructions for the coding agents that work in this repository (Claude Code, Codex, Pi,\n\
OpenCode). CLAUDE.md imports this file, so write shared guidance here.\n";

/// Where the Pi extension goes. Pi loads project extensions from `.pi/extensions/` once the
/// project is trusted; Luuna's own supervised Pi runs with `--no-extensions` and never loads it.
pub const PI_EXTENSION: &str = ".pi/extensions/luuna.ts";

/// The Pi extension: the first prompt of each session gets `lu prime` as context.
pub const PI_SOURCE: &str = r#"// Written by lu init (Luuna). Re-running `lu init` updates this file while this line stays.
// Loads this repository's Luuna context (`lu prime`: open tickets, project memory, prompts)
// into the first prompt of every Pi session. Pi loads project extensions once you trust the
// project. Delete this file to stop it.
export default function luuna(pi: any) {
  let primed = false;
  pi.on("session_start", async () => {
    primed = false;
  });
  pi.on("before_agent_start", async () => {
    if (primed) return;
    primed = true;
    try {
      // pi.exec runs without a shell; on Windows `lu` is a lu.cmd launcher, which only
      // cmd.exe can run.
      const result =
        process.platform === "win32"
          ? await pi.exec("cmd.exe", ["/d", "/s", "/c", "lu prime"], { timeout: 30000 })
          : await pi.exec("lu", ["prime"], { timeout: 30000 });
      const text = String(result?.stdout ?? "").trim();
      if (result?.code !== 0 || !text) {
        primed = false;
        return;
      }
      return {
        message: {
          customType: "luuna-prime",
          content: `Luuna context for this repository (from \`lu prime\`):\n\n${text}`,
          display: false,
        },
      };
    } catch {
      primed = false;
      return;
    }
  });
}
"#;

/// Where the OpenCode command goes: `/luuna-prime` in OpenCode. OpenCode reads AGENTS.md itself.
pub const OPENCODE_COMMAND: &str = ".opencode/commands/luuna-prime.md";

/// The OpenCode command: runs `lu prime` and hands its output to the agent.
pub const OPENCODE_SOURCE: &str = "---\n\
description: Load this repository's Luuna context (tickets, memory, prompts) with lu prime\n\
---\n\
<!-- Written by lu init (Luuna). Re-running `lu init` updates this file while this line stays. -->\n\
This is this repository's Luuna context, printed by `lu prime`: open tickets, project memory\n\
and the prompt workflow. Use it for the rest of the session, and run `lu prime` again after\n\
the conversation is compacted.\n\n\
!`lu prime`\n";

/// What setting up the instruction files will do in a checkout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// AGENTS.md does not exist and will be created.
    pub agents: bool,
    /// Neither CLAUDE.md nor .claude/CLAUDE.md exists, so a pointer CLAUDE.md will be created.
    pub pointer: bool,
    /// The root CLAUDE.md holds the project's own instructions and AGENTS.md does not exist: its
    /// text moves, unchanged, into the new AGENTS.md and it becomes a pointer, so Pi and
    /// OpenCode (which prefer AGENTS.md) keep reading the project's rules.
    pub moved: Option<&'static str>,
}

/// The first existing of CLAUDE.md and .claude/CLAUDE.md, as rule R86 picks it.
fn claude(root: &Path) -> Option<&'static str> {
    [CLAUDE, NESTED_CLAUDE]
        .into_iter()
        .find(|name| fs::symlink_metadata(join(root, name)).is_ok())
}

/// The plan for `root`: what [`instructions`] would do there.
pub fn plan(root: &Path) -> Plan {
    let agents = fs::symlink_metadata(join(root, AGENTS)).is_ok();
    match claude(root) {
        None => Plan {
            agents: !agents,
            pointer: true,
            moved: None,
        },
        Some(_) if agents => Plan::default(),
        Some(name) => {
            // Only a root CLAUDE.md moves: it sits beside AGENTS.md, so its relative imports
            // keep their meaning, and it has no parent folder that could be a link out of the
            // checkout. A .claude/CLAUDE.md is left to rule R86.
            let regular =
                name == CLAUDE && fs::symlink_metadata(join(root, name)).is_ok_and(|m| m.is_file());
            let exists = |p: &Path| p.exists();
            let points = crate::components::instructions_file(root, &exists).0 == AGENTS;
            if !regular {
                // A nested file, a link or a folder is left to rule R86 as it is.
                Plan::default()
            } else if points {
                Plan {
                    agents: true,
                    pointer: false,
                    moved: None,
                }
            } else {
                Plan {
                    agents: true,
                    pointer: false,
                    moved: Some(name),
                }
            }
        }
    }
}

/// The instruction files onboarding writes to once [`instructions`] has run in `root`, as the
/// guide names them.
pub fn predicted_targets(root: &Path) -> String {
    let plan = plan(root);
    if let Some(name) = plan.moved {
        return format!("{AGENTS} ({name}'s text moves into it and {name} imports it)");
    }
    if plan.pointer {
        return format!("{AGENTS} (CLAUDE.md imports it)");
    }
    let agents = join(root, AGENTS);
    let exists = |p: &Path| p == agents || p.exists();
    crate::components::instructions_file(root, &exists).0
}

/// Makes AGENTS.md the one instructions file in `root`. With no CLAUDE.md it creates AGENTS.md
/// (when missing) and a CLAUDE.md that imports it. With a root CLAUDE.md of the project's own and no
/// AGENTS.md, it moves that file's text unchanged into a new AGENTS.md and makes CLAUDE.md
/// import it, so nothing the project wrote is lost or hidden from Pi and OpenCode. A CLAUDE.md
/// beside an existing AGENTS.md is left as it is; rule R86 then writes the Luuna section to
/// both. Returns what it did. Nothing is written when `root` is not a folder.
pub fn instructions(root: &Path) -> io::Result<Plan> {
    if !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} is not a folder", root.display()),
        ));
    }
    let plan = plan(root);
    if let Some(name) = plan.moved {
        let path = join(root, name);
        let text = fs::read(&path)?;
        create_new_bytes(&join(root, AGENTS), &text)?;
        fs::write(&path, POINTER)?;
        return Ok(plan);
    }
    if plan.agents {
        create_new(&join(root, AGENTS), AGENTS_HEAD)?;
    }
    if plan.pointer {
        create_new(&join(root, CLAUDE), POINTER)?;
    }
    Ok(plan)
}

fn create_new(path: &Path, text: &str) -> io::Result<()> {
    create_new_bytes(path, text.as_bytes())
}

fn create_new_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use io::Write;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)
}

/// What [`write_owned`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrote {
    Created,
    Updated,
    Current,
    /// The file exists and Luuna did not write it; it was left alone.
    Kept,
}

/// Writes `text` to `rel` in `root` unless a file Luuna did not write is there. Refuses a path
/// with a symbolic link in it, so a link cannot send the file outside the checkout.
pub fn write_owned(root: &Path, rel: &str, text: &str) -> io::Result<Wrote> {
    if !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} is not a folder", root.display()),
        ));
    }
    let mut at = root.to_path_buf();
    let parts: Vec<&str> = rel.split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "{} is a symbolic link; not writing through it",
                        at.display()
                    ),
                ))
            }
            Ok(meta) if i + 1 < parts.len() && !meta.is_dir() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{} is not a folder", at.display()),
                ))
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if i + 1 < parts.len() {
                    fs::create_dir(&at)?;
                }
            }
            Err(error) => return Err(error),
        }
    }
    let path = join(root, rel);
    let wrote = match fs::read(&path) {
        Ok(old) if old == text.as_bytes() => return Ok(Wrote::Current),
        Ok(old) if !String::from_utf8_lossy(&old).contains(MARK) => return Ok(Wrote::Kept),
        Ok(_) => Wrote::Updated,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Wrote::Created,
        Err(error) => return Err(error),
    };
    fs::write(&path, text)?;
    Ok(wrote)
}

/// Sets up Pi in `root`.
pub fn pi(root: &Path) -> io::Result<Wrote> {
    write_owned(root, PI_EXTENSION, PI_SOURCE)
}

/// Sets up OpenCode in `root`.
pub fn opencode(root: &Path) -> io::Result<Wrote> {
    write_owned(root, OPENCODE_COMMAND, OPENCODE_SOURCE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_checkout_gets_agents_md_and_a_pointer_claude_md() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(predicted_targets(root), "AGENTS.md (CLAUDE.md imports it)");
        assert_eq!(
            instructions(root).unwrap(),
            Plan {
                agents: true,
                pointer: true,
                moved: None
            }
        );
        assert_eq!(fs::read_to_string(root.join("CLAUDE.md")).unwrap(), POINTER);
        assert_eq!(
            fs::read_to_string(root.join("AGENTS.md")).unwrap(),
            AGENTS_HEAD
        );
        // Rule R86 reads the new CLAUDE.md as a pointer: the section goes to AGENTS.md only.
        assert_eq!(
            crate::components::instructions_file(root, &|p: &Path| p.exists()),
            ("AGENTS.md".into(), false)
        );
        // A re-run creates nothing.
        assert_eq!(instructions(root).unwrap(), Plan::default());
    }

    #[test]
    fn an_existing_claude_md_moves_into_agents_md_and_points_to_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("CLAUDE.md"), "# Mine\n\nRun make test.\n").unwrap();
        assert_eq!(
            predicted_targets(root),
            "AGENTS.md (CLAUDE.md's text moves into it and CLAUDE.md imports it)"
        );
        assert_eq!(
            instructions(root).unwrap(),
            Plan {
                agents: true,
                pointer: false,
                moved: Some("CLAUDE.md")
            }
        );
        assert_eq!(
            fs::read_to_string(root.join("AGENTS.md")).unwrap(),
            "# Mine\n\nRun make test.\n"
        );
        assert_eq!(fs::read_to_string(root.join("CLAUDE.md")).unwrap(), POINTER);
        assert_eq!(
            crate::components::instructions_file(root, &|p: &Path| p.exists()).0,
            "AGENTS.md"
        );
        assert_eq!(instructions(root).unwrap(), Plan::default());
    }

    #[test]
    fn a_nested_claude_md_is_left_to_rule_r86() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join(".claude")).unwrap();
        fs::write(root.join(".claude/CLAUDE.md"), "@guidance.md\n").unwrap();
        assert_eq!(instructions(root).unwrap(), Plan::default());
        assert!(!root.join("AGENTS.md").exists());
        assert_eq!(
            fs::read_to_string(root.join(".claude/CLAUDE.md")).unwrap(),
            "@guidance.md\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_claude_folder_is_never_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        fs::write(shared.path().join("CLAUDE.md"), "shared\n").unwrap();
        std::os::unix::fs::symlink(shared.path(), dir.path().join(".claude")).unwrap();
        instructions(dir.path()).unwrap();
        assert_eq!(
            fs::read_to_string(shared.path().join("CLAUDE.md")).unwrap(),
            "shared\n"
        );
    }

    #[test]
    fn claude_md_beside_an_existing_agents_md_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("CLAUDE.md"), "# Mine\n").unwrap();
        fs::write(root.join("AGENTS.md"), "# Theirs\n").unwrap();
        assert_eq!(predicted_targets(root), "CLAUDE.md and AGENTS.md");
        assert_eq!(instructions(root).unwrap(), Plan::default());
        assert_eq!(
            fs::read_to_string(root.join("CLAUDE.md")).unwrap(),
            "# Mine\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("AGENTS.md")).unwrap(),
            "# Theirs\n"
        );
    }

    #[test]
    fn harness_files_are_created_updated_and_never_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(pi(root).unwrap(), Wrote::Created);
        assert_eq!(pi(root).unwrap(), Wrote::Current);
        let path = root.join(PI_EXTENSION);
        fs::write(&path, format!("// {MARK}\nold\n")).unwrap();
        assert_eq!(pi(root).unwrap(), Wrote::Updated);
        assert_eq!(fs::read_to_string(&path).unwrap(), PI_SOURCE);
        fs::write(&path, "// my own extension\n").unwrap();
        assert_eq!(pi(root).unwrap(), Wrote::Kept);
        assert_eq!(fs::read_to_string(&path).unwrap(), "// my own extension\n");
        assert_eq!(opencode(root).unwrap(), Wrote::Created);
        let command = fs::read_to_string(root.join(OPENCODE_COMMAND)).unwrap();
        assert!(command.contains("!`lu prime`"), "{command}");
        assert!(PI_SOURCE.contains(MARK) && OPENCODE_SOURCE.contains(MARK));
        assert!(
            PI_SOURCE.contains("cmd.exe"),
            "lu.cmd needs a shell on Windows"
        );
        // The Pi folder makes rule R86 treat AGENTS.md as read by an agent in use.
        assert!(root.join(".pi").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_folder_cannot_redirect_a_harness_file() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join(".opencode")).unwrap();
        assert!(opencode(dir.path()).is_err());
        assert!(fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[test]
    fn nothing_is_written_outside_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent");
        assert!(instructions(&missing).is_err());
        assert!(pi(&missing).is_err());
        assert!(!missing.exists());
    }
}
