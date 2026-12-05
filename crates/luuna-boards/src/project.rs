//! A project's board file, `.luuna/board/board.md`, kept in step with its tickets.
//!
//! The file is a kanban board in plain markdown: `## Open`, `## In progress` and `## Closed`
//! headings with one `- [ ] title <!-- lu:<id> -->` line per ticket. It is made from the tickets
//! ([`render`]) and read back ([`sync`]): a card moved under another heading, ticked or
//! unticked, or retitled changes its ticket, and a new `- [ ] line` without a marker files a
//! ticket. A line that is deleted changes nothing (the ticket comes back on the next render).
//!
//! Each render is numbered (`rendered:` in the front matter) and `.luuna/board/.seen.json`
//! keeps the cards of the recent renders. A saved board is compared with the render it is a
//! copy of, so a board saved from an old copy, which shows a ticket as it was before an agent
//! changed it, does not put the ticket back; only what the person changed is applied. The folder is git-ignored: the
//! tickets are the record, the board is a view of them.
use crate::board::same_name;
use crate::markdown;
use crate::tickets::{self, CLOSED_SHOWN, COLUMNS};
use crate::{fail, Result};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A project: the folder that holds `.luuna/missions/`.
#[derive(Clone, Debug)]
pub struct Project {
    pub root: PathBuf,
    pub name: String,
}

impl Project {
    /// The project around `cwd`: the one whose tickets Missions uses there. In a linked git
    /// worktree that is the main checkout, so the board and its link are the same from both.
    pub fn discover(cwd: &Path, env: &BTreeMap<String, String>) -> Result<Project> {
        let cwd = cwd.canonicalize()?;
        let store = luuna_missions::store_dir(&cwd, env).map_err(|e| match e {
            luuna_missions::Error::NotInProject => crate::Error(format!(
                "{} is not in a Luuna project with tickets (lu tickets init)",
                cwd.display()
            )),
            other => crate::Error(other.to_string()),
        })?;
        let store = store.canonicalize().unwrap_or(store);
        match store.parent().and_then(Path::parent) {
            Some(root) => Ok(Project::at(root)),
            None => fail(format!("{} has no project folder", store.display())),
        }
    }

    pub fn at(root: &Path) -> Project {
        let name = root
            .file_name()
            .map(|n| {
                n.to_string_lossy()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join("-")
            })
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "project".into());
        Project {
            root: root.to_path_buf(),
            name,
        }
    }

    pub fn missions(&self) -> PathBuf {
        self.root.join(".luuna").join("missions")
    }

    pub fn board_dir(&self) -> PathBuf {
        self.root.join(".luuna").join("board")
    }

    pub fn board_file(&self) -> PathBuf {
        self.board_dir().join("board.md")
    }

    fn last_file(&self) -> PathBuf {
        self.board_dir().join(".last.md")
    }

    fn seen_file(&self) -> PathBuf {
        self.board_dir().join(".seen.json")
    }
}

const MARK_OPEN: &str = "<!-- lu:";
const MARK_CLOSE: &str = "-->";

/// The board file's text for the project's tickets now.
pub fn render(project: &Project, number: u64) -> Result<String> {
    let board = tickets::board(project, Some(CLOSED_SHOWN))?;
    let mut out = format!(
        "---\nluuna: board\nproject: {}\nrendered: {number}\n---\n\n\
         <!-- Luuna keeps this board in step with {}'s tickets. Move a card under another heading, \
         tick it, retitle it or add a \"- [ ] new card\" line, save, and the tickets follow \
         (lu boards sync; luuna.nvim does it on save). Deleting a line changes nothing. -->\n",
        markdown::yaml_scalar(&project.name),
        project.name
    );
    for column in &board.columns {
        out.push_str(&format!("\n## {}\n\n", column.name));
        for card in &column.cards {
            let title = card
                .title
                .replace(['\n', '\r'], " ")
                .replace(MARK_OPEN, "<! --");
            out.push_str(&format!(
                "- [{}] {} {MARK_OPEN}{} {MARK_CLOSE}\n",
                if card.done { "x" } else { " " },
                title.trim(),
                card.id
            ));
        }
        if column.hidden > 0 {
            out.push_str(&format!(
                "\n{} older closed tickets are not shown (lu boards show --all).\n",
                column.hidden
            ));
        }
    }
    Ok(out)
}

/// One card as the board file states it.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, Serialize)]
struct Line {
    column: String,
    done: bool,
    title: String,
}

