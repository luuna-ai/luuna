# ADR 0079: Luuna's own files never block a run, and `lu repos tidy` clears the rest

Date: 2026-12-01. Status: accepted. Amended by [ADR 0084](0084-baseline-in-a-luuna-worktree.md): a checkout with changes outside `.luuna/` no longer blocks a baseline; its checks run in a temporary Luuna-owned worktree, and this refusal and tidy remain for what needs the checkout itself. The owner reported that workflows refuse to run when a repository's worktree is dirty and asked for that to be reconciled, with a quick way in `lu` and the TUI to get the worktree into a state where workflows run. This record narrows the baseline rule of [ADR 0017](0017-multi-repository-coordination.md) and amends [ADR 0036](0036-orbit-and-project-sandbox.md) and [ADR 0076](0076-one-lu-command-map.md).

## Context

The block is the baseline. A baseline binds its evidence to one exact commit and tree, and its checks run in the developer's own checkout, so any change in that checkout (staged, unstaged, untracked or conflicted) made `start baseline` record a blocked baseline: "checkout is not at an exact commit … commit or stash developer changes". Implementing an approved plan does not need a clean checkout (the writer works in its own worktree), but it needs a passed baseline, so in practice every workflow stopped here.

Two things made this worse than it needs to be:

1. **Luuna blocked itself.** In repository store mode (ADR 0068) tickets, memory and prompts live in `.luuna/`. A change there that is not committed yet (auto-commit off, a commit skipped while a merge was in progress, a component `init` that wrote files) counted as a dirty checkout. `.luuna/` is not code a check reads, and ADR 0077 already treats store-only commits as not moving a plan's base.
2. **There was no way out from Luuna.** The message said "commit or stash", so the developer had to leave Luuna, decide what to do with their work and come back. The commonest case, untracked output a previous check wrote (`__pycache__/`, `target/`, reports), blocked every baseline after the first.

Options considered:

- **Drop the clean-checkout rule.** Rejected: a baseline that passed on uncommitted changes is not evidence for the commit it names.
- **Run baselines in a separate Luuna-owned worktree at HEAD.** This makes the developer's checkout irrelevant, but every baseline would start cold (no build cache, no installed dependencies), checks that assume the developer's checkout (local `.env`, installed tools in `node_modules/.bin`) would behave differently, and the evidence model, sandbox grants and orphan reaping all assume the registered checkout. A bigger change than this problem needs; left for later.
- **Clean the checkout for the developer, safely.** Chosen, together with not counting `.luuna/`.

## Decision

1. **`.luuna/` never counts as a dirty checkout.** Before a baseline, and when it re-inspects the checkout after its checks, the runtime counts only changes outside `.luuna/` (`git status -- . ':(exclude,top).luuna'`, `GitInspector::code_changes`). A moved HEAD after the checks is still drift, as before. Everything else about the rule is unchanged: Git-ignored files never count, and any other change blocks.
2. **The blocked reason names the fix.** Tracked changes: "commit your changes, or run `lu repos tidy --stash` … (`lu repos tidy --restore` brings them back)". Untracked only: "add them to .gitignore … or run `lu repos tidy --ignore-untracked`".
3. **`lu repos tidy [project]` (`orbit-tidy`, `POST /api/v1/projects/{id}/orbit/tidy`).** Per registered repository (or `--repository`, repeatable), one action:
   - *preview* (no flag, the default): changes nothing. Lists each change outside `.luuna/` (`git status --short` lines), says whether Luuna's own `.luuna/` has changes (which never block), and names the action that clears the rest. A repository that is ready says "nothing blocks a run".
   - `--stash`: saves every change outside `.luuna/`, staged, unstaged and untracked (never Git-ignored files), in one stash per repository whose message is `luuna tidy <UTC time>`. The checkout is left at HEAD. Staged changes stay staged in the stash.
   - `--restore`: applies the newest `luuna tidy` stash with its staged state (`git stash apply --index`, then without `--index` if only the staged state no longer applies) and drops it once applied. If Git cannot apply it, the stash is kept and the reason says how to retry. Older tidy stashes are counted.
   - `--ignore-untracked`: when every change is untracked, appends one anchored literal pattern per untracked path (directories collapsed) to the checkout's `.git/info/exclude` under a dated comment. That file is never committed and is the developer's to edit; deleting the lines undoes it. Refused when tracked files changed.

   Nothing is ever discarded: there is no reset, checkout, clean or delete. Conflicted paths and an operation in progress (merge, rebase, cherry-pick, revert, bisect) are reported as blocked and nothing is changed. A repository whose identity changed since registration is blocked. The three changing actions are refused with 409 while a baseline or workflow of the project is queued or running (`active_checkout_runs`), so tidy never moves files under a running check. They record an `orbit.tidied` project event; preview records nothing. Results are Orbit results (`kind: "tidy"`), never evidence.
4. **Confirmation.** On the command line the flag is the confirmation and the preview is what `lu repos tidy` prints without one; giving more than one action flag is a usage error. In the TUI, `c` on the Repositories (Orbit) screen opens the tidy form; submitting with an action first shows the preview and asks y or n. In the desktop app, the Repositories view has a "Tidy for a run" panel whose Stash and Ignore buttons stay disabled until a preview is the latest result shown.
5. **Git hardening as for inspection.** Tidy's Git commands run with hooks, the filesystem monitor and repository content filters disabled from the command line, like every other Luuna Git command. A stash round trip therefore restores the exact bytes. A checkout with no Git identity stashes under Luuna's store identity (ADR 0068).

## Consequences

The usual path is: start a baseline, read the blocked reason, run `lu repos tidy --stash` (or `--ignore-untracked` for build output), start the baseline again, and `lu repos tidy --restore` when done. `.luuna/` churn from Luuna itself no longer blocks anything.

Known limits: a stash made with content filters disabled leaves a Git LFS file as its pointer text until the stash is restored; tidy never fetches, commits or switches branches; and a baseline could still be started between a tidy and the next baseline. A baseline in its own worktree remains a possible later change if blocked checkouts keep coming up.

## Evidence

- `crates/luuna-runtime/tests/orbit.rs` `tidy_sets_a_developers_changes_aside_and_brings_them_back`: preview changes nothing and leaves out `.luuna/`; stash removes staged, unstaged and untracked work but keeps ignored files and `.luuna/`; restore brings back the same bytes with the staged file staged and the stash gone; a second restore is skipped; ignore-untracked is refused with tracked changes, and with untracked output only it writes escaped anchored patterns (`/report \[1\].txt`) so the next preview is ready.
- `crates/luuna-runtime/tests/baselines.rs` `luunas_own_store_changes_never_block_a_baseline`: a baseline with only `.luuna/` changes completes; one with a developer file is blocked, names the file and `lu repos tidy --ignore-untracked`, and does not name `.luuna`. The existing untracked-output and moved-HEAD tests still pass.
- `crates/luuna-git/src/tidy.rs` unit test: `info/exclude` patterns are anchored and escape `* ? [ ] \ ! #` and trailing spaces.
- `crates/luuna-tui/tests/shortcuts.rs`: `c` on the Orbit screen opens `orbit-tidy`. Snapshots in `crates/luuna-tui/tests/snapshots/` updated. `apps/desktop/src/Orbit.test.tsx`: the tidy request body, the `orbit.tidy` marker and the preview gate. `scripts/check-contracts.mjs`: the catalog entry matches the served route, the typed client and both clients.
