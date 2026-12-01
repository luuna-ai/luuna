# ADR 0075: A stopped workflow never blocks the developer

Date: 2026-12-01. Status: accepted. Builds on [ADR 0027](0027-v1-advertised-scope.md) point 4 (the Home summary) and [ADR 0004](0004-service-lifecycle.md) (cancellation).

## Context

Home lists every workflow whose latest run is `failed`, `interrupted`, `paused` or `testing_blocked` under "Needs attention". The entry named the run and its state and nothing else. A developer whose Daily Workspace ticket failed on 13 November still saw it at the top of Home on 1 December and read Luuna as blocked.

Nothing was held: the run had released its worktree lease, no writer slot was taken, and every other ticket and project could start work. The writer had failed because plan r4 only allowed changes under `src` while the acceptance criterion needed `docs/` and `AGENTS.md` ("writer settled without changing any file"). Home did not say that, did not say what to do next, and had no way to set the entry aside. A `paused` or `testing_blocked` workflow with no active process cannot even be cancelled ("run has no active local process"), so it stayed on Home until someone repaired it.

## Decision

1. **Every stopped workflow says why and what next.** Home (TUI, `lu home` and the desktop) reads the newest events of each listed run and shows the recorded reason, the matching fix from the failure explanations, and a next step: plan the ticket again (or repair, or fix the check), or dismiss it. It also says that everything else stays usable. Reading the reason is best effort: an unreadable event page leaves the entry as it was and never fails Home.
2. **Dismiss, never delete.** `POST /api/v1/runs/{id}/dismiss` (`lu dismiss <run>`, the desktop's Dismiss button) takes a `failed`, `interrupted`, `paused`, `testing_blocked` or `cancelled` run off Home. It writes `metadata.dismissed = {state, revision, at}` and a `run.dismissed` event in one transaction. The run's state, revision, events, attempts and candidate are unchanged, so repair, re-validation and planning again still work. A run that still has an active worker is refused (cancel it first), and so is one that is still working.
3. **A dismissal covers one stop.** Home hides a run only while its state and revision equal the dismissed ones. A run that is repaired and stops again is shown again. Home counts the hidden runs and says the run list still has them.

## Consequences

A failed or stuck workflow can no longer leave Home looking blocked: it explains itself and can be set aside in one command, and no record is lost. The runtime's state machine and startup recovery are unchanged; recovery already settles runs that were working when the runtime stopped (`Store::recover_after_restart`).

## Evidence

- `crates/luuna-storage/tests/persistence.rs`: `dismissing_a_stopped_workflow_keeps_its_records_and_state`: a working run is refused, a failed run keeps its state and revision, one `run.dismissed` event is recorded, a repeat is a no-op, an unknown run is not found, and the dismissal survives a reopen.
- `crates/luuna-runtime/tests/api.rs`: `a_stopped_workflow_can_be_dismissed_and_a_working_one_cannot` covers the route, the 422 and 404 refusals and authentication.
- `crates/luuna-tui/src/projections.rs` `dismissal_tests`: the next step names `dismiss <short id>`, a dismissed stop is hidden until the run's state or revision changes, and the stop reason is the newest recorded one.
- `apps/desktop/src/Home.test.tsx`: the reason and Dismiss control render, a dismissed run is hidden and counted, and a failing event read leaves Home working.
- `node scripts/check-contracts.mjs` traces `runs.dismiss` to the typed client, the desktop control and the terminal command, and the Home surface to the `runs.events` read it now uses.
