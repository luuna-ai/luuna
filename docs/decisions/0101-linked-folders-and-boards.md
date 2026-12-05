# ADR 0101: Linked folders and every board in them

Date: 2026-12-05. Status: accepted (engine). Builds on [ADR 0076](0076-one-command-map.md) (one command map) and [ADR 0093](0093-one-lock-and-atomic-write-for-every-store.md) (one lock and atomic write). How far the workbench shows boards across projects, against [ADR 0074](0074-one-project-per-window.md), is decided separately.

## Context

The owner keeps notes as plain markdown folders that he edits in Neovim (no Obsidian app), and works on several Luuna projects. He asked to "link" those note folders and project folders so that, from Neovim first and then from `lu`, the terminal and the desktop, he can see and edit every board and ticket he owns in one place, like a kanban board inside Neovim.

Markdown boards already have common shapes that editors read and write: a board file with `## Column` headings and `- [ ] card` items (kanban.nvim, the Obsidian Kanban plugin), a folder of notes grouped by a front-matter property (Obsidian Bases kanban), and loose checkboxes. Luuna's own tickets live in each project's `.luuna/missions/`.

## Decision

1. **A link is a folder, kept per person.** `lu links add <folder> [--name] [--cards <subfolder>]… [--tasks|--no-tasks]`, `lu links list`, `lu links remove <name>`. Links live in `~/.config/luuna/links.toml` (`$XDG_CONFIG_HOME`, or `LUUNA_LINKS_FILE`), never in a repository, because they are absolute paths on one machine. Overlapping links are refused so no board is listed twice. Removing a link touches no file. The project around the current folder is always included without a link.
2. **Four board shapes, each written back in its own shape** (`crates/luuna-boards`):
   - *Tickets*: a linked folder with `.luuna/missions/`. Columns Open, In progress and Closed (the 20 most recently updated closed tickets unless `--all`). Every change is a Missions command (`update --status`, `update --title`, `create`, `close`), exactly what `lu tickets` does.
   - *Board file*: a markdown file whose front matter has `kanban-plugin:` or `luuna: board`. Each `## heading` is a column, each top-level list item under it a card with its indented lines. Everything from an `***` line or a `%% kanban:settings` block on is kept as it is.
   - *Card folder*: each note under a `--cards` subfolder is a card; its front matter `status:` is its column and `title:` (or its first `# heading`, or its file name) its title.
   - *Tasks*: every `- [ ]` / `- [x]` line in the link's other notes (outside code fences), as Open and Done. New tasks go to the link's `inbox` file (`inbox.md` by default). On by default for note folders, off for project folders.
3. **One command group for every client.** `lu boards list|show|find|move|add|rename|done|reopen|column-add|column-rename`, each with `--json`. A board is named by its id (`notes/boards/work.md`, `notes/projects`, `notes:tasks`, `app:tickets`) or a unique end of one (`work`). A card id is `<board>#<key>`: the ticket id, the note's path in its card folder, or `L<line>-<fingerprint>` of the card's lines. Neovim, the terminal and the desktop call these verbs; none of them parses a note itself.
4. **Writes are line-local and refuse stale cards.** A note is changed under its `<file>.lock` and replaced atomically (ADR 0093). Only the named card's lines change; every other byte comes back as it was. When a card's line no longer holds the text that was read and no other card in the file does either, the write is refused and the board must be read again. Paths that leave the link, through `..` or a symbolic link, are refused, and folder walks skip hidden folders, symbolic links and dependency or build folders. Nothing deletes, renames or moves a note file; adding a card to a card folder creates a new note and never overwrites one.
5. **Notes stay private to the person.** Linked notes are never sent to an agent or a model provider by this feature, and note folders are never auto-committed (only `.luuna/` stores keep ADR 0068's auto-commit).

## Consequences

Boards written by other tools keep working, and a board can be edited by hand and through Luuna interchangeably. The fingerprint keys mean a client must re-read a board after someone else edits it, which the Neovim plugin does on every write. Large note folders are read in full on each `lu boards` call (capped at 20,000 notes per link); a cache can come later if that is slow. The Neovim board view, and any terminal or desktop Boards view, are separate changes on top of these verbs.

## Evidence

- `crates/luuna-boards/src/*` unit tests: board files, checkboxes and front matter are parsed (code fences and archive sections skipped), tags and due dates read, checkboxes set in place, links round-trip and overlapping or unsafe links refused.
- `crates/luuna-boards/tests/boards.rs`: a notes folder shows its board file, card folder and Tasks board; moving a card away and back gives back the same bytes; a stale card is refused while an unrelated edit is not; rename, add, done, column add and rename touch only their lines; task and card-note edits; a project's tickets are a board changed through Missions; links are listed and removed without touching files.
- `crates/luuna-tui/src/map.rs`: `boards` and `links` are component groups of the one command map, and its tests hold.
