# ADR 0110: Scouting breaks a ticket too big for one writer attempt into ordered child tickets

Date: 2026-12-12. Status: implemented 2026-12-12 for the owner's ticket luuna-e286 (runtime ticket `f8fb0ccc`), which asks for this behaviour; the thresholds below wait for the owner's review. Amends scouting ([ADR 0103](0103-scout-swarm-and-standing-approval.md), decision 2) and the steward ([ADR 0106](0106-self-healing-loop.md)).

## Context

Ticket `9ba622f7` (base follows main) failed twice: the writer wrote only a design doc, which review blocked ("documents a proposed contract but does not implement"), and the repair writer settled without changes. The scouts had seen the scope: the change touched new routes, storage and clients. One plan handed the whole of it to one writer attempt.

## Decision

1. **Size.** A plan is too big for one writer attempt when it would write more than 8 paths across at least two subsystems, or touch 4 subsystems or more (`scout_schema::oversized`). A subsystem is `<repository>/<kind>/<name>` under `crates`, `apps`, `packages`, `services` or `libs`, otherwise the repository's top folder.
2. **Scouts propose the parts.** A scout result may carry `proposal.parts`: 2 to 6 ordered parts, each with a title, an intent, 1 to 8 paths in the ticket's repositories and its own criteria. The scout prompt asks for them only when the change is that big. They are checked like the rest of the result.
3. **The runtime files them as child tickets.** When a feature ticket's proposed plan is oversized, scouting opens no plan. It takes the first proposed breakdown in scout order, or else one part per subsystem in the order the scouts named them, and creates one ticket per part through the ordinary ticket-create path (Missions when components are enabled). Each child is titled `<parent>, part n of N: <part>`, names the parent and the parts before it in its intent, carries the parent's type, priority and labels plus `breakdown-part` (past the label limit, labels are dropped from the end but never one the project's `pick_up` names), and is keyed by the parent's revision and its place, so scouting the same revision again finds the children instead of filing them twice. Under the same component lock planning holds, the parent's revision and its Missions source are checked first (`missions::ensure_current`), so a parent edited, closed or blocked while scouting ran gets no parts. The run settles with `children` and records `scouting.broken_down` on the run and the project.
4. **A part is planned whole.** A ticket labelled `breakdown-part` is never broken down again, so a breakdown cannot recurse. Nor is a `testing_setup` ticket: it establishes the project's baseline in one plan, and its parts would lose the purpose that admits that plan.
5. **The steward plans the parts in order.** Its ledger folds the project's `scouting.broken_down` events whoever started the scouting, a person's `lu scout` included; a breakdown is not a failed cycle. A `breakdown-part` ticket no breakdown event names yet is not picked, so a part filed a moment before the event is recorded never runs out of order. Breakdown records its event under the component lock, and the steward re-reads its ledger under that lock before it starts scouting a ticket, so a parent a person's scouting just broke down is not scouted again. Each part waits until the part before it is closed; the parent waits while any part is open. When every part is closed, the parent is marked `needs-human`: a person closes it, or returns it to plan what is left.

## Consequences

- A scouting run can end with child tickets and no plan; clients show `children` on the run.
- The order lives in the steward's ledger, not in Missions dependencies: `lu tickets ready` lists every part. Writing the order into Missions (`block <part> --by <earlier part>`) is a follow-up.
- A breakdown that fails part-way leaves the parts it filed; the run fails, and the steward leaves those parts alone until the next scouting of the same revision files the rest and records the event (or is refused if the parts differ). A person can still scout or close them by hand.
