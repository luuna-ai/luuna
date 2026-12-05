//! The one model every board shape is read into.
use serde::Serialize;
use std::path::PathBuf;

/// Which kind of board this is, and so how it is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    /// A project's `.luuna/missions/` tickets.
    Tickets,
    /// One markdown file: `## heading` columns, list-item cards.
    BoardFile,
    /// A folder of notes, each a card, grouped by front matter `status:`.
    CardFolder,
    /// Loose checkboxes across the link's notes.
    Tasks,
}

impl Shape {
    pub fn word(self) -> &'static str {
        match self {
            Shape::Tickets => "tickets",
            Shape::BoardFile => "board file",
            Shape::CardFolder => "card folder",
            Shape::Tasks => "tasks",
        }
    }
}

/// One card.
#[derive(Clone, Debug, Serialize)]
pub struct Card {
    /// `<board id>#<key>`: what every card verb takes.
    pub id: String,
    pub title: String,
    pub done: bool,
    /// The file that holds the card, and the 1-based line it starts on (0 for a ticket or a
    /// whole note).
    pub file: PathBuf,
    pub line: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    /// Tickets only: the Missions id, priority (0 critical to 4 backlog), type and assignee.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// Lines under the card's first line (board files), as written.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub body: String,
}

/// One column and its cards, in order.
#[derive(Clone, Debug, Serialize)]
pub struct Column {
    pub name: String,
    pub cards: Vec<Card>,
    /// Cards left out of `cards` (closed tickets past the most recent ones).
    #[serde(skip_serializing_if = "is_zero")]
    pub hidden: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// One board.
#[derive(Clone, Debug, Serialize)]
pub struct Board {
    /// `<link>/<path in the link>` (`notes/boards/work.md`), `<link>/tickets` or `<link>/tasks`.
    pub id: String,
    pub link: String,
    pub name: String,
    pub shape: Shape,
    /// The board file, card folder, store or link folder.
    pub path: PathBuf,
    pub columns: Vec<Column>,
}

impl Board {
    pub fn card(&self, id: &str) -> Option<&Card> {
        self.columns
            .iter()
            .flat_map(|c| c.cards.iter())
            .find(|c| c.id == id)
    }

    pub fn card_count(&self) -> usize {
        self.columns.iter().map(|c| c.cards.len() + c.hidden).sum()
    }

    /// The column whose name matches `name`, ignoring case, spaces, `-` and `_`.
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|c| same_name(&c.name, name))
    }
}

/// Whether two column names are the same to a person: case, spaces, `-` and `_` ignored.
pub fn same_name(a: &str, b: &str) -> bool {
    let fold = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
            .flat_map(char::to_lowercase)
            .collect()
    };
    fold(a) == fold(b)
}

/// A short, stable fingerprint of some text (FNV-1a, 24 bits as 6 hex digits). Card keys carry
/// it so a write can tell that the card it names is still the card that was read.
pub fn fingerprint(text: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in text.trim_end().bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{:06x}", hash & 0x00ff_ffff)
}

/// Tags (`#word`) and a due date (`@{2026-12-05}`, `@2026-12-05` or `📅 2026-12-05`) in a
/// card's text.
pub fn tags_and_due(text: &str) -> (Vec<String>, Option<String>) {
    let mut tags = Vec::new();
    let mut due = None;
    let words: Vec<&str> = text.split_whitespace().collect();
    for (i, word) in words.iter().enumerate() {
        if let Some(tag) = word.strip_prefix('#') {
            let tag = tag.trim_end_matches(|c: char| {
                !c.is_alphanumeric() && c != '-' && c != '_' && c != '/'
            });
            if !tag.is_empty() && !tag.chars().all(|c| c.is_ascii_digit()) {
                tags.push(tag.to_string());
            }
        } else if let Some(rest) = word.strip_prefix('@') {
            let rest = rest.trim_start_matches('{').trim_end_matches('}');
            if is_date(rest) {
                due = Some(rest.to_string());
            }
        } else if *word == "📅" {
            if let Some(next) = words.get(i + 1).filter(|w| is_date(w)) {
                due = Some((*next).to_string());
            }
        }
    }
    (tags, due)
}

fn is_date(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_and_dates_are_read_from_card_text() {
        let (tags, due) = tags_and_due("Ship it #work #p1 @{2026-12-24} ok");
        assert_eq!(tags, ["work", "p1"]);
        assert_eq!(due.as_deref(), Some("2026-12-24"));
        let (_, due) = tags_and_due("Pay rent 📅 2027-01-01");
        assert_eq!(due.as_deref(), Some("2027-01-01"));
        let (tags, due) = tags_and_due("Issue #123 @someone");
        assert!(tags.is_empty() && due.is_none());
    }

    #[test]
    fn column_names_match_as_a_person_types_them() {
        assert!(same_name("In progress", "in_progress"));
        assert!(same_name("Done", "done"));
        assert!(!same_name("Done", "Doing"));
    }
}
