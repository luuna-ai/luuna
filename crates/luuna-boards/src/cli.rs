//! `lu links …` and `lu boards …`: the words, the output, and `--json` for every client.
use crate::board::Board;
use crate::edit::{self, Change};
use crate::links::Links;
use crate::scan::{all_boards, find_board};
use crate::tickets::CLOSED_SHOWN;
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
lu links: folders whose boards and tasks Luuna reads (ADR 0101)

  lu links list [--json]                 Every linked folder and what it holds
  lu links add <folder> [--name <n>] [--cards <subfolder>]… [--tasks|--no-tasks]
                                         Link a notes folder or a project folder
  lu links remove <name>                 Forget a link (no file is touched)

A notes folder is any folder of markdown files. Board files (front matter `kanban-plugin: board`
or `luuna: board`, `## Column` headings, `- [ ] card` items) are found anywhere in it. --cards
names a subfolder whose notes are cards, grouped by their front matter `status:`. Loose
checkboxes make a Tasks board (on by default, except in project folders). The current folder's
project is always included. Links are kept in ~/.config/luuna/links.toml.
";

pub const BOARDS_HELP: &str = "\
lu boards: every board in every linked folder, read and edited in its own format (ADR 0101)

  lu boards list [--json]                         Every board, with its id and card count
  lu boards show <board> [--all] [--json]         Columns and cards (--all: every closed ticket)
  lu boards find <text…> [--json]                 Cards whose title or tags contain the text
  lu boards move <card> <column> [--json]         Move a card to another column
  lu boards add <board> <column> <title…> [--json]   Add a card
  lu boards rename <card> <title…> [--json]       Retitle a card
  lu boards done <card> [--json]                  Mark a card done (a ticket is closed)
  lu boards reopen <card> [--json]                Mark a card not done
  lu boards column-add <board> <name>             Add a column to a board file
  lu boards column-rename <board> <from> <to>     Rename a board file's column

<board> is an id from lu boards list, or a unique end of one (work, notes:tasks). <card> is an
id from lu boards show. A write is refused if the card changed since it was read.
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

fn load(cwd: &Path, env: &BTreeMap<String, String>) -> Result<Links> {
    let file = Links::default_file(&|k| env.get(k).cloned())?;
    Ok(Links::load(&file)?.with_current_project(cwd))
}

