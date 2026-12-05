# ADR 0096: A Git tab under Repositories, and switching projects in one window

Date: 2026-12-05. Status: accepted. Amends [ADR 0074](0074-one-project-per-window.md) (the terminal had no way to switch projects) and extends [ADR 0036](0036-orbit-and-project-sandbox.md) (Orbit) and [ADR 0079](0079-tidy-a-checkout-for-a-run.md) (tidy is no longer the only Orbit route that changes a checkout).

## Context

The owner asked for two things on the board under "Project navigation and Git":

- In the terminal and the desktop, a way to move to another project that is clear and that keeps everything done so far. ADR 0074 removed every switcher from the terminal: another project meant quitting and running `lu` in its folder. The desktop had a switcher that changed project silently.
- Under Repositories, a tab that works like lazygit, so the developer, or an agent, can do everyday Git without leaving Luuna. Orbit could only observe a checkout, run commands in it, sync it or tidy it.

## Decision

1. **The Git tab is a runtime route, shared by every client.** `GET /api/v1/projects/{id}/orbit/git?repository=<id>` returns one registered checkout's branch, upstream, changed paths (each with its index and working-tree letter, as `git status --porcelain=v2` gives them), local branches, the last 40 commits, stashes and any merge or rebase in progress. `GET …/orbit/git/diff?repository=&path=&staged=` returns one path's diff, cut at 256 KiB with a note. `POST …/orbit/git` takes one action: `stage`, `unstage` (paths, or every change), `commit` (message), `switch` (existing branch), `create_branch`, `fetch`, `pull`, `push` and `stash`/`stash_pop`, and answers with the tab as it is afterwards. The repository defaults to the project's first.
2. **Nothing discards work.** There is no reset, restore of a path, clean, branch delete, rebase or force push. Pull is fast-forward only and push is never forced; the first push of a branch sets its upstream on `origin`. Switching relies on Git's own refusal to overwrite changes. Stash includes untracked files and pop keeps the stash when applying conflicts.
3. **The hardened Git environment, as for inspection.** Commands run with no hooks, filesystem monitor, prompts, inherited `GIT_*` state or repository-selected content filters (`luuna-git`, `panel.rs`). A developer's paths are literal pathspecs after `--`; a path that is absolute, holds `..` or reaches into `.git` is refused, and so is a branch name Git could read as an option. A commit uses the developer's own Git identity, but runs no repository hooks: a commit that needs a hook is made from the developer's terminal. Network actions are bounded at two minutes.
4. **The same rules as tidy.** The checkout must still be the registered repository (its identity is checked first). Actions are refused while a run may be using the project's checkouts. Each action is recorded as an `orbit.git` project event (action, repository, outcome and path count; never paths, messages or output). Reads record nothing.
5. **Three clients, one action set.** The terminal opens the tab with 8 (F12), or g from Repositories: space stages or unstages the selected path, a and u stage and unstage everything, c commits (a form asks for the message), b and n switch to or create a branch, f, p and P fetch, pull and push, s and S stash and pop, Enter shows the diff and [ ] move between repositories. The desktop's Repositories view has a Git tab with the same actions. Agents use `lu repos git`, `lu repos git-diff` and `lu repos git-do <action> --path … --message … --branch …`. The three capabilities are cataloged (`orbit.git`, `orbit.git.diff`, `orbit.git.act`).
6. **Switching moves the whole window; one project per window still holds.** The terminal's Switch project screen (9) lists the projects the launch read found. Choosing one shows what is kept (everything in the project's `.luuna/` store and every runtime record; runs keep running) and what is dropped (plan context picked but not sent), and y confirms. The switch is refused while a request is in flight or queued, a form or question is open, or the setup guide runs. Confirmed, the workbench changes its working folder to the other project's first present checkout and reopens there exactly as `lu` started there would: every record, context and snapshot of the old project is dropped and the folder's project is resolved afresh. The runtime connection and the command list stay. A folder above several projects (ADR 0074 point 3) can now be resolved from the same screen.
7. **The desktop asks before moving between open projects.** Its switcher still opens the first project directly. From one open project to another it shows a confirmation that names what is kept and that unsent form input is not, with "Stay on …" as the safe default.

## Consequences

Everyday Git no longer needs a second tool, and an agent can stage and commit through the same audited route a developer uses. The cost is a second Orbit route that changes checkouts; it stays narrow by offering no destructive action. A developer who relies on repository hooks (formatters, commit-message checks) must commit from a terminal for those commits. The terminal can now leave its launch folder, but only by becoming the workbench of another folder, so no view ever mixes two projects.

## Evidence

- `crates/luuna-git/src/panel.rs` (unit tests): porcelain entries of every kind become files; option-like, escaping and `.git` paths and invalid branch names are refused.
- `crates/luuna-runtime/tests/orbit.rs`, `the_git_tab_stages_commits_and_branches_in_a_registered_checkout`: status, staged and untracked diffs, refused input, stage, commit, branch creation, stash and pop on a fixture checkout, and the recorded event.
- `crates/luuna-tui/tests/git_tab.rs`: the tab's reads and single keys, and a switch that asks, waits for unfinished work and reopens in the other checkout.
- `apps/desktop/src/orbit/GitTab.test.tsx`, `apps/desktop/src/shell/ProjectSwitcher.test.tsx`; `scripts/check-contracts.mjs` traces the three capabilities to the runtime routes, the typed client, a desktop control and a terminal command.
