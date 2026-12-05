# ADR 0095: Onboarding and exploration speak in plain words

Date: 2026-12-05. Status: accepted. The owner's board ("Exploration and onboarding") asked that the `lu init` guide and the workbench show exploration progress, discovery results, manifest problems and memory in a way anyone can read, instead of `0/x` counters, raw question topics and empty-looking memory. This record changes only how clients present runtime state; no runtime rule, API or stored format changes.

## Context

- The Explore step's spinner said `Exploring app · 0/4 explorers · running` for minutes, and each settled explorer read `testing: 2 check(s), 0 memory, 0 ticket(s)`. The guide rail said `6/8`.
- The Discovery step printed each runtime question as `repo: topic: detail`, where the detail is a long sentence written for completeness (for a dotfiles repository: `stack: no supported stack manifest was recognised …` and `checks: no required check recipe could be proposed …`). The Manifest step then repeated the domain error `Needs an edit: each repository needs at least one required check recipe`, which read as a recurring failure rather than as the next thing to do.
- The confirm flow showed the v1 policy as `approval plan · publish automatic_pr · merge human` and the execution profile as `native`.
- The workbench sidebar said `NEXT PLAN USES: No memory / No prompt` while the project had saved memories: plans carry only memory the developer picks, but the sidebar did not say that anything was saved.
- A refusal that a project "has no confirmed manifest" had no next step in the shared failure text.

## Decision

1. **Exploration progress in words** (`crates/luuna-tui/src/prime/explore.rs`). Before following, the guide lists the explorers' areas and how many run at once. The spinner says `Exploring app: 1 of 3 areas done · reading architecture · 1 waiting for a free slot · 2m 05s`. A settled explorer reads `app · testing done: proposes 2 checks, no memories, no tickets`; one that did not finish keeps the runtime's reason and gains a plain next step (budget, Pi start-up, invalid answer, cancelled). The proposals panel is grouped into checks, memory and tickets, each with what accepting it does. The rail says `6 of 8 steps`.
2. **Discovery as cards** (`crates/luuna-tui/src/prime/discovered.rs`). One card per repository: what it looks like (stack names, or "nothing recognized", normal for dotfiles, config or docs), the test commands found (required or optional, found in the repository or usual for the stack, missing tools), base branch, remote and working tree. The runtime's questions follow under "Worth a look", each as a headline and what to do; the runtime's own sentence is kept as a dim line where it carries specifics (counts, file and branch names) or where the topic is not known to the client.
3. **Manifest problems and policy in words.** A missing required check points at the "Add a required check" choice; the v1 policy reads "you approve every plan before an agent writes · finished work becomes a pull request · you merge; Luuna never does". Skipping the manifest says what that blocks and how to come back.
4. **Dotfiles get a check to start with.** When no test command is detected, the guide's suggestions offer `pre-commit run --all-files` for a configured pre-commit, else `bash -n` of a top-level `install.sh`, `bootstrap.sh` or `setup.sh`. Discovery itself is unchanged: the runtime still proposes no recipe there and the developer still chooses.
5. **"Next plan uses" counts what is saved.** The sidebar and the ticket and plan screens say `3 memories saved, none picked` and `No prompt picked (2 saved)` with how to pick; an unloaded list is never reported as none saved. The memory list marks picked records; a memory's detail leads with what agents are told, who it is shared with and where it came from, with identifiers last. Selection stays explicit, as before.
6. **The shared failure text** (`crates/luuna-tui/src/failures.rs` and `packages/api-client/src/failures.ts`, kept in step) gains next steps for "has no confirmed manifest" and "is not part of the confirmed manifest".

## Consequences

- Display only: the runtime still owns discovery, questions, policy, explorer outcomes and memory selection rules; clients never infer state.
- Snapshot and guide tests changed their expected wording; the guide's `--yes` output (for scripts) changes wording in the same lines.
- The desktop shows the new failure next steps through the shared text; its own discovery and exploration panels are not changed here.
