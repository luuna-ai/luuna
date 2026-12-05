//! `lu links …` and `lu boards …`: the words, the output, and `--json` for every client.
use crate::board::Board;
use crate::links::Links;
use crate::project::{self, Project};
use crate::tickets;
use crate::Result;
use serde_json::json;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

/// What a command printed and how it exited.
#[derive(Debug, Default, PartialEq)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub const LINKS_HELP: &str = "\
lu links: your notes vault, and this project's board linked into it (ADR 0101)

  lu links vault [<folder>] [--dir <folder>] [--json]
                                   Name your notes folder once (no folder: show it).
                                   --dir is where project boards go inside it (Projects)
  lu links project [--name <n>] [--remove] [--json]
                                   Link this project's board into the vault as
                                   <vault>/Projects/<project>/board.md (a symbolic link to
                                   .luuna/board/board.md); --remove takes the link away
  lu links list [--json]           The vault and every project board linked into it

The vault is kept in ~/.config/luuna/links.toml. Nothing in the vault is ever replaced or
deleted except a board link that lu links made.
";

pub const BOARDS_HELP: &str = "\
lu boards: this project's tickets as a kanban board, and its board file (ADR 0101)

  lu boards show [--all] [--json]           Open, In progress and Closed (--all: every closed ticket)
  lu boards sync [--json]                   Apply edits made in .luuna/board/board.md to the
                                            tickets, then write the board again
  lu boards path                            The board file's path
  lu boards move <ticket> <column> [--json] Move a ticket to Open, In progress or Closed
  lu boards add <column> <title…> [--json]  File a ticket in a column
  lu boards rename <ticket> <title…> [--json]  Retitle a ticket
  lu boards done <ticket> [--json]          Close a ticket
  lu boards reopen <ticket> [--json]        Reopen a ticket

The board file is plain markdown: move a card under another heading, tick it, retitle it or
add a \"- [ ] new card\" line, then lu boards sync (luuna.nvim runs it when you save). Deleting a
line changes nothing. Other headings and text are not kept, and a copy older than the last 16
writes is set aside, not applied. The file is git-ignored; the tickets are the record.
";

struct Args {
    positional: Vec<String>,
    flags: BTreeMap<String, Vec<String>>,
}

impl Args {
    fn parse(args: &[String], with_value: &[&str]) -> Result<Args> {
        let mut positional = Vec::new();
        let mut flags: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut i = 0;
        let mut rest = false;
        while i < args.len() {
            let a = &args[i];
            if rest || !a.starts_with("--") || a == "--" {
                if a == "--" && !rest {
                    rest = true;
                } else {
                    positional.push(a.clone());
                }
                i += 1;
                continue;
            }
            let (name, inline) = match a[2..].split_once('=') {
                Some((n, v)) => (n.to_string(), Some(v.to_string())),
                None => (a[2..].to_string(), None),
            };
            if with_value.contains(&name.as_str()) {
                let value = match inline {
                    Some(v) => v,
                    None => {
                        i += 1;
                        args.get(i)
                            .cloned()
                            .ok_or_else(|| crate::Error(format!("--{name} needs a value")))?
                    }
                };
                flags.entry(name).or_default().push(value);
            } else if inline.is_none() {
                flags.entry(name).or_default();
            } else {
                return crate::fail(format!("--{name} takes no value"));
            }
            i += 1;
        }
        Ok(Args { positional, flags })
    }

    fn has(&self, name: &str) -> bool {
        self.flags.contains_key(name)
    }

    fn values(&self, name: &str) -> Vec<String> {
        self.flags.get(name).cloned().unwrap_or_default()
    }

    fn only(&self, allowed: &[&str]) -> Result<()> {
        match self.flags.keys().find(|k| !allowed.contains(&k.as_str())) {
            Some(k) => crate::fail(format!("unknown flag --{k}")),
            None => Ok(()),
        }
    }

    fn need(&self, n: usize, usage: &str) -> Result<()> {
        if self.positional.len() < n {
            return crate::fail(format!("usage: {usage}"));
        }
        Ok(())
    }
}

