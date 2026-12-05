# ADR 0101: A project's board as a markdown file, linked into the developer's notes

Date: 2026-12-05. Status: accepted. Builds on [ADR 0076](0076-one-command-map.md) (one command map) and [ADR 0093](0093-one-lock-and-atomic-write-for-every-store.md) (one lock and atomic write). Keeps [ADR 0074](0074-one-project-per-window.md): nothing here shows two projects at once.

## Context

The owner keeps his notes as a plain markdown folder (his "vault") that he edits in Neovim, with no Obsidian app. He asked to have each project's board in that vault: the board lives in the project, is symbolically linked into the vault, and is edited from his notes, kanban style, with the edits reaching the project's tickets. The terminal and desktop workbench stay one project per window.

Missions tickets live in `.luuna/missions/issues.jsonl`, which must never be hand-edited. A markdown kanban format is already common in editors: `## Column` headings with `- [ ] card` items (kanban.nvim, the Obsidian Kanban plugin).

## Decision

1. **Each project has a board file, made from its tickets.** `.luuna/board/board.md` holds front matter (`luuna: board`, `project`, `rendered: <n>`), a one-line comment on how to edit it, and `## Open`, `## In progress` and `## Closed` with one `- [ ] title <!-- lu:<id> -->` line per ticket (most urgent first; the 20 most recently closed). The folder carries its own `.gitignore` (`*`): the tickets are the record and the board is a view, so it is never committed or merged.
2. **Edits come back as ticket changes.** `lu boards sync` reads the file, turns each edit into a Missions command, then writes the board again. A card moved under another heading takes that column's status. A ticked card closes, and an unticked closed card reopens. A changed title retitles the ticket. A `- [ ] line` without a marker files a new ticket in its column. A deleted line changes nothing, and the ticket comes back on the next write. Unknown headings and other lines are ignored.
3. **Edits are read against the copy they were made on.** Each write is numbered (`rendered:`), and `.luuna/board/.seen.json` keeps the cards of the last 16 writes. A saved board is compared with the write it is a copy of, so a board saved from an old copy does not undo a ticket an agent changed since. The file is changed under its lock and replaced atomically (ADR 0093), which keeps a symbolic link to it intact.
4. **The vault is named once, and a project's board is linked into it.** `lu links vault <folder> [--dir <folder>]` records the notes folder in `~/.config/luuna/links.toml` (`$XDG_CONFIG_HOME`, or `LUUNA_LINKS_FILE`). The file is per person, because it is an absolute path on one machine. `lu links project [--name <n>]`, run in a project, writes the board and puts a symbolic link at `<vault>/<dir>/<project>/board.md` (`dir` defaults to `Projects`). An existing file there is never replaced. `--remove` deletes only a link that `lu links` made, and the folder only if it is empty. `lu links list` shows the vault's project board links.
5. **One project's board, from every client.** `lu boards show|sync|path|move|add|rename|done|reopen` act on the current folder's project, each with `--json`. They change tickets through Missions, then write the board file again if the project has one. luuna.nvim runs `lu boards sync` when a board file is opened or saved, and its kanban view uses these verbs. The terminal and desktop keep their one-project Tickets views.

## Consequences

The owner opens a project's board from his notes like any note, and the tickets follow his edits. Agents and other tools keep working on tickets through Missions, and the board catches up on the next sync. An editor without luuna.nvim needs `lu boards sync` run by hand after saving. Ticket fields other than status and title (priority, labels, description) are not edited through the board file. On Windows, a symbolic link needs Developer Mode or administrator rights, and `lu links project` reports the error when it cannot make one.

## Evidence

- `crates/luuna-boards/src/*` unit tests: board files parse (code fences and archive sections skipped), card markers are read, column names match loosely, the vault round-trips through its file, and a board link never replaces another file and removes only itself.
- `crates/luuna-boards/tests/boards.rs`: the board shows tickets and its verbs change them. Moving, ticking, retitling and adding lines in the file change the tickets; a deleted line changes nothing. An old copy does not undo an agent's change, while moving a card back on the latest copy does reopen it. The vault link is made, edited through, kept across rewrites, refused over a developer's own file, and removed.
- `crates/luuna-tui/src/map.rs` and `tests/command_map.rs`: `boards` and `links` are component groups of the one command map. The command-map and help snapshots were updated.
