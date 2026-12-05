//! Boards made of notes: board files, card folders and the Tasks board.
use crate::board::{fingerprint, tags_and_due, Board, Card, Column, Shape};
use crate::links::Link;
use crate::markdown;
use std::path::{Path, PathBuf};

/// A path inside a link as an id part: always `/`-separated.
pub fn slash(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// The key of a card that is lines in a file: its first line number and a fingerprint of its
/// lines.
pub fn line_key(start: usize, text: &str) -> String {
    format!("L{}-{}", start + 1, fingerprint(text))
}

/// A board file's board.
pub fn board_file(link: &Link, rel: &Path, lines: &[String]) -> Board {
    let id = format!("{}/{}", link.name, slash(rel));
    let path = link.path.join(rel);
    let spans = markdown::board_spans(lines);
    let columns = spans
        .columns
        .iter()
        .map(|column| Column {
            name: column.name.clone(),
            hidden: 0,
            cards: column
                .items
                .iter()
                .map(|item| {
                    let text: String = lines[item.start..item.end].concat();
                    let (tags, due) = tags_and_due(&text);
                    let body = lines[item.start + 1..item.end]
                        .iter()
                        .map(|l| markdown::bare(l).trim_start())
                        .collect::<Vec<_>>()
                        .join("\n");
                    Card {
                        id: format!("{id}#{}", line_key(item.start, &text)),
                        title: item.title.clone(),
                        done: item.done,
                        file: path.clone(),
                        line: item.start + 1,
                        tags,
                        due,
                        ticket: None,
                        priority: None,
                        kind: None,
                        assignee: None,
                        body,
                    }
                })
                .collect(),
        })
        .collect();
    let name = rel
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    Board {
        id,
        link: link.name.clone(),
        name: markdown::title(lines).unwrap_or(name),
        shape: Shape::BoardFile,
        path,
        columns,
    }
}

/// The name a card folder's note without a status is shown under.
pub const NO_STATUS: &str = "No status";

/// A card folder's board: each note directly or deeper in `dir` is a card.
pub fn card_folder(link: &Link, dir: &str, files: &[PathBuf]) -> Board {
    let id = format!("{}/{}", link.name, dir.trim_end_matches('/'));
    let mut columns: Vec<Column> = link
        .columns
        .iter()
        .map(|name| Column {
            name: name.clone(),
            cards: Vec::new(),
            hidden: 0,
        })
        .collect();
    let mut extra: Vec<Column> = Vec::new();
    for rel in files.iter().filter(|f| f.starts_with(dir)) {
        let path = link.path.join(rel);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let lines = markdown::lines(&text);
        let fm = markdown::front_matter(&lines);
        let status = fm
            .get("status")
            .filter(|s| !s.is_empty())
            .unwrap_or(NO_STATUS)
            .to_string();
        let stem = rel
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let title = fm
            .get("title")
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .or_else(|| markdown::title(&lines))
            .unwrap_or(stem);
        let (mut tags, mut due) = tags_and_due(&title);
        if let Some(d) = fm.get("due").filter(|d| d.len() == 10) {
            due = Some(d.to_string());
        }
        if let Some(t) = fm.get("tags").filter(|t| !t.is_empty()) {
            tags.extend(
                t.trim_matches(['[', ']'])
                    .split(',')
                    .map(|s| {
                        s.trim()
                            .trim_matches(['"', '\''])
                            .trim_start_matches('#')
                            .to_string()
                    })
                    .filter(|s| !s.is_empty()),
            );
        }
        let within = rel.strip_prefix(dir).unwrap_or(rel);
        let card = Card {
            id: format!("{id}#{}", slash(within)),
            title,
            done: matches!(
                status.to_lowercase().as_str(),
                "done" | "closed" | "complete" | "completed"
            ),
            file: path,
            line: 0,
            tags,
            due,
            ticket: None,
            priority: None,
            kind: None,
            assignee: None,
            body: String::new(),
        };
        match columns
            .iter_mut()
            .chain(extra.iter_mut())
            .find(|c| c.name == status)
        {
            Some(column) => column.cards.push(card),
            None => extra.push(Column {
                name: status,
                cards: vec![card],
                hidden: 0,
            }),
        }
    }
    extra.sort_by(|a, b| {
        (a.name == NO_STATUS)
            .cmp(&(b.name == NO_STATUS))
            .then(a.name.cmp(&b.name))
    });
    columns.extend(extra);
    Board {
        id,
        link: link.name.clone(),
        name: dir
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(dir)
            .to_string(),
        shape: Shape::CardFolder,
        path: link.path.join(dir),
        columns,
    }
}

/// The two columns of a Tasks board.
pub const OPEN: &str = "Open";
pub const DONE: &str = "Done";

/// A link's Tasks board: every checkbox line outside its board files and card folders.
pub fn tasks(link: &Link, files: &[PathBuf], board_files: &[PathBuf]) -> Board {
    let id = format!("{}:tasks", link.name);
    let mut open = Column {
        name: OPEN.into(),
        cards: Vec::new(),
        hidden: 0,
    };
    let mut done = Column {
        name: DONE.into(),
        cards: Vec::new(),
        hidden: 0,
    };
    for rel in files {
        if board_files.contains(rel) || link.cards.iter().any(|c| rel.starts_with(c)) {
            continue;
        }
        let path = link.path.join(rel);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let lines = markdown::lines(&text);
        for (i, ticked, title) in markdown::checkboxes(&lines) {
            let (tags, due) = tags_and_due(&title);
            let card = Card {
                id: format!("{id}#{}:{}", slash(rel), line_key(i, &lines[i])),
                title,
                done: ticked,
                file: path.clone(),
                line: i + 1,
                tags,
                due,
                ticket: None,
                priority: None,
                kind: None,
                assignee: None,
                body: String::new(),
            };
            if ticked {
                done.cards.push(card)
            } else {
                open.cards.push(card)
            }
        }
    }
    Board {
        id,
        link: link.name.clone(),
        name: "Tasks".into(),
        shape: Shape::Tasks,
        path: link.path.clone(),
        columns: vec![open, done],
    }
}
