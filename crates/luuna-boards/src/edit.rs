//! Changing cards and columns, each in its board's own shape.
//!
//! A note is changed under its lock (`<file>.lock`, ADR 0093): read, change only the lines of
//! the card named, replace the file atomically. A card is named by its line and a fingerprint
//! of its text; if the line no longer holds that text and no other card in the file does
//! either, the write is refused and the board must be read again.
use crate::board::{fingerprint, same_name, Board, Shape};
use crate::links::{safe_relative, Link, Links};
use crate::markdown::{self, bare, ending};
use crate::notes::{self, DONE, NO_STATUS, OPEN};
use crate::scan::{find_board, split_card};
use crate::{fail, tickets, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One change.
#[derive(Clone, Debug)]
pub enum Change {
    /// Move a card to a column (a ticket's status, a note's `status:`, a checkbox).
    Move { column: String },
    /// Give a card a new title, keeping everything else.
    Rename { title: String },
    /// Mark a card done, or (`false`) not done.
    Done(bool),
}

/// Applies `change` to the card `card`; returns the card's id afterwards (a moved line card has
/// a new line number).
pub fn card(
    links: &Links,
    card: &str,
    change: &Change,
    env: &BTreeMap<String, String>,
) -> Result<String> {
    let (board_id, key) = split_card(card)?;
    let board = find_board(links, board_id, None)?;
    let link = link_of(links, &board)?;
    match board.shape {
        Shape::Tickets => {
            match change {
                Change::Move { column } => tickets::move_to(link, key, column, env)?,
                Change::Rename { title } => tickets::rename(link, key, title, env)?,
                Change::Done(true) => tickets::move_to(link, key, "closed", env)?,
                Change::Done(false) => tickets::move_to(link, key, "open", env)?,
            }
            Ok(format!("{}#{key}", board.id))
        }
        Shape::BoardFile => board_file_card(link, &board, key, change),
        Shape::Tasks => task_card(link, &board, key, change),
        Shape::CardFolder => folder_card(link, &board, key, change),
    }
}

/// Adds a card titled `title` to `column` of `board`; returns its id.
pub fn add(
    links: &Links,
    board: &str,
    column: &str,
    title: &str,
    env: &BTreeMap<String, String>,
) -> Result<String> {
    let title = one_line(title)?;
    let board = find_board(links, board, None)?;
    let link = link_of(links, &board)?;
    match board.shape {
        Shape::Tickets => Ok(format!(
            "{}#{}",
            board.id,
            tickets::add(link, column, &title, env)?
        )),
        Shape::BoardFile => {
            let target = board
                .column(column)
                .map_or_else(|| fail(format!("{} has no column {column}", board.id)), Ok)?
                .name
                .clone();
            let start = with_file(link, &board.path, |lines| {
                let spans = markdown::board_spans(lines);
                let col = spans
                    .columns
                    .iter()
                    .find(|c| c.name == target)
                    .expect("column exists");
                let at = insert_point(lines, col);
                let nl = ending(lines);
                insert(lines, at, vec![format!("- [ ] {title}{nl}")]);
                Ok(at)
            })?;
            let text = std::fs::read_to_string(&board.path)?;
            let lines = markdown::lines(&text);
            Ok(format!(
                "{}#{}",
                board.id,
                notes::line_key(start, &lines[start])
            ))
        }
        Shape::Tasks => {
            let done = if same_name(column, OPEN) {
                false
            } else if same_name(column, DONE) {
                true
            } else {
                return fail("tasks have the columns Open and Done");
            };
            let inbox = link.inbox();
            if !safe_relative(inbox) {
                return fail(format!("the link's inbox {inbox} is not a file inside it"));
            }
            let path = link.path.join(inbox);
            if !path.exists() {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)?;
            }
            let at = with_file(link, &path, |lines| {
                let nl = ending(lines);
                if let Some(last) = lines.last_mut() {
                    if !last.ends_with('\n') {
                        last.push_str(nl);
                    }
                }
                lines.push(format!("- [{}] {title}{nl}", if done { "x" } else { " " }));
                Ok(lines.len() - 1)
            })?;
            let lines = markdown::lines(&std::fs::read_to_string(&path)?);
            Ok(format!(
                "{}#{}:{}",
                board.id,
                inbox,
                notes::line_key(at, &lines[at])
            ))
        }
        Shape::CardFolder => {
            if column == NO_STATUS {
                return fail("give the new card a status");
            }
            let slug = slug(&title);
            let mut name = format!("{slug}.md");
            let mut n = 2;
            while board.path.join(&name).exists() {
                name = format!("{slug}-{n}.md");
                n += 1;
            }
            let path = board.path.join(&name);
            inside(link, &board.path)?;
            let content = format!(
                "---\nstatus: {}\n---\n\n# {title}\n",
                markdown::yaml_scalar(column)
            );
            use std::io::Write as _;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?
                .write_all(content.as_bytes())?;
            Ok(format!("{}#{name}", board.id))
        }
    }
}