fn links(args: &[String], cwd: &Path, env: &BTreeMap<String, String>) -> Result<String> {
    let verb = args[0].as_str();
    let rest = Args::parse(&args[1..], &["name", "cards"])?;
    match verb {
        "list" => {
            rest.only(&["json"])?;
            let links = load(cwd, env)?;
            if rest.has("json") {
                let list: Vec<_> = links
                    .links
                    .iter()
                    .map(|l| {
                        json!({
                            "name": l.name, "path": l.path, "cards": l.cards, "project": l.is_project(),
                            "tasks": l.wants_tasks(), "implicit": l.implicit, "present": l.path.is_dir(),
                        })
                    })
                    .collect();
                return Ok(format!(
                    "{}\n",
                    json!({"ok": true, "file": links.file, "links": list})
                ));
            }
            let mut out = String::new();
            if links.links.is_empty() {
                out.push_str("No links yet. Link a notes folder with: lu links add <folder>\n");
            }
            for l in &links.links {
                let mut what = Vec::new();
                if l.is_project() {
                    what.push("tickets".to_string());
                }
                if !l.cards.is_empty() {
                    what.push(format!("cards in {}", l.cards.join(", ")));
                }
                if l.wants_tasks() {
                    what.push("tasks".into());
                }
                let note = if l.implicit {
                    " (this folder's project)"
                } else if !l.path.is_dir() {
                    " (missing)"
                } else {
                    ""
                };
                let _ = writeln!(
                    out,
                    "{:<16} {}{note}\n{:<16} {}",
                    l.name,
                    l.path.display(),
                    "",
                    what.join(", ")
                );
            }
            Ok(out)
        }
        "add" => {
            rest.only(&["name", "cards", "tasks", "no-tasks", "json"])?;
            rest.need(
                1,
                "lu links add <folder> [--name <n>] [--cards <subfolder>]",
            )?;
            let file = Links::default_file(&|k| env.get(k).cloned())?;
            let mut links = Links::load(&file)?;
            let path = cwd.join(&rest.positional[0]);
            let name = rest.values("name").pop();
            let link = links
                .add(&path, name.as_deref(), rest.values("cards"))?
                .clone();
            if rest.has("tasks") || rest.has("no-tasks") {
                links.links.last_mut().expect("added").tasks = Some(rest.has("tasks"));
            }
            links.save()?;
            let boards = crate::scan::link_boards(
                links.get(&link.name).expect("added"),
                Some(CLOSED_SHOWN),
            )?;
            if rest.has("json") {
                let ids: Vec<_> = boards.iter().map(|b| &b.id).collect();
                return Ok(format!(
                    "{}\n",
                    json!({"ok": true, "name": link.name, "path": link.path, "boards": ids})
                ));
            }
            Ok(format!(
                "Linked {} as {} ({} board{}). See them with: lu boards list\n",
                link.path.display(),
                link.name,
                boards.len(),
                if boards.len() == 1 { "" } else { "s" }
            ))
        }
        "remove" => {
            rest.only(&["json"])?;
            rest.need(1, "lu links remove <name>")?;
            let file = Links::default_file(&|k| env.get(k).cloned())?;
            let mut links = Links::load(&file)?;
            let gone = links.remove(&rest.positional[0])?;
            links.save()?;
            if rest.has("json") {
                return Ok(format!("{}\n", json!({"ok": true, "name": gone.name})));
            }
            Ok(format!(
                "Forgot the link {} ({}); no file was touched.\n",
                gone.name,
                gone.path.display()
            ))
        }
        other => crate::fail(format!("no verb {other} (lu links --help)")),
    }
}