/// The cards of a board file: by ticket id, and the new ones (no marker) in order, each
/// with its line number in the file. Cards under a heading that is not a ticket status
/// are left out.
fn parse(text: &str) -> (BTreeMap<String, Line>, Vec<(usize, Line)>) {
    let lines = markdown::lines(text);
    let spans = markdown::board_spans(&lines);
    let mut known = BTreeMap::new();
    let mut new = Vec::new();
    for column in &spans.columns {
        if tickets::status_of(&column.name).is_none() {
            continue;
        }
        for item in &column.items {
            // Only checkbox lines are cards; a plain bullet is a note.
            if !item.has_box {
                continue;
            }
            let raw = item.title.as_str();
            let (title, id) = match raw.rfind(MARK_OPEN) {
                Some(at) => {
                    let rest = &raw[at + MARK_OPEN.len()..];
                    let id = rest.split(MARK_CLOSE).next().unwrap_or("").trim();
                    (
                        raw[..at].trim(),
                        Some(id.to_string()).filter(|i| !i.is_empty()),
                    )
                }
                None => (raw.trim(), None),
            };
            if title.is_empty() {
                continue;
            }
            let line = Line {
                column: column.name.clone(),
                done: item.done,
                title: title.to_string(),
            };
            match id {
                Some(id) => {
                    known.entry(id).or_insert(line);
                }
                None => new.push((item.start, line)),
            }
        }
    }
    (known, new)
}

/// What a sync changed.
#[derive(Debug, Default, Serialize)]
pub struct Report {
    /// One line per ticket change, for the developer.
    pub changes: Vec<String>,
    /// Whether the board file was written.
    pub written: bool,
    pub file: PathBuf,
    /// Edits that were not applied, and where the copy was kept.
    pub warnings: Vec<String>,
}

/// Applies the board file's edits to the tickets, then writes the board again from the
/// tickets. With no board file yet, it only writes one.
pub fn sync(project: &Project, env: &BTreeMap<String, String>) -> Result<Report> {
    let dir = project.board_dir();
    std::fs::create_dir_all(&dir)?;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(
            &ignore,
            "# A view of the tickets, made by lu boards sync.\n*\n",
        )?;
    }
    let file = project.board_file();
    if !file.exists() {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&file)?;
    }
    let _lock = luuna_fs::acquire(&file).map_err(|e| crate::Error(e.to_string()))?;
    let current = std::fs::read_to_string(&file)?;
    let last = std::fs::read_to_string(project.last_file()).unwrap_or_default();
    let mut seen = Seen::load(&project.seen_file());
    let mut report = Report {
        file: file.clone(),
        ..Report::default()
    };
    if !current.trim().is_empty() && current != last {
        match seen.base(&current) {
            Base::Expired(number) => {
                // Too old to tell its edits from changes made since: keep it aside, apply nothing.
                let aside = dir.join(format!("board.rejected-{number}.md"));
                luuna_fs::write_atomic(&aside, current.as_bytes())
                    .map_err(|e| crate::Error(e.to_string()))?;
                report.warnings.push(format!(
                    "this copy of the board (render {number}) is too old to apply; \
                     nothing was changed and it was kept at {}",
                    aside.display()
                ));
            }
            Base::Found(base) => {
                let base = base.cloned();
                apply(project, &file, &current, base.as_ref(), env, &mut report)?;
            }
        }
    }
    let number = seen.renders.last().map_or(0, |(n, _)| *n);
    let mut fresh = render(project, number)?;
    if fresh != last || seen.renders.is_empty() {
        fresh = render(project, number + 1)?;
        seen.add(number + 1, parse(&fresh).0);
        seen.save(&project.seen_file())?;
    }
    if fresh != current {
        luuna_fs::write_atomic(&file, fresh.as_bytes()).map_err(|e| crate::Error(e.to_string()))?;
        report.written = true;
    }
    if fresh != last {
        luuna_fs::write_atomic(&project.last_file(), fresh.as_bytes())
            .map_err(|e| crate::Error(e.to_string()))?;
    }
    Ok(report)
}

/// Writes the board again after a change made elsewhere, if the project has a board file.
pub fn refresh(project: &Project, env: &BTreeMap<String, String>) -> Result<()> {
    if project.board_file().exists() {
        sync(project, env)?;
    }
    Ok(())
}

/// How many past renders are kept.
const RENDERS_KEPT: usize = 16;

/// The cards of the recent renders, by number.
#[derive(Default, serde::Deserialize, Serialize)]
struct Seen {
    renders: Vec<(u64, BTreeMap<String, Line>)>,
}

