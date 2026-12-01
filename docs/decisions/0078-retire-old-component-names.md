# ADR 0078: Retire every old component command name

Date: 2026-12-01. Status: accepted (owner's request in the project thread; the owner chose "remove every old name" over keeping the program names hooks call). Amends [ADR 0076](0076-one-lu-command-map.md) decision 6, [ADR 0077](0077-store-commits-and-full-lu-reach.md) decision 4, the component names of [ADR 0053](0053-native-component-runtime.md), and the exact-port rule for Atlas's generated text.

## Context

After ADR 0077 every Missions, Atlas and Beacon job a developer uses is reachable as `lu tickets`, `lu memory` or `lu prompts`. The owner asked whether the old component commands can now be deleted. ADR 0076 had kept them hidden: `lu missions|atlas|beacon …`, the program names `luuna-missions`, `luuna-atlas`, `luuna-beacon` and `lbc`, and the short aliases `lms`, `lm`, `seeds`, `lat`, `la`, `mulch`, `lb`, `canopy`, all links to the one executable.

Some of these names were written into files that outlive a release, and agents read them:

- `lu tickets setup claude` installed Claude Code hooks running `luuna-missions guard` and `luuna-missions prime --compact`; `lu memory setup claude` installed `luuna-atlas hook` and `luuna-atlas prime`.
- The sections the components write into CLAUDE.md and AGENTS.md, their prime output, their refusals and their usage errors told agents to run `luuna-missions …`, `luuna-atlas …` or `lbc …`.
- A few component jobs had no `lu` verb: Missions `create` and `migrate-from-beads`, Beacon `render`, and the hook handlers Missions `guard` and Atlas `hook`.

## Decision

1. **Every old name is removed.** `lu missions|atlas|beacon …`, the short aliases, and `luuna-missions`, `luuna-atlas`, `luuna-beacon` and `lbc` (as installed links and as the first word after `lu`) run nothing. Each prints which group replaced it (`` `luuna-atlas` was removed: its commands are now `lu memory <verb>` ``). The four program names exit 1 and add that an out-of-date agent hook should be replaced by running `lu tickets setup claude` and `lu memory setup claude` again; 1 is a non-blocking hook error for Claude Code, where 2 would block the agent's tool call. The other names are usage errors and exit 2.
2. **The remaining jobs get verbs.** `lu tickets new-issue` (Missions `create`, writing straight to the store, while `lu tickets create` stays the runtime's), `lu tickets import-beads` (`migrate-from-beads`), `lu tickets guard` and `lu memory hook` (the hook handlers), and `lu prompts resolve` (Beacon `render`; `lu prompts render` stays the runtime's). The components' `upgrade` and `completions` stay without a verb: both are about the old standalone programs.
3. **Generated text names `lu` verbs.** Hooks, prime output, onboarding sections, refusals, usage errors and hints in the three components now say `lu tickets …`, `lu memory …` or `lu prompts …`, with the verb `lu` uses where the component's own word differs (`show` → `show-issue`, `list` → `query`, `plan` → `breakdown`, `tpl` → `issue-templates`, `add` → `add-domain`, `ready` → `recent`, `render` → `resolve`). Each component's own help page keeps its program name, because `lu` rewrites those pages for its verbs. Store layout, file markers (`<!-- luuna-atlas:start -->`), commit message prefixes and other data identifiers are unchanged, so existing stores and files are read as before.
4. **Installed hooks and sections are replaced by running setup again.** Setup recognises its earlier hooks (`luuna-missions …`, `luuna-atlas …` and the older names) and replaces them with the `lu` ones. Each onboarding section's version marker moved (Missions schema 9, Atlas `v0.11.0-lu`, Beacon 4), so `lu tickets|memory|prompts onboard` rewrites a section written before. Atlas's pre-commit hook checks for `lu`. `lu memory setup codex` and `lu memory setup --hooks` replace the Codex block and pre-commit section an earlier `luuna-atlas setup` wrote (found by their unchanged `# luuna-atlas:start` marker) instead of skipping or duplicating them. The memory hook refuses a shell redirection into the expertise store before it exempts `lu memory` commands.
5. **Missions calls Atlas through `lu`.** `lu tickets breakdown` reads memory with `lu memory status|query … --json`, and `--record-decision` records with `lu memory record`, looking for `lu` on `PATH` where it looked for `luuna-atlas`.
6. **Installs carry only `lu`, `luuna` and `luuna-runtime`.** Homebrew links only `lu` and `luuna`; its doctor checks `lu tickets|memory|prompts --help`. The Windows installer writes only `luuna.cmd` and `lu.cmd` and removes the old `.cmd` files. The Windows launcher asks the client (`--component-verb`, hidden) whether the words are a component verb and, if so, runs it without starting the runtime, so the hooks stay fast and never receive the runtime's credentials.
7. **The crates stay.** `crates/luuna-missions`, `luuna-atlas`, `luuna-beacon` and `luuna-components` are what `lu tickets`, `lu memory`, `lu prompts` and the runtime run.

## Consequences

Atlas's generated text is no longer an exact copy of luuna-atlas's, by the owner's choice. The ignored parity suites that compare a port with its archived original now differ wherever a message names a command; their other comparisons are unaffected.

A machine with hooks or CLAUDE.md sections from before this change keeps working until the old links are removed. After an upgrade removes them, each old hook fails with "command not found" (or, through a stale link, the replacement message, status 1). Neither blocks the agent. Running `lu tickets setup claude`, `lu memory setup claude` and the three `onboard` commands once per repository replaces them.

Anything a developer scripted with an old name must move to the `lu` verb.

## Evidence

- `crates/luuna-tui/tests/native_components.rs`: `lu tickets|memory|prompts init` work outside a checkout without private settings, and piped input reaches `lu memory record`. An old `luuna-atlas` link prints its replacement and the setup advice, exits 1 and creates nothing; the short names exit 2.
- `crates/luuna-tui/tests/command_map.rs`: an issue made with `lu tickets new-issue` is ready, claimable and closable; `lu prompts resolve` prints the resolved prompt; every removed name names its group with the right status. `src/map.rs` tests: `new-issue`, `resolve`, `import-beads`, `guard`, `hook` and both `prime` verbs exist. Snapshots updated.
- `crates/luuna-missions` and `crates/luuna-atlas`: setup replaces hooks installed under the old names; the record-decision test runs a stub `lu` and checks `memory record core`.
- `crates/luuna-tui/tests/native_components.rs` `memory_setup_replaces_what_the_old_name_installed` and `the_memory_hook_refuses_a_redirection_into_the_store`.
- `packaging/homebrew-luuna/scripts/test-packaging.mjs`: the formula installs `lu` and `luuna` only and none of the removed names; the doctor checks the three groups.
- `npm run test:components` runs the components through their `lu` verbs.
