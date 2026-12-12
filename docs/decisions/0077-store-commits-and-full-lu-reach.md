# ADR 0077: Store commits keep a plan's base, and every component job is reachable from lu

Date: 2026-12-01. Status: accepted. The owner asked for a check that every Missions, Atlas and Beacon capability works through `lu` against a running runtime. This record holds what that check found and changed. It narrows [ADR 0068](0068-commit-repository-store-changes.md) and amends [ADR 0076](0076-one-lu-command-map.md).

## Context

Every `lu tickets`, `lu memory`, `lu prompts`, `lu repos`, `lu plan` and `lu run` verb was run against a disposable runtime (mock Pi) on a repository-mode project, together with the agent hooks that `lu tickets setup claude` and `lu memory setup claude` install and the hidden component names. Four things did not hold:

1. **Implementing an approved plan was refused in repository mode.** A plan binds to the base commit its manifest was confirmed at. Under ADR 0068, Luuna commits each ticket, memory and prompt change to `.luuna/`, so HEAD moves as soon as components are enabled or a ticket is created. `lu run implement` then refused with "repository HEAD … is no longer the planned base … re-confirm the manifest and re-plan", and re-confirming could not help because the next store write moved HEAD again. A `lu tickets sync` (or `memory sync`, `prompts sync`) commit had the same effect.
2. **Argument errors on grouped verbs named the hidden flat commands.** `lu memory forget x` said `forget needs 3 argument(s). Usage: forget <project> <memory-id> <hash>`, which names a command `lu --help` no longer lists and shows the project as required.
3. **`lu prompts render` needed a version number.** Beacon's own `render <name>` renders the latest version. The runtime verb that owns the word under ADR 0076 required `<project> <name> <version>`.
4. **Two filtered listings had no verb.** Missions `list` (filters by status, type, label, priority and assignee) and Beacon `list` (filters by status, tag, extends and mixin) were left out under ADR 0076's overlap rule, so their filters were reachable only through the hidden `lu missions list` and `lu beacon list`. The runtime's `tickets list` and `prompts list` take no filters.

## Decision

1. **Store-only commits keep the base.** Where the runtime checks that a repository is still at its planned base (starting the writer, and starting a task graph), HEAD also counts as at the base when the base is an ancestor of HEAD and every path changed between them is under `.luuna/`, or is `.gitattributes` gaining only `.luuna/` lines (the rule ADR 0068 already uses to decide what Luuna may commit). Any other change, a HEAD that is not a descendant of the base, or a git failure is still a moved HEAD and is refused as before. The candidate is still built from the planned base, so it never contains the store commits. This applies whether or not `LUUNA_STORE_AUTO_COMMIT` is on, because a component `sync` makes the same kind of commit. `GitInspector::store_only_since` is the one implementation, read-only.
2. **Argument errors name the verb as typed.** A grouped runtime verb with too few or too many words reports `lu <group> <verb> is missing <name>…` or `… got more arguments than it takes`, followed by the grouped usage line (`[project]` optional). The project-inference messages show the grouped usage with the program name too. Flat names keep their old messages.
3. **`lu prompts render [project] <name> [version]`.** With the version left out, the client reads the project's prompt list and renders the newest version, printing its number and hash as before. The flat `render-prompt` still needs all three arguments.
4. **`query` is the filtered listing in every group.** `lu tickets query` runs Missions `list` and `lu prompts query` runs Beacon `list`, as `lu memory query` already runs Atlas `query`. The runtime keeps `list` in each group. Missions `create` and Beacon `render` stay unmapped, because the runtime verbs do those jobs.

(Amended by [ADR 0078](0078-retire-old-component-names.md): Missions `create` is now `lu tickets new-issue`, Beacon `render` is `lu prompts resolve`, `migrate-from-beads`, `guard` and `hook` have verbs, and the old program names were removed.) What stays without a verb is unchanged from ADR 0076 decision 6: the components' `upgrade`, `completions` and `migrate-from-beads`, and the hook handlers Missions `guard` and Atlas `hook`. The hooks are called by the installed program names `luuna-missions` and `luuna-atlas`, which is why those names must stay installed.

## Consequences

The normal path (enable components, create a ticket, plan, approve, implement) works in repository mode without re-confirming the manifest. A developer commit that touches anything outside `.luuna/` still forces a new plan. A store commit can change ticket text the plan was made from, but ticket revisions are already checked separately (an edited ticket makes its plans stale), so the base check does not need to cover it.

Beacon's plain-text output stays as the faithful port prints it (`list` and `query` print a count, `show` prints the name). `--json` prints the full records. Improving the plain output is a separate change.

## Evidence