impl Seen {
    fn load(path: &Path) -> Seen {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn save(&self, path: &Path) -> Result<()> {
        let text = serde_json::to_string(self).map_err(|e| crate::Error(e.to_string()))?;
        luuna_fs::write_atomic(path, text.as_bytes()).map_err(|e| crate::Error(e.to_string()))
    }

    fn add(&mut self, number: u64, cards: BTreeMap<String, Line>) {
        self.renders.push((number, cards));
        if self.renders.len() > RENDERS_KEPT {
            self.renders.remove(0);
        }
    }

    /// The render a saved board is a copy of, by its `rendered:` number. A file with no
    /// number (written by hand) is compared with the tickets.
    fn base(&self, text: &str) -> Base<'_> {
        let lines = markdown::lines(text);
        let Some(number) = markdown::front_matter(&lines)
            .get("rendered")
            .and_then(|n| n.parse::<u64>().ok())
        else {
            return Base::Found(None);
        };
        match self.renders.iter().find(|(m, _)| *m == number) {
            Some((_, cards)) => Base::Found(Some(cards)),
            None => Base::Expired(number),
        }
    }
}

enum Base<'a> {
    /// The cards the copy was made from (None: compare with the tickets).
    Found(Option<&'a BTreeMap<String, Line>>),
    /// The copy names a render that is no longer kept.
    Expired(u64),
}

fn apply(
    project: &Project,
    file: &Path,
    current: &str,
    base: Option<&BTreeMap<String, Line>>,
    env: &BTreeMap<String, String>,
    report: &mut Report,
) -> Result<()> {
    let (now, new) = parse(current);
    let all = tickets::read(project)?;
    for (id, line) in &now {
        let Some(ticket) = all.iter().find(|t| &t.id == id) else {
            continue;
        };
        // What the copy showed; a card it did not show is compared with the ticket.
        let was = base
            .and_then(|b| b.get(id))
            .cloned()
            .unwrap_or_else(|| Line {
                column: COLUMNS
                    .iter()
                    .find(|(_, s)| *s == ticket.status)
                    .map_or("Open", |(n, _)| *n)
                    .to_string(),
                done: ticket.status == "closed",
                title: ticket.title.clone(),
            });
        let status = if !same_name(&line.column, &was.column) {
            // A box ticked in the same save closes the card wherever it went; a box that
            // was already ticked follows the column.
            tickets::status_of(&line.column).map(|s| {
                if line.done && !was.done && s != "closed" {
                    "closed"
                } else {
                    s
                }
            })
        } else if line.done != was.done {
            Some(if line.done { "closed" } else { "open" })
        } else {
            None
        };
        if let Some(status) = status.filter(|s| *s != ticket.status) {
            tickets::set_status(project, ticket, status, env)?;
            report
                .changes
                .push(format!("{id}: {} -> {status}", ticket.status));
        }
        if line.title != was.title && line.title != ticket.title {
            tickets::rename(project, id, &line.title, env)?;
            report
                .changes
                .push(format!("{id}: retitled \"{}\"", line.title));
        }
    }
    let mut lines = markdown::lines(current);
    for (at, line) in new {
        let column = if line.done {
            "Closed"
        } else {
            line.column.as_str()
        };
        let id = tickets::add(project, column, &line.title, env)?;
        // Mark the line with its ticket at once, so a sync that stops later does not file
        // it again.
        let text = &lines[at];
        let body = markdown::bare(text);
        let end = &text[body.len()..];
        lines[at] = format!("{body} {MARK_OPEN}{id} {MARK_CLOSE}{end}");
        luuna_fs::write_atomic(file, lines.concat().as_bytes())
            .map_err(|e| crate::Error(e.to_string()))?;
        report
            .changes
            .push(format!("{id}: new \"{}\" in {column}", line.title));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_are_read_with_their_markers() {
        let text = "---\nluuna: board\n---\n\n## Open\n\n- [ ] One <!-- lu:a-1 -->\n- [ ] Brand new\n\n## Closed\n\n- [x] Two <!-- lu:a-2 -->\n";
        let (known, new) = parse(text);
        assert_eq!(
            known["a-1"],
            Line {
                column: "Open".into(),
                done: false,
                title: "One".into()
            }
        );
        assert!(known["a-2"].done);
        assert_eq!(
            new,
            [(
                7,
                Line {
                    column: "Open".into(),
                    done: false,
                    title: "Brand new".into()
                }
            )]
        );
    }

    #[test]
    fn cards_under_other_headings_are_left_out() {
        let text = "## Notes

- [ ] Remember milk
- [ ] Old <!-- lu:a-1 -->

## Open

- [ ] Real
";
        let (known, new) = parse(text);
        assert!(known.is_empty());
        assert_eq!(new.len(), 1);
        assert_eq!(new[0].1.title, "Real");
    }
}
