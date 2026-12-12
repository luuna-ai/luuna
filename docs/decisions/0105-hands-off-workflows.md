# ADR 0105: Hands-off workflows, repair across a moved base, and adopting Missions issues

Date: 2026-12-06. Status: accepted (the owner asked for hands-off runs on 2026-12-06). Builds on hash-bound plan approval, validation, independent review and idempotent publication ([ADR 0018](0018-publication-and-doctor.md)). Keeps "the developer controls merging". [ADR 0103](0103-scout-swarm-and-standing-approval.md)'s standing approval will set the same `hands_off` field.

## Context

After approval a developer still had to call implement, validate and publish by hand. Automatic validation after `candidate.recorded` never fired (luuna-a4c4). `policy.publish = automatic_pr` was ignored (luuna-addc). A restart left candidates interrupted (luuna-b15a). A busy writer slot refused a second approval (luuna-503b). Repair refused once the developer's HEAD moved, even though candidates live in Luuna-owned worktrees (luuna-2d52). Separately, an existing open Missions issue could not become a runtime ticket without creating a duplicate issue.

## Decision

1. **Hands-off is opt-in per approval.** An approval may carry `hands_off: {provider?, model?}`, recorded as a durable `workflow.hands_off` event. The runtime then drives the workflow (`crates/luuna-runtime/src/autopilot.rs`) by calling the same implement, validate (with bounded automatic repair) and publish handlers a client would. Approval, baseline, candidate identity, validation, independent review, the pre-push policy scan and idempotent publication intents therefore all apply unchanged. It publishes only when the confirmed manifest policy is `automatic_pr`, under the stable idempotency key `hands-off-<hash prefix>`. Merge stays the developer's. Clients expose it as `lu plan approve --hands-off` and a Hands-off setting in the desktop.
2. **Queue, do not refuse.** A busy repository writer slot or the runtime's run limit makes a hands-off workflow wait, recording `workflow.queued` once.
3. **Resume on start.** At startup the runtime resumes hands-off workflows: an approved workflow implements, a pending or interrupted candidate validates again in a fresh generation, and a reviewed one publishes. An interrupted writer still requires the next plan revision; since 2026-12-12 (luuna-6adb, ADR 0004 amendment) an orderly stop first waits, bounded, for implementing writers, so a restart no longer interrupts one that finishes within the wait. Any other refusal ends driving with `workflow.hands_off_stopped` and its reason.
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
- **Candidate validation fails fast.** Required checks run cheapest first, by their last baseline duration, or else by a static order with full workspace suites last. Validation stops at the first failed check. Checks after it are recorded as not run (`candidate.checks_skipped`), never as passed. Baselines still run every check.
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
- **When main changed the plan's own paths** (2026-12-12, luuna-fbca). The advance happens only when the commits between the approved base and the current base change none of the paths the plan's writing tasks write (`.luuna/` store paths aside). Otherwise the runtime refuses with "the default branch changed paths this plan writes", the paths, and "plan again", and records no advance. A hands-off workflow stops with that reason; the steward records `autonomy.replan` and scouts the ticket again, so the new plan sees the changed code. A replan uses one of the ticket's cycles but is not a failed cycle, so it never counts toward pausing the project.
- **Approved workflows that can never start** (2026-12-12, luuna-5971). An approved workflow that has not started holds one of the project's `max_approved_unstarted` slots, so one that can never implement deferred every new approval for good. A first implementation refused for a reason no retry can pass abandons the workflow: the approved base is no longer an ancestor of the local default branch ("the approved base is no longer on the default branch", for example after a squash merge replaced it), the default branch changed the plan's own paths, or the plan is bound to a ticket revision or manifest that is no longer current. The runtime records `workflow.abandoned` with the reason and cancels the run (`run.cancelled` with `abandoned: true`), which frees the slot, and deferred approvals go through. A HEAD on another branch that does not descend from the base, a busy writer slot, or a git failure abandons nothing. The steward treats an abandoned workflow as a replan, not a failed cycle.
- **Repairs and graphs.** Repairs continue on the workflow's actual base while it is an ancestor of HEAD. A resumed task graph keeps the base its completed tasks were built on.
- **An attempt that changes nothing** counts as one failed attempt. While the plan's `max_attempts` allows, the runtime starts the next attempt at once (`attempt.retrying`, trigger `no_change_retry` or `repair_retry`). Its prompt starts with a follow-up saying no file changed and restating the acceptance criteria. Only after the budget is spent does the workflow fail.

## Amendment (2026-12-06): bounded retry of a failed check

Flaky tests in other parts of the workspace failed unrelated candidates and used up the steward's attempts. Required checks now get a bounded retry.

- **What is retried.** A required check whose result is Failed is retried in place, up to `LUUNA_CHECK_RETRIES` times. The default is 1 and the maximum is 5; this is a temporary limit until it moves into project settings.
- **How.** A retry uses the same recipe, worktree or checkout and candidate identity, and runs only after the unchanged-code checks pass.
- **What is never retried.** Blocked, timed-out, cancelled, interrupted and budget-stopped results.
- **Evidence.** Every attempt keeps its artifacts (`.r<n>`) and a durable attempt event with its full result.
- **The recorded outcome.** The last attempt is the recipe's recorded outcome, and earlier attempts never veto it. A fail-then-pass is recorded as passed with a flake (`candidate.check_flaky` / `baseline.check_flaky`), never silently.

## Amendment (2026-12-12): a manual repair after hands-off stopped (luuna-6bc5)

When hands-off driving stopped (for example its automatic repair budget ran out), a person's manual repair recorded a new candidate and left the workflow `validating` forever: nothing called validate, and the steward's nudge only acts at autonomy level Run.

- **Validation after a stop.** When a writer settles on a workflow that was approved hands-off, whose driving has stopped, and which is `validating` with a pending candidate, the runtime validates that candidate itself with the approval's reviewer provider and model, with automatic repair off. It records `workflow.validation_started` (with the candidate hash and the next step) or, if validation is refused for a reason other than a busy slot, `workflow.validation_refused` with that reason. A busy slot is retried. A restart that interrupts such a candidate (one recorded after the stop) before its validation finishes starts that validation again at startup, still with automatic repair off. If hands-off is resumed while that validation runs, a failed check or review hands the repair to the runtime with the resumed settings.
- **Manual workflows stay client-driven.** A workflow that was never approved hands-off keeps its current behaviour: the client calls validate after implement or repair.
- **Resuming hands-off.** `POST /api/v1/runs/{id}/hands-off {by, provider?, model?}` (`lu run hands-off <run> --as <name>`) resumes driving under the workflow's existing approval. It refuses a workflow that was never approved hands-off, one that is already driving, and a failed workflow (repair it first). It records `workflow.hands_off` (with `resumed_by`) and `workflow.hands_off_resumed` in one transaction and starts the driver. Publication still follows the manifest's policy, and merging stays the developer's.
- **The steward** counts a workflow as stopped only when its latest hands-off event is the stop, so a resumed workflow is not counted as failed.
