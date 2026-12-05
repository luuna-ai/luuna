# ADR 0083: Cancel settles a workflow with no work running, and stale plans show as stale

Date: 2026-12-01. Status: accepted. The owner was left with three approved workflows whose writers never started, stuck in the board's Implementation column, because `lu run cancel` refused them. This record builds on [ADR 0004](0004-service-lifecycle.md) (cancellation), amends the context sentence of [ADR 0075](0075-stopped-workflows-never-block.md) about `paused` and `testing_blocked`, follows the `plan.superseded` precedent of [ADR 0009](0009-candidate-validation-review.md), and extends the board projection of [ADR 0027](0027-v1-advertised-scope.md) point 4.

## Context

1. `POST /api/v1/runs/{id}/cancel` (`lu run cancel`) stopped only a run the runtime owned a worker for. Every other non-terminal run answered 409 "run has no active local process". A workflow that is `approved` but whose writer never started has no process, so it could never be cancelled, and `lu dismiss` accepts only stopped states (`failed`, `interrupted`, `paused`, `testing_blocked`, `cancelled`), so it could not be set aside either. The same refusal already applied to `plan_ready`, `discovered`, `paused` and `testing_blocked`.
2. When a ticket is edited its revision advances, and a plan bound to the earlier revision can no longer be scheduled (the scheduling gate refuses it: "re-plan before scheduling"). The board still showed that run as `approved` in Implementation with "Next: implement (g)".

Options considered:

- **Widen `dismiss` to `approved`.** Rejected: dismissal keeps the state, so the run would still look ready and still count as live work.
- **Cancel stale plans automatically when a ticket is edited.** Rejected: ticket revisions change in several paths (including the Missions projection), and planning again already supersedes the earlier plan.
- **A new `stale` run state.** Rejected: schema, client and exhaustiveness churn for what is a display fact derived from two recorded numbers.

## Decision

1. **Cancel settles an idle workflow.** `RunState::cancellable_without_worker()` is true for `discovered`, `plan_ready`, `approved`, `paused` and `testing_blocked`: non-terminal states in which no worker runs and the next step is the developer's. Each already had a structural transition to `cancelled`. For such a run, with no owned worker, the cancel route calls `Store::cancel_idle_run`: one immediate transaction moves the run to `cancelled` and appends a `run.cancelled` event whose payload carries `reason` ("cancelled while approved; no work was running") and `previous_state`. The answer is 200 with the cancelled run. Plans, approvals, attempts, candidate evidence and metadata are not touched.
2. **Active work keeps its semantics.** A run with an owned worker is signalled and answers 202, as before. A terminal run answers 200 unchanged, and cancelling again writes nothing. Any other state without a worker (for example `validating`, `reviewing`, or a `running` run whose worker already returned) still answers 409 "run has no active local process".
3. **No race with Implement.** The route holds the runtime's active map while it decides and writes. Implement leaves `approved` and registers its worker under the same map, and every site takes the active map before the store, so a run is either cancelled as idle or started, never both.
4. **Stale plans show as stale.** A ticket card is stale when its latest workflow is `plan_ready` or `approved`, the run's `metadata.ticket_revision` is a number, and it differs from the ticket's current revision. A stale card is placed in Discovery / plan (its next step is the next plan revision) and carries `stale: true`; the desktop shows a "stale plan" badge, the terminal board line says "stale: the ticket changed after this plan; plan again", and the card's next step reads "Stale: plan again (p)". The run's state is unchanged and it can still be cancelled. A run without `metadata.ticket_revision` is never stale. The desktop and terminal projections apply the same rule.

## Consequences

The owner's approved-but-never-started workflows are cancelled with `lu run cancel <run>`. Cancelled work then leaves the Implementation column and can be planned again. Candidate evidence of a `paused` or `testing_blocked` run that is cancelled keeps its own status; repair and publication already refuse a cancelled run.

Not changed: the desktop offers Cancel only for active work; cancelling a run in a working state that has no worker is still refused; ticket status projection is untouched. A Missions-backed ticket edited outside Luuna shows stale only once the runtime has reconciled its new revision.

## Evidence

- `crates/luuna-domain/src/lib.rs` `only_idle_states_are_cancelled_without_a_worker`: all 16 states, true for exactly the five, each with a `cancelled` transition.
- `crates/luuna-storage/tests/cancel_idle.rs` `cancelling_an_idle_workflow_settles_it_once_and_refuses_working_runs`: `plan_ready`, `approved` and `paused` settle with the event payload, repeat writes nothing, a running run is refused, an unknown run is not found, and the state survives a reopen.
- `crates/luuna-runtime/tests/withdraw.rs`: `an_approved_workflow_that_never_started_is_cancelled_and_the_ticket_can_be_planned_again`, `a_plan_ready_workflow_is_withdrawn_before_approval`, `a_ticket_edit_leaves_the_approved_plan_approved_but_stale_and_cancel_still_settles_it`.
- `crates/luuna-tui/src/projections.rs` `stale_tests::a_plan_for_an_earlier_ticket_revision_is_stale_and_waits_for_a_new_plan`; `packages/api-client/test/board-stale.test.ts`; `apps/desktop/src/BoardStale.test.tsx`.

## Amendment (2026-12-05): a validating run whose checks never started is idle

After the writer finishes, a workflow waits in `validating` with a `pending` candidate until the developer starts its checks. No worker owns it. Decision 2 refused to cancel it, and opening a new plan revision superseded only `plan_ready` and `approved` runs, so after a ticket edit and re-plan the old run could not validate (its approval was stale), could not be cancelled (409) or dismissed, and project purge counted it as busy until a restart.

- `Store::cancel_idle_run` also settles a `validating` run whose current candidate is `pending`. In the same transaction the candidate becomes `cancelled` with a reason. Once its checks have started (candidate `validating` or later) a worker owns the run and the refusal stands. `RunState::cancellable_without_worker()` is unchanged, because the state alone does not say whether checks started; the route sends `validating` runs with no worker to storage, which decides.
- Opening a new plan revision cancels that plan's `validating` runs whose candidate is still `pending`, together with the `plan_ready` and `approved` ones, with a `plan.superseded` event that says the candidate's checks never started.

Evidence: `crates/luuna-storage/tests/writer.rs` `pending_candidate_can_be_superseded_but_running_checks_cannot` and `cancel_settles_a_validating_run_only_while_its_candidate_is_pending`; `crates/luuna-runtime/tests/writer.rs` `a_validating_run_whose_checks_never_started_can_be_cancelled` (cancel answers 200, then dismiss works).
