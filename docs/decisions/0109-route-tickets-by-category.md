# ADR 0109: Route each ticket by its category, so a bug or a chore is not planned like a feature

Date: 2026-12-12. Status: accepted (the owner asked on 2026-12-12 that tickets be routed "as either a bug, feature, or just different categories so that it doesn't need to do a 15-step implementation plan every single time it runs", in the runtime and in how tickets are worked). Amends scouting ([ADR 0103](0103-scout-swarm-and-standing-approval.md)) and the steward ([ADR 0106](0106-self-healing-loop.md)).

## Context

Every ticket got the same process: three scouts (code paths, expertise, tests), up to 40 acceptance criteria merged from their proposals, and a writer prompt with no guidance on how much design the work needs. A one-line bug fix or a docs correction paid for a feature's planning and came back with a plan several times longer than the change.

Missions already stores what kind of work a ticket is: `type` (`task`, `bug`, `feature`, `epic`) and free labels.

## Decision

1. **A category, derived, not stored.** `luuna_domain::TicketCategory` is one of `bug`, `feature`, `chore`, `docs`, `test`, `no-code`, `epic` or `task`. `Ticket::category()` derives it from the Missions `type` and labels, in this order:
   1. an `epic` is an epic;
   2. the first category label decides: `no-code`, `docs`, `test` or `ci`, `chore` or `refactor`;
   3. `bug` and `feature` are themselves;
   4. a `task` labelled `dogfood` is a bug report (AGENTS.md files dogfood reports as bugs);
   5. any other `task` keeps the full workflow (`task`).

   No record format changes, and every existing record keeps its bytes. Setting a category is an ordinary `lu tickets edit` of the type or a label.
2. **Scouting is sized by category** (`crates/luuna-runtime/src/routing.rs`):

   | Category | Scouts (default) | Criteria scouts may add |
   | --- | --- | --- |
   | feature, task, epic | code-paths, expertise, tests-checks | up to the plan maximum (40 in all) |
   | bug | code-paths, tests-checks | 3 |
   | test | tests-checks | 0 |
   | chore, docs | code-paths | 0 |
   | no-code | refused | — |

   An explicit `scouts` count still wins and takes areas in the category's order. `scouting.started` and the run metadata record the category; the steward's `autonomy.scouting_started` does too.
3. **The steward skips what needs no code.** Epics already waited for their children; `no-code` tickets now wait for a person too.
4. **The writer gets a short playbook.** Ahead of the ticket, the writer prompt carries the category's playbook: a bug starts from a failing test and keeps the fix small; a chore changes no behaviour; docs change no code; a test ticket changes product code only for a real bug; a feature decides its approach in a few lines first. A plain `task` gets none, as before.

Approval, validation, review, repair and publication are unchanged. The category is derived from the ticket revision a plan binds to, so it can never change under an approved plan.

## Consequences

- Bugs scout with two Pi sessions instead of three, and chores, docs and test tickets with one; their plans keep the ticket's own criteria.
- A ticket typed wrongly gets the wrong size of process. Fixing the type or label is the remedy, and the full workflow (`task`) stays the default when nothing says otherwise.
- Clients show the type and labels they already show; a dedicated category column can follow without a runtime change.
