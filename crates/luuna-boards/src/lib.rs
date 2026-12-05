//! Linked folders and the boards inside them (ADR 0101).
//!
//! A developer links folders once (`lu links add ~/notes`): note folders edited in any editor,
//! and project folders with a `.luuna/` store. Every board in every linked folder can then be
//! listed, shown and edited from one place (`lu boards`), which the Neovim plugin, the terminal
//! and the desktop all call with `--json`.
//!
//! Four board shapes are read, and each is written back in its own shape so nothing else that
//! reads those files breaks:
//!
//! - **Tickets**: a project's `.luuna/missions/` store. Columns are the ticket statuses; every
//!   change goes through the Missions commands (`update`, `create`, `close`).
//! - **Board file**: a markdown file whose front matter has `kanban-plugin:` or `luuna: board`.
//!   Each `## heading` is a column and each top-level list item under it a card. This is the
//!   format kanban.nvim and the Obsidian Kanban plugin use.
//! - **Card folder**: a folder named in the link, where each note is a card and its front
//!   matter's `status:` is its column.
//! - **Tasks**: every loose `- [ ]` / `- [x]` line in the link's other notes, as Open and Done.
//!
//! Writes change only the lines of the card they name, under the file's lock with an atomic
//! replace (ADR 0093), and are refused when the card changed since it was read. Nothing here
//! deletes, renames or moves a note file.

pub mod board;
pub mod cli;
pub mod edit;
pub mod links;
pub mod markdown;
pub mod notes;
pub mod scan;
pub mod tickets;

pub use board::{Board, Card, Column, Shape};
pub use links::{Link, Links};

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