/// Runs `lu <group> <args…>` for group `links` or `boards`, in `cwd`, with `env` (the links
/// file location and the environment Missions commands see).
pub fn run(group: &str, args: &[String], cwd: &Path, env: &BTreeMap<String, String>) -> Output {
    if args.is_empty() && group == "links"
        || args
            .first()
            .is_some_and(|a| a == "--help" || a == "-h" || a == "help")
    {
        return Output {
            code: 0,
            stdout: help(group).into(),
            stderr: String::new(),
        };
    }
    let result = match group {
        "links" => links(args, cwd, env),
        "boards" => boards(args, cwd, env),
        _ => crate::fail(format!("unknown group {group}")),
    };
    match result {
        Ok(stdout) => Output {
            code: 0,
            stdout,
            stderr: String::new(),
        },
        Err(e) => {
            let json = args.iter().any(|a| a == "--json");
            if json {
                Output {
                    code: 1,
                    stdout: format!("{}\n", json!({"ok": false, "error": e.0})),
                    stderr: format!("lu {group}: {e}\n"),
                }
            } else {
                Output {
                    code: 1,
                    stdout: String::new(),
                    stderr: format!("lu {group}: {e}\n"),
                }
            }
        }
    }
}

fn help(group: &str) -> &'static str {
    if group == "links" {
        LINKS_HELP
    } else {
        BOARDS_HELP
    }
}

fn links_file(env: &BTreeMap<String, String>) -> Result<Links> {
    Links::load(&Links::default_file(&|k| env.get(k).cloned())?)
}

fn ok_json(value: serde_json::Value) -> String {
    let mut value = value;
    value["ok"] = json!(true);
    format!("{value}\n")
}

fn links(args: &[String], cwd: &Path, env: &BTreeMap<String, String>) -> Result<String> {
    let verb = args[0].as_str();
    let a = Args::parse(&args[1..], &["name", "dir"])?;
    let json_out = a.has("json");
    match verb {
        "vault" => {
            a.only(&["dir", "json"])?;
            let mut links = links_file(env)?;
            if let Some(folder) = a.positional.first() {
                links.set_vault(&cwd.join(folder), a.values("dir").pop())?;
                links.save()?;
            } else if a.has("dir") {
                return crate::fail("usage: lu links vault <folder> --dir <folder>");
            }
            let vault = links.vault()?;
            if json_out {
                return Ok(ok_json(
                    json!({"path": vault.path, "dir": vault.dir(), "file": links.file}),
                ));
            }
            Ok(format!(
                "Notes vault: {}\nProject boards go in: {}\n",
                vault.path.display(),
                vault.path.join(vault.dir()).display()
            ))
        }
        "project" => {
            a.only(&["name", "remove", "json"])?;
            let links = links_file(env)?;
            let vault = links.vault()?;
            let mut project = Project::discover(cwd, env)?;
            if let Some(name) = a.values("name").pop() {
                if !crate::links::safe_relative(&name) || name.contains(['/', '\\']) {
                    return crate::fail(format!("{name} cannot be a folder name"));
                }
                project.name = name;
            }
            let target = project.board_file();
            let link = vault.board_link(&project);
            if a.has("remove") {
                crate::links::unlink_board(&link, &target)?;
                if json_out {
                    return Ok(ok_json(json!({"link": link, "removed": true})));
                }
                return Ok(format!(
                    "Removed {} (the board file in the project is kept).\n",
                    link.display()
                ));
            }
            project::sync(&Project::discover(cwd, env)?, env)?;
            let made = crate::links::link_board(&link, &target)?;
            if json_out {
                return Ok(ok_json(
                    json!({"link": link, "target": target, "created": made}),
                ));
            }
            Ok(format!(
                "{} {}\n  -> {}\nOpen it from your notes; saving it in luuna.nvim updates the tickets.\n",
                if made { "Linked" } else { "Already linked:" },
                link.display(),
                target.display()
            ))
        }
        "list" => {
            a.only(&["json"])?;
            let links = links_file(env)?;
            let Some(vault) = &links.vault else {
                if json_out {
                    return Ok(ok_json(json!({"vault": null, "projects": []})));
                }
                return Ok("No notes vault yet: lu links vault <folder>\n".into());
            };
            let mut found = Vec::new();
            if let Ok(entries) = std::fs::read_dir(vault.path.join(vault.dir())) {
                let mut entries: Vec<_> = entries.flatten().collect();
                entries.sort_by_key(|e| e.file_name());
                for entry in entries {
                    let link = entry.path().join("board.md");
                    if let Ok(meta) = std::fs::symlink_metadata(&link) {
                        if meta.file_type().is_symlink() {
                            let to = std::fs::read_link(&link).unwrap_or_default();
                            found.push((
                                entry.file_name().to_string_lossy().into_owned(),
                                link.clone(),
                                to.clone(),
                                link.exists(),
                            ));
                        }
                    }
                }
            }
            if json_out {
                let list: Vec<_> = found
                    .iter()
                    .map(|(name, link, to, ok)| json!({"name": name, "link": link, "target": to, "present": ok}))
                    .collect();
                return Ok(ok_json(
                    json!({"vault": vault.path, "dir": vault.dir(), "projects": list}),
                ));
            }
            let mut out = format!("Notes vault: {}\n", vault.path.display());
            if found.is_empty() {
                out.push_str("No project boards linked yet: lu links project (in a project)\n");
            }
            for (name, _, to, ok) in found {
                let _ = writeln!(
                    out,
                    "  {name:<20} -> {}{}",
                    to.display(),
                    if ok { "" } else { "  (missing)" }
                );
            }
            Ok(out)
        }
        other => crate::fail(format!("no verb {other} (lu links --help)")),
    }
}

