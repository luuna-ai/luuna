//! A project's board as a markdown file, linked into the developer's notes (ADR 0101).
//!
//! Each project's tickets are also a kanban board in plain markdown, `.luuna/board/board.md`
//! (`## Open`, `## In progress`, `## Closed`, one `- [ ] title` line per ticket). The developer
//! names their notes folder once (`lu links vault ~/notes`) and links a project's board into it
//! (`lu links project`), so the board is a note they open and edit in their own editor. Saving
//! it and running `lu boards sync` (luuna.nvim does it on save) turns the edits into ticket
//! changes through the Missions commands, then writes the board again.
//!
//! The board is a view: the tickets stay the record, and the file is git-ignored. Edits are
//! read against the last render, so an older board never undoes a newer ticket change.

pub mod board;
pub mod cli;
pub mod links;
pub mod markdown;
pub mod project;
pub mod tickets;

pub use board::{Board, Card, Column};
pub use links::{Links, Vault};
pub use project::Project;

/// What went wrong, in words for the developer.
#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Error(error.to_string())
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Shorthand for an error with a message.
pub(crate) fn fail<T>(message: impl Into<String>) -> Result<T> {
    Err(Error(message.into()))
}