fn boards(args: &[String], cwd: &Path, env: &BTreeMap<String, String>) -> Result<String> {
    let (verb, rest) = match args.first() {
        Some(v) if !v.starts_with("--") => (v.as_str(), &args[1..]),
        _ => ("list", args),
    };
    let a = Args::parse(rest, &[])?;
    let json_out = a.has("json");
    let links = load(cwd, env)?;
    let written = |card: String| -> Result<String> {
        if json_out {
            Ok(format!("{}\n", json!({"ok": true, "card": card})))
        } else {
            Ok(format!("{card}\n"))
        }
    };
    match verb {
        "list" => {
            a.only(&["json"])?;
            let boards = all_boards(&links, Some(CLOSED_SHOWN))?;
            if json_out {
                let list: Vec<_> = boards
                    .iter()
                    .map(|b| {
                        json!({
                            "id": b.id, "link": b.link, "name": b.name, "shape": b.shape, "path": b.path,
                            "columns": b.columns.iter().map(|c| json!({"name": c.name, "count": c.cards.len() + c.hidden})).collect::<Vec<_>>(),
                            "cards": b.card_count(),
                        })
                    })
                    .collect();
                return Ok(format!("{}\n", json!({"ok": true, "boards": list})));
            }
            if boards.is_empty() {
                return Ok(
                    "No boards yet. Link a notes folder with: lu links add <folder>\n".into(),
                );
            }
            let mut out = String::new();
            for b in &boards {
                let counts: Vec<String> = b
                    .columns
                    .iter()
                    .map(|c| format!("{} {}", c.name, c.cards.len() + c.hidden))
                    .collect();
                let _ = writeln!(
                    out,
                    "{:<40} {:<11} {}",
                    b.id,
                    b.shape.word(),
                    counts.join(" · ")
                );
            }
            Ok(out)
        }
        "show" => {
            a.only(&["json", "all"])?;
            a.need(1, "lu boards show <board> [--all] [--json]")?;
            let limit = if a.has("all") {
                None
            } else {
                Some(CLOSED_SHOWN)
            };
            let board = find_board(&links, &a.positional[0], limit)?;
            if json_out {
                return Ok(format!("{}\n", json!({"ok": true, "board": board})));
            }
            Ok(show(&board))
        }
        "find" => {
            a.only(&["json"])?;
            a.need(1, "lu boards find <text…>")?;
            let needle = a.positional.join(" ").to_lowercase();
            let boards = all_boards(&links, None)?;
            let mut hits = Vec::new();
            for b in &boards {
                for c in &b.columns {
                    for card in &c.cards {
                        let tags = card.tags.join(" ").to_lowercase();
                        if card.title.to_lowercase().contains(&needle) || tags.contains(&needle) {
                            hits.push((b, c.name.as_str(), card));
                        }
                    }
                }
            }
            if json_out {
                let list: Vec<_> = hits
                    .iter()
                    .map(|(b, col, card)| json!({"board": b.id, "column": col, "card": card}))
                    .collect();
                return Ok(format!("{}\n", json!({"ok": true, "cards": list})));
            }
            let mut out = String::new();
            for (b, col, card) in hits {
                let _ = writeln!(
                    out,
                    "{} {}  [{} / {}]\n    {}",
                    mark(card.done),
                    card.title,
                    b.id,
                    col,
                    card.id
                );
            }
            Ok(out)
        }
        "move" => {
            a.only(&["json"])?;
            a.need(2, "lu boards move <card> <column>")?;
            written(edit::card(
                &links,
                &a.positional[0],
                &Change::Move {
                    column: a.positional[1..].join(" "),
                },
                env,
            )?)
        }
        "rename" => {
            a.only(&["json"])?;
            a.need(2, "lu boards rename <card> <title…>")?;
            written(edit::card(
                &links,
                &a.positional[0],
                &Change::Rename {
                    title: a.positional[1..].join(" "),
                },
                env,
            )?)
        }
        "done" | "reopen" => {
            a.only(&["json"])?;
            a.need(1, &format!("lu boards {verb} <card>"))?;
            written(edit::card(
                &links,
                &a.positional[0],
                &Change::Done(verb == "done"),
                env,
            )?)
        }
        "add" => {
            a.only(&["json"])?;
            a.need(3, "lu boards add <board> <column> <title…>")?;
            written(edit::add(
                &links,
                &a.positional[0],
                &a.positional[1],
                &a.positional[2..].join(" "),
                env,
            )?)
        }
        "column-add" => {
            a.only(&["json"])?;
            a.need(2, "lu boards column-add <board> <name>")?;
            edit::add_column(&links, &a.positional[0], &a.positional[1..].join(" "))?;
            Ok(if json_out {
                format!("{}\n", json!({"ok": true}))
            } else {
                String::new()
            })
        }
        "column-rename" => {
            a.only(&["json"])?;
            a.need(3, "lu boards column-rename <board> <from> <to>")?;
            edit::rename_column(
                &links,
                &a.positional[0],
                &a.positional[1],
                &a.positional[2..].join(" "),
            )?;
            Ok(if json_out {
                format!("{}\n", json!({"ok": true}))
            } else {
                String::new()
            })
        }
        other => crate::fail(format!("no verb {other} (lu boards --help)")),
    }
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
    let _ = writeln!(
        out,
        "{}  ({}, {})",
        board.name,
        board.shape.word(),
        board.id
    );
    for column in &board.columns {
        let total = column.cards.len() + column.hidden;
        let _ = writeln!(out, "\n{} ({total})", column.name);
        for card in &column.cards {
            let mut extra = Vec::new();
            if let Some(p) = card.priority {
                extra.push(format!("P{p}"));
            }
            if let Some(d) = &card.due {
                extra.push(format!("due {d}"));
            }
            extra.extend(card.tags.iter().map(|t| format!("#{t}")));
            let extra = if extra.is_empty() {
                String::new()
            } else {
                format!("  {}", extra.join(" "))
            };
            let _ = writeln!(
                out,
                "  {} {}{extra}\n      {}",
                mark(card.done),
                card.title,
                card.id
            );
        }
        if column.hidden > 0 {
            let _ = writeln!(out, "  … {} more (--all)", column.hidden);
        }
    }
    out
}