/// Adds a column to a board file.
pub fn add_column(links: &Links, board: &str, name: &str) -> Result<()> {
    let name = one_line(name)?;
    let board = find_board(links, board, None)?;
    let link = link_of(links, &board)?;
    if board.shape != Shape::BoardFile {
        return fail(match board.shape {
            Shape::CardFolder => {
                "a card folder's columns are its statuses: move a card to the new one"
            }
            _ => "only board files have columns you can add",
        });
    }
    if board.column(&name).is_some() {
        return fail(format!("{} already has a column {name}", board.id));
    }
    with_file(link, &board.path, |lines| {
        let spans = markdown::board_spans(lines);
        let nl = ending(lines);
        let mut at = spans.end;
        // Before the trailing blank lines of the board part.
        while at > 0
            && bare(&lines[at - 1]).trim().is_empty()
            && at > markdown::front_matter(lines).body_start()
        {
            at -= 1;
        }
        if at > 0 && !lines[at - 1].ends_with('\n') {
            lines[at - 1].push_str(nl);
        }
        let mut new = Vec::new();
        if at > 0 {
            new.push(nl.to_string());
        }
        new.push(format!("## {name}{nl}"));
        new.push(nl.to_string());
        insert(lines, at, new);
        Ok(())
    })
}

/// Renames a board file's column.
pub fn rename_column(links: &Links, board: &str, from: &str, to: &str) -> Result<()> {
    let to = one_line(to)?;
    let board = find_board(links, board, None)?;
    let link = link_of(links, &board)?;
    if board.shape != Shape::BoardFile {
        return fail("only board files have columns you can rename");
    }
    let from = board
        .column(from)
        .map_or_else(|| fail(format!("{} has no column {from}", board.id)), Ok)?
        .name
        .clone();
    with_file(link, &board.path, |lines| {
        let spans = markdown::board_spans(lines);
        let col = spans
            .columns
            .iter()
            .find(|c| c.name == from)
            .expect("column exists");
        let nl = if lines[col.heading].ends_with("\r\n") {
            "\r\n"
        } else if lines[col.heading].ends_with('\n') {
            "\n"
        } else {
            ""
        };
        lines[col.heading] = format!("## {to}{nl}");
        Ok(())
    })
}

fn link_of<'a>(links: &'a Links, board: &Board) -> Result<&'a Link> {
    links
        .get(&board.link)
        .map_or_else(|| fail(format!("no link {}", board.link)), Ok)
}

fn one_line(text: &str) -> Result<String> {
    let text = text.trim();
    if text.is_empty() || text.contains(['\n', '\r']) {
        return fail("a title is one line of text");
    }
    Ok(text.to_string())
}

fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 60 {
            break;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "card".into()
    } else {
        out
    }
}

/// Refuses a path that leaves the link's folder (through `..` or a symbolic link).
fn inside(link: &Link, path: &Path) -> Result<PathBuf> {
    let root = link.path.canonicalize()?;
    let real = path
        .canonicalize()
        .map_err(|e| crate::Error(format!("{}: {e}", path.display())))?;
    if !real.starts_with(&root) {
        return fail(format!(
            "{} is outside the link {}",
            path.display(),
            link.name
        ));
    }
    Ok(real)
}

/// Reads `path` under its lock, lets `change` edit its lines, and writes it back when they
/// changed.
fn with_file<T>(
    link: &Link,
    path: &Path,
    change: impl FnOnce(&mut Vec<String>) -> Result<T>,
) -> Result<T> {
    let real = inside(link, path)?;
    if !real.is_file() {
        return fail(format!("{} is not a file", path.display()));
    }
    let _lock = luuna_fs::acquire(&real).map_err(|e| crate::Error(e.to_string()))?;
    let before = std::fs::read_to_string(&real)?;
    let mut lines = markdown::lines(&before);
    let out = change(&mut lines)?;
    let after = lines.concat();
    if after != before {
        luuna_fs::write_atomic(&real, after.as_bytes()).map_err(|e| crate::Error(e.to_string()))?;
    }
    Ok(out)
}

