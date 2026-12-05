//! Finding every board in the linked folders.
use crate::board::Board;
use crate::links::{Link, Links};
use crate::{markdown, notes, tickets, Result};
use std::path::{Path, PathBuf};

/// Folders never walked: version control, dependencies, build output and editor state.
const SKIP: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "vendor",
    "venv",
    "__pycache__",
];
/// The most notes one link is read for, so a link to a huge folder stays quick.
pub const MAX_FILES: usize = 20_000;
const MAX_DEPTH: usize = 12;

/// Every markdown file under `root`, as paths relative to it, sorted. Hidden folders, the
/// folders in [`SKIP`] and symbolic links are not followed.
pub fn markdown_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk(root, Path::new(""), 0, &mut out);
    out.sort();
    out
}

fn walk(root: &Path, rel: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_DEPTH || out.len() >= MAX_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root.join(rel)) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name_text = name.to_string_lossy();
        if name_text.starts_with('.') {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = rel.join(&name);
        if kind.is_dir() {
            if !SKIP.contains(&name_text.as_ref()) {
                walk(root, &path, depth + 1, out);
            }
        } else if kind.is_file() && name_text.to_ascii_lowercase().ends_with(".md") {
            out.push(path);
            if out.len() >= MAX_FILES {
                return;
            }
        }
    }
}

/// Every board of one link. A note that cannot be read is skipped.
pub fn link_boards(link: &Link, closed_limit: Option<usize>) -> Result<Vec<Board>> {
    let mut boards = Vec::new();
    if link.is_project() {
        boards.push(tickets::board(link, closed_limit)?);
    }
    let files = markdown_files(&link.path);
    let mut board_files = Vec::new();
    for rel in &files {
        if link.cards.iter().any(|c| rel.starts_with(c)) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(link.path.join(rel)) else {
            continue;
        };
        let lines = markdown::lines(&text);
        if markdown::is_board_file(&markdown::front_matter(&lines)) {
            boards.push(notes::board_file(link, rel, &lines));
            board_files.push(rel.clone());
        }
    }
    for dir in &link.cards {
        boards.push(notes::card_folder(link, dir, &files));
    }
    if link.wants_tasks() {
        boards.push(notes::tasks(link, &files, &board_files));
    }
    Ok(boards)
}

/// Every board of every link.
pub fn all_boards(links: &Links, closed_limit: Option<usize>) -> Result<Vec<Board>> {
    let mut boards = Vec::new();
    for link in &links.links {
        if !link.path.is_dir() {
            continue;
        }
        boards.extend(link_boards(link, closed_limit)?);
    }
    Ok(boards)
}

/// The board a person means by `word`: its id, or a unique board whose id ends with it or
/// whose name is it (`work` finds `notes/boards/work.md`).
pub fn find_board(links: &Links, word: &str, closed_limit: Option<usize>) -> Result<Board> {
    // Read only the link the id names when it names one.
    let link_name = word.split(['/', ':']).next().unwrap_or(word);
    let scope: Vec<&Link> = match links.get(link_name) {
        Some(link) => vec![link],
        None => links.links.iter().collect(),
    };
    let mut candidates = Vec::new();
    for link in scope {
        if !link.path.is_dir() {
            continue;
        }
        candidates.extend(link_boards(link, closed_limit)?);
    }
    if let Some(i) = candidates.iter().position(|b| b.id == word) {
        return Ok(candidates.swap_remove(i));
    }
    let folded = word.to_lowercase();
    let matches: Vec<Board> = candidates
        .into_iter()
        .filter(|b| {
            let id = b.id.to_lowercase();
            b.name.to_lowercase() == folded
                || id.ends_with(&format!("/{folded}"))
                || id.ends_with(&format!("/{folded}.md"))
                || id.ends_with(&format!(":{folded}"))
        })
        .collect();
    match matches.len() {
        1 => Ok(matches.into_iter().next().expect("one")),
        0 => crate::fail(format!("no board {word} (lu boards list)")),
        _ => crate::fail(format!(
            "{word} could be {}; use the full id",
            matches
                .iter()
                .map(|b| b.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The board id part of a card id (`<board>#<key>`).
pub fn split_card(card: &str) -> Result<(&str, &str)> {
    match card.rsplit_once('#') {
        Some((board, key)) if !board.is_empty() && !key.is_empty() => Ok((board, key)),
        _ => crate::fail(format!(
            "{card} is not a card id (lu boards show <board> lists them)"
        )),
    }
}
