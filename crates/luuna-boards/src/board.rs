//! A project's board: its tickets in columns.
use serde::Serialize;

/// One card: one ticket.
#[derive(Clone, Debug, Serialize)]
pub struct Card {
    /// The Missions ticket id: what every card verb takes.
    pub id: String,
    pub title: String,
    pub done: bool,
    /// 0 (critical) to 4 (backlog).
    pub priority: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub assignee: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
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

/// One project's board.
#[derive(Clone, Debug, Serialize)]
pub struct Board {
    /// The project's name (its folder's name).
    pub project: String,
    /// The project folder.
    pub root: std::path::PathBuf,
    /// The board file, `.luuna/board/board.md`, whether or not it exists yet.
    pub file: std::path::PathBuf,
    pub columns: Vec<Column>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_names_match_as_a_person_types_them() {
        assert!(same_name("In progress", "in_progress"));
        assert!(same_name("Done", "done"));
        assert!(!same_name("Done", "Doing"));
    }
}