fn insert(lines: &mut Vec<String>, at: usize, new: Vec<String>) {
    let at = at.min(lines.len());
    if at > 0 && at == lines.len() && !lines[at - 1].ends_with('\n') {
        let nl = ending(lines);
        lines[at - 1].push_str(nl);
    }
    lines.splice(at..at, new);
}

/// Where a new or moved card goes in a column: after its last card, else under the heading
/// and the blank line that follows it.
fn insert_point(lines: &[String], col: &markdown::ColumnSpan) -> usize {
    if let Some(last) = col.items.last() {
        return last.end;
    }
    let next = col.heading + 1;
    if next < col.end && bare(&lines[next]).trim().is_empty() {
        next + 1
    } else {
        next
    }
}

/// Parses `L<n>-<fingerprint>`.
fn line_key(key: &str) -> Result<(usize, &str)> {
    let parsed = key
        .strip_prefix('L')
        .and_then(|k| k.split_once('-'))
        .and_then(|(n, fp)| {
            n.parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .map(|n| (n - 1, fp))
        });
    parsed.map_or_else(|| fail(format!("{key} is not a card key")), Ok)
}

const CHANGED: &str = "the card changed since the board was read; read the board again";

fn board_file_card(link: &Link, board: &Board, key: &str, change: &Change) -> Result<String> {
    let (line, fp) = line_key(key)?;
    let target_column = match change {
        Change::Move { column } => Some(
            board
                .column(column)
                .map_or_else(|| fail(format!("{} has no column {column}", board.id)), Ok)?
                .name
                .clone(),
        ),
        _ => None,
    };
    let start = with_file(link, &board.path, |lines| {
        let spans = markdown::board_spans(lines);
        let items: Vec<_> = spans.columns.iter().flat_map(|c| c.items.iter()).collect();
        let print = |s: usize, e: usize| fingerprint(&lines[s..e].concat());
        let item = items
            .iter()
            .find(|i| i.start == line && print(i.start, i.end) == fp)
            .copied()
            .or_else(|| {
                let same: Vec<_> = items
                    .iter()
                    .filter(|i| print(i.start, i.end) == fp)
                    .collect();
                if same.len() == 1 {
                    Some(*same[0])
                } else {
                    None
                }
            })
            .cloned()
            .map_or_else(|| fail(CHANGED), Ok)?;
        match change {
            Change::Move { .. } => {
                let target = target_column.as_deref().expect("move has a column");
                let card: Vec<String> = lines.drain(item.start..item.end).collect();
                let spans = markdown::board_spans(lines);
                let col = spans
                    .columns
                    .iter()
                    .find(|c| c.name == target)
                    .expect("column exists");
                let at = insert_point(lines, col);
                let mut card = card;
                if let Some(last) = card.last_mut() {
                    if !last.ends_with('\n') {
                        last.push_str(ending(lines));
                    }
                }
                insert(lines, at, card);
                Ok(at)
            }
            Change::Rename { title } => {
                let title = one_line(title)?;
                let first = &lines[item.start];
                let nl = &first[bare(first).len()..];
                let text = bare(first);
                let keep = text.len() - item.title.len();
                lines[item.start] = format!("{} {title}{nl}", text[..keep].trim_end());
                Ok(item.start)
            }
            Change::Done(done) => {
                lines[item.start] = set_box(&lines[item.start], *done);
                Ok(item.start)
            }
        }
    })?;
    let lines = markdown::lines(&std::fs::read_to_string(&board.path)?);
    let spans = markdown::board_spans(&lines);
    let item = spans
        .columns
        .iter()
        .flat_map(|c| c.items.iter())
        .find(|i| i.start == start)
        .map_or_else(
            || fail("the card was written but cannot be found again"),
            Ok,
        )?;
    Ok(format!(
        "{}#{}",
        board.id,
        notes::line_key(start, &lines[item.start..item.end].concat())
    ))
}