- `crates/luuna-git/tests/store_only.rs`: store commits after the base (including a `.gitattributes` union line) keep it current. A source change between store commits, a non-store `.gitattributes` rule, a path that only starts with `.luuna`, a HEAD on another history and a HEAD behind the base all move it.
- `crates/luuna-runtime/tests/writer.rs` `store_only_commits_after_the_base_do_not_move_it`: after a store-only commit an approved plan's writer is accepted, and the candidate's parent is the planned base. The existing test that a developer commit is refused still passes.
- `crates/luuna-tui/tests/command_groups.rs`: a short `lu memory forget` names `luuna-tui memory forget is missing <hash>` and the grouped usage, never the flat form. The outside-every-project message shows the grouped usage with the program name.
- `crates/luuna-tui/src/map.rs` unit tests: `query` is a component verb and `list` a runtime verb in tickets, memory and prompts. Snapshots in `crates/luuna-tui/tests/snapshots/` updated.
- Manual end-to-end run on a disposable runtime (listed in the pull request): every verb of every group, the installed hooks (`luuna-missions guard`, `luuna-atlas hook`, both `prime` commands) and the hidden names.

## Amendment (2026-12-05): the baseline gate follows the same rule

Decision 1 was applied where the writer and the task graph start, but not to the baseline. A baseline bound to the HEAD it observed, and the implement gate (`BaselineEvidence::authorizes`) requires the baseline's commit to equal the plan's base exactly. So in the default setup (confirm the manifest, create a ticket, which Luuna commits, then run the baseline, plan and approve) implement was refused with "baseline commit … is not the plan base".

A baseline now binds to the confirmed manifest's base commit for its repository when HEAD differs from that base only by store commits (`stores::at_planned_base`, the same check). The checks run where they would have run: the checkout, whose code is the base's code, or the ADR 0084 worktree created at the base when the checkout has other changes. The `baseline.started` event's `checkout.store_commits` names the HEAD and says why. The check after the run still requires HEAD to be exactly where it was when the checks started; any move while they ran, an empty commit included, fails the baseline as before. A developer commit after confirmation still binds the baseline to HEAD and implement is still refused. The gate itself is unchanged.

Evidence: `crates/luuna-runtime/tests/writer.rs` `a_store_commit_before_the_baseline_does_not_block_implementation` (fails on the old code with the baseline bound to the store commit) and `a_code_commit_before_the_baseline_still_binds_it_to_head`.

## Amendment (2026-12-06, luuna-7ac0): plans and baselines follow the current base

A plan's base for each repository is the repository's current base, not the commit recorded when the manifest was confirmed. The current base is the registered checkout's HEAD, walked back along first parents past commits that change only `.luuna/`, and never past the confirmed base. A commit whose only other change is `.gitattributes` gaining `.luuna/` lines also counts as store-only (ADR 0068, this record). HEAD must be on the manifest's default branch and descend from the confirmed base. Otherwise plan creation is refused with the reason, and the developer either switches back to the default branch or re-confirms the manifest.

A baseline binds to the same commit, so a passing baseline at the current base satisfies both the implement gate and the approval-policy baseline rule. While a baseline runs in the checkout, a HEAD that moved only by store-only commits counts as unchanged, because Luuna's own store auto-commit must not fail its evidence.

Storage's manifest binding no longer requires a plan's base to equal the manifest's recorded base. It only requires that a base was recorded for each repository in the plan. This stays safe for four reasons:

1. Plan creation verifies that the base descends from the confirmed base on the default branch.
2. Approval binds the exact plan hash, and the hash includes `base_commits`.
3. The implement gate still requires HEAD to equal the plan base, ignoring store-only commits.
4. Repair across a moved base stays as ADR 0105 describes.

## Amendment (2026-12-06, base follows main)

Store-only commits are still skipped when finding a base. The base a plan was approved at no longer has to equal the implementation base; it must be an ancestor of it. See the base-follows-main amendment to [ADR 0105](0105-hands-off-workflows.md).

## Amendment (2026-12-12, luuna-154a): a squash-merged confirmed base is rebound

Pull requests are squash-merged, so a manifest confirmed at a local commit loses its base as soon as local main follows `origin/<default branch>`: that commit never reached origin, and its change arrived there as a new commit. The manifest itself is unchanged, so re-confirming it only to move the base was busywork that refused every plan until a person did it.

When HEAD does not descend from the confirmed base, the runtime now checks `refs/remotes/origin/<default branch>`. If it exists, does not contain the confirmed base, and shares history with HEAD, the base moves to the merge base of HEAD and that remote branch, a commit that exists on origin. Plan creation records the move as a project event `manifest.base_rebound` (repository, from, to) and an append-only row in `manifest_base_rebinds` (schema migration 16). The manifest revision stays immutable; reading a manifest lays its latest rebinds over the bases it was confirmed at. The manifest hash and project revision do not change, so approved plans and baselines bound to the manifest stay valid. A baseline whose confirmed base was squash-merged stops its store-only walk at the same commit a new plan would.

Everything else still refuses as before: a checkout off the default branch, a confirmed base that is on origin but not under HEAD (a local rewrite), and any repository without an `origin/<default branch>` remote-tracking branch, where nothing tells a squash merge from a rewrite.

Evidence: `crates/luuna-runtime/tests/writer.rs` `a_squash_merged_confirmed_base_is_rebound_without_reconfirmation` (refused with "history was rewritten; re-confirm the manifest" on the old code), `a_confirmed_base_on_origin_rewritten_locally_still_refuses` and `rewritten_history_has_no_current_base`.
