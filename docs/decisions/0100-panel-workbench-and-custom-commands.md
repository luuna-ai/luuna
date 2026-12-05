# ADR 0100: A LazyGit-style panel workbench, configurable layout and the developer's own commands

Date: 2026-12-05. Status: accepted (owner's V2 board: "completely redesign the TUI to look more like LazyGit in neovim so that everything is configurable"). Builds on [ADR 0037](0037-single-rust-terminal-client.md) (one Rust terminal client), [ADR 0074](0074-one-project-per-window.md) (one project per window) and [ADR 0076](0076-one-lu-command-map.md) (one command map); keeps the settings file, its user/project overlay and the keymap of the workbench as they are. The first slice (decision 6) lands the settings and the geometry; the drawing lands after the V1 workbench changes in flight merge.

## Context

The workbench shows one section at a time: a menu line, a header, the section's body, a status line and a footer. Moving between tickets, memory and runs means leaving one to open the other, so nothing relevant to the project is visible at once; the owner's board asks for a home page that shows "everything relevant to all pieces of the project", a roots (intent) section and a git tab beside the repositories, and for the whole TUI to look and behave more like LazyGit inside Neovim, with everything configurable.

LazyGit's shape is well understood: a column of small side panels (status, files, branches, commits, stash), each a list with a number key; a large main pane showing the focused panel's selection; a command log; context-sensitive key hints; a keybindings menu; `customCommands` that put the developer's own commands on keys per panel; and one settings file for layout, theme and keys. Neovim adds modal, home-row navigation and `:` commands, which the workbench already has (`h/j/k/l`, `:` for every command, `?` for help).

The settings file (`tui.json`, user and `.luuna/tui.json` project overlay) already configures keys and colors. Several V1 threads are changing the workbench's sections right now, so a rewrite of the drawing code at the same time would collide with all of them.

## Decision

1. **Two layouts, chosen in settings.** `layout.style` is `classic` (the default, today's workbench unchanged) or `panels`. Nobody's workbench changes until they opt in; once the panel layout has reached parity it becomes the default by amendment.
2. **The panel layout.** The body is a side column of panels and a main pane:
   - **Side panels** are compact lists, top to bottom in `layout.panels` order, chosen from a fixed set: `status`, `project`, `repositories`, `git`, `tickets`, `memory`, `prompts`, `intent` (also spelled `roots`), `runs`, `config`. The default stack is `status, tickets, memory, prompts, runs, repositories`. Number keys focus the n-th panel (they open the n-th section in the classic layout); `tab`/`backtab` cycle focus; `[`/`]` switch a panel's tabs (for example ready, in progress and blocked tickets).
   - **The main pane** shows the focused panel's selection in full: a ticket, a memory record, a run's evidence, a diff. `status` is the home view: project and connection, next plan inputs (memory and prompt that a plan will use), blockers, ready work and the latest run.
   - **The command log** (optional, under the main pane) lists what the workbench ran, including custom commands, with their exit status.
   - **Footer** shows only the keys that work in the focused panel; `?` opens the full list for that panel, as LazyGit's `x` menu does.
   - **Geometry** is pure and tested (`layout::areas`): the side column is `side_width` percent (15 to 60, at least 20 columns); with `expand_focused` the focused panel takes the spare height and the others keep three rows; below `portrait_below` columns (`portrait: auto`), or always with `portrait: always`, the main pane goes under the panels; the log is dropped before the main pane would fall under five rows.
3. **Panels are views over existing state.** Each panel reads the same projections and bridge events the sections already read. No panel adds a runtime route or a domain rule; the `git` panel and the `config` panel are read-only in this decision. Git actions and configuration editing in the workbench are separate decisions (owned by the V1 git and configuration work), and plug in as panels with their own keys.
4. **The developer's own commands.** `commands` is a list of `{key, context, description, command, confirm, output}`:
   - `command` is a program and its arguments, run **without a shell** under the developer's own permissions, like `lu repos exec`. It is never evidence and satisfies no gate; it cannot reach the runtime's token (the workbench removes `LUUNA_API_TOKEN` and `LUUNA_URL` from its environment, as component verbs do, ADR 0076 decision 7).
   - Placeholders `{cwd}`, `{project}`, `{repo}`, `{ticket}`, `{memory}`, `{prompt}`, `{run}` and `{selection}` are replaced by the focused selection. A value is substituted inside one argument and never split, so a selection cannot add arguments or reach a shell. A command whose placeholder has no value is refused before it runs and says what to select. `{{` and `}}` are literal braces.
   - `context` is a panel id or `global`. `confirm` defaults to true and shows the expanded argument list before it runs. `output` is `log` (default), `popup` or `none`.
   - A command is skipped with a status-line warning when its key does not parse, its context is unknown, it has no program, it names an unknown placeholder, its key is already a workbench binding (rebind that under `keys` first) or another command took the key in the same context. The rest still load; the settings file never stops the workbench (unchanged rule of `config.rs`).
5. **One settings file.** `layout` and `commands` join `keys`, `theme` and `keyboard_enhancement` in `tui.json`, with the same project overlay, the same `lu config set` validation (an invalid edit is refused and leaves the file as it was) and `--print-config` printing every layout default.
6. **Slices.**
   1. *This change*: the `layout` and `commands` settings, their validation, placeholder expansion, the geometry and their tests (`crates/luuna-tui/src/layout.rs`), loaded and installed at startup. The workbench still draws the classic layout for every setting.
   2. After the V1 workbench changes merge: draw `style: "panels"` through `layout::areas` with the side panels as list renderers over the existing section state, the main pane reusing each section's detail renderer, focus keys and the per-panel footer; then run custom commands from the bridge with the confirmation and the command log. The tmux audit (`scripts/tui-interactive-audit.mjs`) gains the panel layout at 40, 60, 80 and 120 columns.
   3. Parity and default: every section reachable as a panel, the classic layout kept as `style: "classic"`, then the default flips by amendment.

## Consequences

- The redesign is opt-in and incremental: no current key, section or test changes in slice 1, and the V1 threads' work becomes the panels' content instead of conflicting with it.
- Custom commands put arbitrary programs on keys. That is the developer's own choice in their own settings, with the same host permissions as their shell; the project overlay (`.luuna/tui.json`) can define commands too, so a cloned repository's settings can put a command on a key. Every command confirms by default and shows exactly what will run; a project setting `confirm: false` is honoured only from the user file, not the project overlay (enforced in slice 2, when commands first run).
- The desktop does not gain a panel layout from this decision; it keeps its sidebar shell (ADR 0030).

## Evidence

- `crates/luuna-tui/src/layout.rs` unit tests: defaults validate cleanly and keep `classic`; panel names resolve aliases (`roots`, `orbit`) and report unknown and repeated names; sizes clamp with a warning; landscape geometry gives the focused panel the spare height and a six-row log; narrow terminals stack the main pane under the panels; a short main pane drops the log; placeholders expand inside one argument, keep braces escaped and refuse a missing selection; commands with a bad key, context, program or placeholder, a workbench key or a repeated key are skipped with one warning each.
- `crates/luuna-tui/src/config.rs`: the printed defaults (now with `layout` and `commands`) load without warnings.