/// A list item's line with its checkbox ticked or cleared (one is added when it has none).
fn set_box(line: &str, done: bool) -> String {
    let text = bare(line);
    let nl = &line[text.len()..];
    let indent = &text[..text.len() - text.trim_start().len()];
    let body = text.trim_start();
    let bullet = &body[..2.min(body.len())];
    let rest = body.get(2..).unwrap_or("");
    let mark = if done { "[x]" } else { "[ ]" };
    let rest = if rest.starts_with("[ ]") || rest.starts_with("[x]") || rest.starts_with("[X]") {
        format!("{mark}{}", &rest[3..])
    } else {
        format!("{mark} {rest}")
    };
    format!("{indent}{bullet}{rest}{nl}")
}

fn task_card(link: &Link, board: &Board, key: &str, change: &Change) -> Result<String> {
    let (rel, line_part) = key
        .rsplit_once(':')
        .map_or_else(|| fail(format!("{key} is not a task key")), Ok)?;
    if !safe_relative(rel) {
        return fail(format!("{rel} is not a note inside the link"));
    }
    let (line, fp) = line_key(line_part)?;
    let done = match change {
        Change::Move { column } if same_name(column, OPEN) => Some(false),
        Change::Move { column } if same_name(column, DONE) => Some(true),
        Change::Move { .. } => return fail("tasks have the columns Open and Done"),
        Change::Done(d) => Some(*d),
        Change::Rename { .. } => None,
    };
    let path = link.path.join(rel);
    let at = with_file(link, &path, |lines| {
        let boxes = markdown::checkboxes(lines);
        let found = boxes
            .iter()
            .find(|(i, _, _)| *i == line && fingerprint(&lines[*i]) == fp)
            .or_else(|| {
                let same: Vec<_> = boxes
                    .iter()
                    .filter(|(i, _, _)| fingerprint(&lines[*i]) == fp)
                    .collect();
                if same.len() == 1 {
                    Some(same[0])
                } else {
                    None
                }
            })
            .cloned()
            .map_or_else(|| fail(CHANGED), Ok)?;
        let (i, _, old) = found;
        match (change, done) {
            (_, Some(d)) => lines[i] = set_box(&lines[i], d),
            (Change::Rename { title }, None) => {
                let title = one_line(title)?;
                let text = bare(&lines[i]).to_string();
                let nl = lines[i][text.len()..].to_string();
                lines[i] = format!("{}{title}{nl}", &text[..text.len() - old.len()]);
            }
            _ => unreachable!(),
        }
        Ok(i)
    })?;
    let lines = markdown::lines(&std::fs::read_to_string(&path)?);
    Ok(format!(
        "{}#{rel}:{}",
        board.id,
        notes::line_key(at, &lines[at])
    ))
}

fn folder_card(link: &Link, board: &Board, key: &str, change: &Change) -> Result<String> {
    if !safe_relative(key) {
        return fail(format!("{key} is not a note in {}", board.id));
    }
    let path = board.path.join(key);
    let (field, value) = match change {
        Change::Move { column } => {
            if column == NO_STATUS || one_line(column).is_err() {
                return fail("move the card to a named status");
            }
            ("status", column.trim().to_string())
        }
        Change::Rename { title } => ("title", one_line(title)?),
        Change::Done(done) => {
            let wanted: &[&str] = if *done {
                &["done", "closed", "complete", "completed"]
            } else {
                &["todo", "to do", "open", "backlog"]
            };
            let column = board
                .columns
                .iter()
                .find(|c| wanted.iter().any(|w| same_name(&c.name, w)))
                .map_or_else(
                    || {
                        fail(format!(
                            "{} has no {} column; move the card instead",
                            board.id, wanted[0]
                        ))
                    },
                    Ok,
                )?;
            ("status", column.name.clone())
        }
    };
    with_file(link, &path, |lines| {
        let fm = markdown::front_matter(lines);
        let nl = ending(lines);
        let line = format!("{field}: {}{nl}", markdown::yaml_scalar(&value));
        match (fm.line_of(field), fm.close) {
            (Some(i), _) => lines[i] = line,
            (None, Some(close)) => insert(lines, close, vec![line]),
            (None, None) => insert(lines, 0, vec![format!("---{nl}"), line, format!("---{nl}")]),
        }
        Ok(())
    })?;
    Ok(format!("{}#{key}", board.id))
}

#[cfg(test)]
mod tests {
    use super::set_box;

    #[test]
    fn checkboxes_are_set_in_place() {
        assert_eq!(set_box("- [ ] a\n", true), "- [x] a\n");
        assert_eq!(set_box("  * [X] a\r\n", false), "  * [ ] a\r\n");
        assert_eq!(set_box("- plain", true), "- [x] plain");
    }
}
