# ADR 0074: The workbench works on the launch folder's project only

Date: 2026-12-01. Status: accepted. Builds on [ADR 0067](0067-repository-store-by-default.md) (records live in the repository). Replaces the terminal half of owner feedback D1 (a project switcher on every view).

## Context

One runtime serves every project a developer registered. The terminal workbench opened on a Home that listed every project ("Luuna (1 of 3)", ↑↓ switches project), and its Needs Attention list mixed in other projects' blockers. Its header said "no project (2 pick one)" until one was chosen. The desktop's Home, Board and Sessions did the same, and Orbit had a project list of its own. The owner asked that opening Luuna in a folder works on that folder's project, with no way to pick another one in the terminal, and that every view in both apps shows only the chosen project's tickets, memory, prompts and runs.

## Decision

1. **The terminal workbench is locked to its launch folder.** On start it reads Home once, unscoped, only to find the project whose checkout holds the folder it was opened in. The deepest checkout wins. A folder above exactly one project's checkouts (a workspace folder) belongs to that project. That read is never shown. Every later read is that project's (`home`, `board` and `runs` are sent with `--project`).
2. **Nothing in the terminal switches projects.** The Projects screen is gone. Its menu entry (2, F3) opens this project. The header shows the project and the folder. A request naming another project is refused before it is sent, and so are `projects`, `register`, `import`, `propose-scaffold` and `scaffold`, which are not offered in the command list. To work on another project, run `lu` in its folder.
3. **A folder with no project shows only how to set it up.** Home says so and `s` starts the setup guide there. A folder above several projects names them and asks for `lu` in one of them. Nothing else is read until the folder resolves, and Home looks it up again on refresh, after setup and after the project is removed.
4. **The desktop shows one project at a time.** The project switcher (top left) chooses it, and the window remembers the choice in the viewer's browser storage between launches. Home, Board and Orbit read and show only that project. Sessions lists that project's runs and the free-form sessions started from Sessions, which the runtime records under no registered project. Until a project is chosen, these views ask for one. The Projects view still lists every registered project, because it is where one is added and chosen.

## Consequences

The workbench can no longer show several projects side by side; that is the point. Commands run from a shell (`lu tickets <project>`, `lu home`) keep naming any project, because a one-shot command names its project explicitly. Records addressed only by their own id (a ticket, run or plan id typed into a form) are not checked against the project; nothing in the workbench lists another project's ids to copy.

## Evidence

- `crates/luuna-tui/src/scope.rs` (unit tests): the deepest checkout wins, a workspace folder above one project resolves to it, above several is ambiguous, and a path that only shares a name prefix is not a parent.
- `crates/luuna-tui/tests/scope.rs`: a folder inside a checkout locks the workbench, Home is re-read with `--project`, and the painted screen holds no other project, blocker, "1 of" or switch hint. A locked workbench refuses another project's records and every cross-project action, and sends `runs`, `board` and memory reads for its project. A folder with no project paints the setup hint and sends no runs or board read.
- `apps/desktop/src/Home.test.tsx`, `Board.test.tsx`, `project-scope.test.ts`: Home and the board read only the chosen project, Sessions keeps only its runs and free-form sessions, and the remembered project is reopened while it is still registered.
