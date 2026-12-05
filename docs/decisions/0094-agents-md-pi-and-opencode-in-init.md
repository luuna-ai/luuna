# ADR 0094: AGENTS.md as the one instructions file, and Pi and OpenCode in `lu init`

Date: 2026-12-05. Status: accepted (owner's request in the project thread: "during the set-up ... also the options for pi and opencode, and ... writing the AGENTS.md, CLAUDE.md (pointing to agents.md)"). Amends [ADR 0085](0085-unattended-init.md) decisions on `--agents` and the Agents checklist, and builds on rule R86 of [ADR 0086](0086-one-agent-context-and-section.md).

## Context

The Agents step of `lu init` offered Claude Code (hooks) and Codex (Atlas's `setup codex`). Pi, which Luuna itself drives, and OpenCode were not offered. With no instructions file in a checkout, rule R86 sent the Luuna section to a new `CLAUDE.md`, so Codex, Pi and OpenCode, which read `AGENTS.md`, missed it unless `--agents codex` happened to create an empty `AGENTS.md` first.

## Decision

1. **AGENTS.md is the one instructions file.** When the Agents step writes the session-start instructions ("Add session-start instructions" checked, or any `--agents` value), `lu` first arranges the files so the Luuna section lands in `AGENTS.md` only (rule R86 reads a `CLAUDE.md` containing `@AGENTS.md` as a pointer):
   - No `CLAUDE.md` or `.claude/CLAUDE.md`: create `AGENTS.md` with a short head if missing, and a `CLAUDE.md` that imports it.
   - A root `CLAUDE.md` (a regular file) of the project's own and no `AGENTS.md`: its text moves unchanged into a new `AGENTS.md`, and it becomes a pointer (`@AGENTS.md`). Both files sit in the root, so relative `@` imports keep their meaning. Claude Code still sees the same text through the import, and Pi and OpenCode, which prefer `AGENTS.md` over `CLAUDE.md`, keep reading the project's rules instead of a new file that would shadow them.
   - `CLAUDE.md` beside an existing `AGENTS.md`, a `CLAUDE.md` that is a link or folder, or a `.claude/CLAUDE.md` (whose imports are relative to `.claude/` and whose folder may be a link to a shared directory): left as it is, and R86 decides as before.
   The checklist label names the files the section will reach. This replaces the empty `AGENTS.md` that `--agents codex` alone created (ADR 0085 decision 8).
2. **Pi and OpenCode in the checklist.** Two options follow "Set up Codex", unchecked, so the earlier options keep their places: "Set up Pi" writes `.pi/extensions/luuna.ts`, an extension whose first `before_agent_start` of each session runs `lu prime` through `pi.exec` (through `cmd.exe /d /s /c` on Windows, where `lu` is the `lu.cmd` launcher and `pi.exec` uses no shell; a failed run is retried on the next prompt) and adds its output as a hidden message; "Set up OpenCode" writes `.opencode/commands/luuna-prime.md`, a `/luuna-prime` command whose body injects `` !`lu prime` ``. OpenCode and Pi read `AGENTS.md` on their own. Both are written by `lu` itself, need no component CLI and no runtime, and are offered whenever the step runs.
3. **Never write over someone else's file.** Each file carries `Written by lu init (Luuna)`. A missing file is created, a file with that mark is updated in place, and any other file is left alone with a warning. A path with a symbolic link in it is refused, so a link cannot send a file outside the checkout.
4. **`--agents`** takes a comma-separated list of `claude`, `codex`, `pi` and `opencode` (any case), or `none`. Each name checks its option; any name also creates the stores and writes the instructions, as before.
5. **Luuna's own Pi is unaffected.** The runtime starts Pi with `--no-extensions`, `--no-skills` and `--no-context-files` (`crates/luuna-engine-pi`), so the project extension loads only in a developer's own Pi session, and only once they trust the project (Pi loads project-local extensions only for trusted projects).

## Consequences

- A new checkout onboarded by `lu init` has `AGENTS.md` with the Luuna section and a short `CLAUDE.md` that imports it. A checkout with only a `CLAUDE.md` (including one an earlier `lu init` gave the section) has its text moved into `AGENTS.md`; the change is an uncommitted edit the developer reviews, and the guide says so.
- The Pi extension types its API as `any`, so it does not depend on the Pi package's name (`@mariozechner/pi-coding-agent` or `@earendil-works/pi-coding-agent`).
- OpenCode has no session-start hook that can add context, so its integration is a command the developer runs, plus the `AGENTS.md` section that tells the agent to run `lu prime`.

## Evidence

- `crates/luuna-tui/src/harness.rs` unit tests: `a_bare_checkout_gets_agents_md_and_a_pointer_claude_md`, `an_existing_claude_md_moves_into_agents_md_and_points_to_it`, `a_nested_claude_md_is_left_to_rule_r86`, `a_symlinked_claude_folder_is_never_written_through`, `claude_md_beside_an_existing_agents_md_is_left_alone`, `harness_files_are_created_updated_and_never_written_over`, `a_symlinked_folder_cannot_redirect_a_harness_file`, `nothing_is_written_outside_a_folder`.
- `crates/luuna-tui/tests/init_unattended.rs`: `pi_and_opencode_write_their_files_and_one_agents_md` (built component runner, real checkout), `codex_alone_writes_agents_md_and_the_codex_hook` (now also asserts the pointer `CLAUDE.md`), the `--agents` parsing cases, and `the_interactive_agents_step_offers_codex_last` (seven options).
