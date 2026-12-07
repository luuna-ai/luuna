# ADR 0105: Hands-off workflows, repair across a moved base, and adopting Missions issues

Date: 2026-12-06. Status: accepted (the owner asked for hands-off runs on 2026-12-06). Builds on hash-bound plan approval, validation, independent review and idempotent publication ([ADR 0018](0018-publication-and-doctor.md)). Keeps "the developer controls merging". [ADR 0103](0103-scout-swarm-and-standing-approval.md)'s standing approval will set the same `hands_off` field.

## Context

After approval a developer still had to call implement, validate and publish by hand. Automatic validation after `candidate.recorded` never fired (luuna-a4c4). `policy.publish = automatic_pr` was ignored (luuna-addc). A restart left candidates interrupted (luuna-b15a). A busy writer slot refused a second approval (luuna-503b). Repair refused once the developer's HEAD moved, even though candidates live in Luuna-owned worktrees (luuna-2d52). Separately, an existing open Missions issue could not become a runtime ticket without creating a duplicate issue.

## Decision

1. **Hands-off is opt-in per approval.** An approval may carry `hands_off: {provider?, model?}`, recorded as a durable `workflow.hands_off` event. The runtime then drives the workflow (`crates/luuna-runtime/src/autopilot.rs`) by calling the same implement, validate (with bounded automatic repair) and publish handlers a client would. Approval, baseline, candidate identity, validation, independent review, the pre-push policy scan and idempotent publication intents therefore all apply unchanged. It publishes only when the confirmed manifest policy is `automatic_pr`, under the stable idempotency key `hands-off-<hash prefix>`. Merge stays the developer's. Clients expose it as `lu plan approve --hands-off` and a Hands-off setting in the desktop.
2. **Queue, do not refuse.** A busy repository writer slot or the runtime's run limit makes a hands-off workflow wait, recording `workflow.queued` once.
3. **Resume on start.** At startup the runtime resumes hands-off workflows: an approved workflow implements, a pending or interrupted candidate validates again in a fresh generation, and a reviewed one publishes. An interrupted writer still requires the next plan revision. Any other refusal ends driving with `workflow.hands_off_stopped` and its reason.
4. **Repair across a moved base.** A repair of an existing candidate is admitted when HEAD has moved past the planned base, as long as the base is still an ancestor of HEAD. The repair stays on the approved base in its own worktree, the developer's checkout is never touched, and the pull request shows any conflict to the developer. A first implementation still requires the planned base. The runtime does not rebase onto the new HEAD.
5. **Adopting a Missions issue.** `POST /api/v1/projects/{id}/tickets/adopt` (`lu tickets adopt <issue>|all`, the desktop's Adopt controls) binds a runtime ticket to an existing open issue without creating a record. The ticket id is derived from the project and issue, so adopting again returns the same ticket. Adoption rewrites the issue's description into the Luuna intent envelope, keeping the original text as the intent, and adds the `luuna-ticket-<id>` marker label, because projection, reconcile and edit read only that envelope. Closed issues and issues already held by another ticket are refused.

## Consequences

- There are no manual calls between a hands-off approval and an open pull request. `crates/luuna-runtime/tests/hands_off.rs` covers three cases with the fixture Pi: zero-touch publication with a queued second workflow, resuming after a restart mid-validation, and repair after the base moved.
- The approve-time warning when no baseline exists (part of luuna-503b) is not done. A hands-off workflow records the baseline refusal as its stop reason.

## Amendment (2026-12-06): repairs first, and fail fast

On 2026-12-06 the luuna project livelocked. The single writer slot was handed out first-come, so a candidate that needed a repair found it taken by a new plan, paused, and never finished.

- **Writer slot priority.** A repair of an existing candidate (automatic, CI or manual) is served before any first implementation.
- **A busy slot means waiting, not pausing.** An automatic repair whose repository writer slot is busy waits. It records `workflow.queued` once per candidate, including across runtime restarts, and never pauses solely for contention. Before admission, `candidate.automatic_repair_pending` retains the candidate hash and effective provider/model; `candidate.automatic_repair_finished` closes that intent. Startup restores the priority of unfinished hands-off repairs and continues through the existing automatic-repair loop, guarded writer admission and candidate validation. A failed candidate without that intent, a stopped or cancelled workflow, or a paused candidate is not automatically reopened. Waiting spends neither attempts nor repair budget; non-contention refusals still stop the repair.
- **Repairs hold back new work.** While a project's waiting repairs are at or above the WIP cap, no new first implementation of that project starts. The cap is `LUUNA_REPAIR_WIP_CAP`: default 1, and 0 disables it. It moves into project settings with ticket e0251778.
- **Candidate validation fails fast, preparation and prerequisites before cost.** Put required preparation recipes before their consumers in manifest order. The existing executable/ID recognition (`npm ci/install`, `pip install`, `bundle install`, etc.) also accepts `capabilities: ["prepare"]` for opaque or wrapped commands, including neutral recipe IDs. Multiple preparations retain manifest order regardless of baseline durations (a 20-second install precedes a 6-second test). The prefix through the last preparation stays in manifest order: preparation itself must not leap over an earlier prerequisite. With no recipe dependency graph, all other recipes are ordering barriers by default. Only contiguous runs whose recipes explicitly declare the `independent` capability (no prerequisites on one another) are stably sorted cheapest first, by last baseline duration or static fallback, with full workspace suites last within that run. Such a run cannot cross an opaque recipe or preparation. Keep unrepresented dependencies in manifest order; put prerequisites and their consumers outside independent runs. Stable ties alone do not establish dependency safety. Adding dependency fields would require a separate schema expansion and propagation through manifest, plan, storage, contracts and clients, not a scheduler-only change. Manual validation, hands-off validation and repair revalidation use this same authoritative candidate handler; approval, baseline, candidate identity, checkout integrity, review and publication gates remain intact. Validation stops at the first failed check. Checks after it are recorded as not run (`candidate.checks_skipped`), never as passed. Baselines still run every check in manifest order; retries and genuine missing-dependency infrastructure blocking are unchanged.
- **The writer runs a preflight.** Before it finishes an attempt, the writer receives a preflight section listing the manifest's cheap required checks for what it touched (`crates/luuna-runtime/src/preflight.rs`): formatters, contracts and the touched crates' tests. It must run them and fix every failure. Validation stays the authority.

## Amendment (2026-12-06): runtime-run formatters

Writers ignored the preflight's instruction to format, so every luuna candidate failed `cargo fmt --check` and used up its repairs on formatting alone.

- **When.** After a writer attempt settles, for an implementation or a repair, and before its candidate is judged.
- **What runs.** The runtime runs the write mode of each required check recipe of that repository that is a recognised formatter in check mode:
  - `cargo fmt … --check`
  - `rustfmt --check`
  - `prettier --check`
  - `black --check`
  - `ruff format --check`
  - `gofmt -l`

  No other recipe is ever run.
- **How.** In the Luuna-owned worktree, under the same executor supervision and recipe timeout as checks (`crates/luuna-runtime/src/formatting.rs`).
- **Scope.** Changes a formatter makes outside the paths the writer changed are reverted to HEAD, so formatting never widens a candidate. The scope judgement that follows is unchanged.
- **Record.** The runtime records `candidate.formatted`: commands, results, changed and reverted paths. A failing formatter is recorded and ignored; candidate validation remains the authority.

## Amendment (2026-12-06): base follows main, and retry an attempt that changes nothing

Merging to the default branch no longer strands approved work.

- **Implementing from the current base.** At implementation, a workflow whose approved base is an ancestor of the checkout's current base implements from that current base, in its own Luuna-owned worktree. The current base is HEAD on the manifest's default branch, walked back past store-only commits ([ADR 0077](0077-store-commits-and-full-lu-reach.md)). The developer's checkout is never touched.
- **The actual base.** The runtime records `workflow.base_advanced {repository_id, from, to}` before admitting the attempt. The workflow's actual base is the latest such target.
- **What binds to what.** Approval still binds the exact plan hash, and the stored plan keeps its approved base. The candidate commit's parent is the actual base, so the candidate's identity binds it. The writer, the review diff, the required checks, repairs, the pre-push scan and the published commit range all use the actual base.
- **When it refuses.** If HEAD no longer descends from the approved base (history was rewritten), or HEAD is on another branch, the runtime refuses with the reason and "plan again".
- **Repairs and graphs.** Repairs continue on the workflow's actual base while it is an ancestor of HEAD. A resumed task graph keeps the base its completed tasks were built on.
- **An attempt that changes nothing** counts as one failed attempt. While the plan's `max_attempts` allows, the runtime starts the next attempt at once (`attempt.retrying`, trigger `no_change_retry` or `repair_retry`). Its prompt starts with a follow-up saying no file changed and restating the acceptance criteria. Only after the budget is spent does the workflow fail.

## Amendment (2026-12-06): bounded retry of a failed check

Flaky tests in other parts of the workspace failed unrelated candidates and used up the steward's attempts. Required checks now get a bounded retry.

- **What is retried.** A required check whose result is Failed is retried in place, up to `LUUNA_CHECK_RETRIES` times. The default is 1 and the maximum is 5; this is a temporary limit until it moves into project settings.
- **How.** A retry uses the same recipe, worktree or checkout and candidate identity, and runs only after the unchanged-code checks pass.
- **What is never retried.** Blocked, timed-out, cancelled, interrupted and budget-stopped results.
- **Evidence.** Every attempt keeps its artifacts (`.r<n>`) and a durable attempt event with its full result.
- **The recorded outcome.** The last attempt is the recipe's recorded outcome, and earlier attempts never veto it. A fail-then-pass is recorded as passed with a flake (`candidate.check_flaky` / `baseline.check_flaky`), never silently.