fn boards(args: &[String], cwd: &Path, env: &BTreeMap<String, String>) -> Result<String> {
    let (verb, rest) = match args.first() {
        Some(v) if !v.starts_with("--") => (v.as_str(), &args[1..]),
        _ => ("show", args),
    };
    let a = Args::parse(rest, &[])?;
    let json_out = a.has("json");
    let project = Project::discover(cwd, env)?;
    let written = |id: String| -> Result<String> {
        project::refresh(&project, env)?;
        if json_out {
            Ok(ok_json(json!({"card": id})))
        } else {
            Ok(format!("{id}\n"))
        }
    };
    match verb {
        "show" => {
            a.only(&["json", "all"])?;
            let board = tickets::board(
                &project,
                if a.has("all") {
                    None
                } else {
                    Some(tickets::CLOSED_SHOWN)
                },
            )?;
            if json_out {
                return Ok(ok_json(json!({"board": board})));
            }
            Ok(show(&board))
        }
        "sync" => {
            a.only(&["json"])?;
            let report = project::sync(&project, env)?;
            if json_out {
                return Ok(ok_json(
                    json!({"changes": report.changes, "warnings": report.warnings, "written": report.written, "file": report.file}),
                ));
            }
            let mut out = String::new();
            for change in &report.changes {
                let _ = writeln!(out, "{change}");
            }
            for warning in &report.warnings {
                let _ = writeln!(out, "warning: {warning}");
            }
            let _ = writeln!(
                out,
                "{} {}",
                if report.written {
                    "Wrote"
                } else {
                    "Up to date:"
                },
                report.file.display()
            );
            Ok(out)
        }
        "path" => {
            a.only(&["json"])?;
            let file = project.board_file();
            if json_out {
                return Ok(ok_json(json!({"file": file, "exists": file.exists()})));
            }
            Ok(format!("{}\n", file.display()))
        }
        "move" => {
            a.only(&["json"])?;
            a.need(2, "lu boards move <ticket> <column>")?;
            tickets::move_to(
                &project,
                &a.positional[0],
                &a.positional[1..].join(" "),
                env,
            )?;
            written(a.positional[0].clone())
        }
        "rename" => {
            a.only(&["json"])?;
            a.need(2, "lu boards rename <ticket> <title…>")?;
            let title = one_line(&a.positional[1..].join(" "))?;
            tickets::rename(&project, &a.positional[0], &title, env)?;
            written(a.positional[0].clone())
        }
        "done" | "reopen" => {
            a.only(&["json"])?;
            a.need(1, &format!("lu boards {verb} <ticket>"))?;
            let column = if verb == "done" { "Closed" } else { "Open" };
            tickets::move_to(&project, &a.positional[0], column, env)?;
            written(a.positional[0].clone())
        }
        "add" => {
            a.only(&["json"])?;
            a.need(2, "lu boards add <column> <title…>")?;
            let title = one_line(&a.positional[1..].join(" "))?;
            let id = tickets::add(&project, &a.positional[0], &title, env)?;
            written(id)
        }
        other => crate::fail(format!("no verb {other} (lu boards --help)")),
    }
}

fn one_line(text: &str) -> Result<String> {
    let text = text.trim();
    if text.is_empty() || text.contains(['\n', '\r']) {
        return crate::fail("a title is one line of text");
    }
    Ok(text.to_string())
}

fn mark(done: bool) -> &'static str {
    if done {
        "[x]"
    } else {
        "[ ]"
    }
}

fn show(board: &Board) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{} board", board.project);
    for column in &board.columns {
        let total = column.cards.len() + column.hidden;
        let _ = writeln!(out, "\n{} ({total})", column.name);
        for card in &column.cards {
            let mut extra = vec![format!("P{}", card.priority)];
            extra.extend(card.tags.iter().map(|t| format!("#{t}")));
            let _ = writeln!(
                out,
                "  {} {}  {}  {}",
                mark(card.done),
                card.title,
                extra.join(" "),
                card.id
            );
        }
        if column.hidden > 0 {
            let _ = writeln!(out, "  … {} more (--all)", column.hidden);
        }
    }
    out
}
