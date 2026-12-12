# ADR 0106: A self-healing, self-improving loop: watch the application, turn every error into a hands-off pull request

Date: 2026-12-06. Status: accepted (the owner asked for it on 2026-12-06: "a feature to run the given application … jev agents monitor the console for errors and as soon as one is spotted start the hands-off autonomous cycle … a forever self-improving harness"). Builds on jev and `lu watch` ([ADR 0099](0099-run-audits-and-jev.md)), exploration ([ADR 0088](0088-lu-explore.md)), scouting and the standing approval policy ([ADR 0103](0103-scout-swarm-and-standing-approval.md)), hands-off workflows and adoption ([ADR 0105](0105-hands-off-workflows.md)). Keeps "the developer controls merging".

## Context

Each piece of an autonomous loop exists:

- jev files one deduplicated ticket per new warning, error or crash in the application's output.
- `lu tickets adopt` turns an issue into a runtime ticket.
- `lu scout` proposes a plan.
- A human-written standing policy approves it.
- Hands-off implements, validates, reviews, repairs and opens a pull request.

But a person, or a script on the developer's machine, still has to connect them. On 2026-12-06 that script was a 150-line poller in a Claude Code session, and every gap it papered over was a product gap: stale plans, paused repairs, policy refusals nobody saw. jev also runs only in the client (`lu watch`), so the runtime never sees the application run.

## Decision

1. **Autonomy is a human-written project setting, like the policy.** `luuna-autonomy/1` is stored and versioned like the approval policy. It is written only through `PUT /api/v1/projects/{id}/autonomy`, with a person's `acknowledged_by`, and agents never write it. Its fields:
   - `enabled`;
   - `pick_up`: which open issues the loop takes, by label (for example `jev`, `dogfood`) or `all`;
   - `max_concurrent` workflows;
   - `max_new_per_day`;
   - `max_cycles_per_ticket` (default 3);
   - `explore_every_hours` (0 means never);
   - `watch`: the application recipe to run, described in point 4;
   - `paused`.

   `lu autonomy pause` and `lu autonomy resume`, and a desktop switch, stop and start the loop at once. Pausing is the kill switch and never needs a hash.
2. **The steward.** One runtime task per enabled project, resumed at startup like the hands-off drivers. On each tick it does the following:
   1. Adopt matching open issues.
   2. Scout tickets that have no current plan.
   3. Evaluate each proposed plan against the standing policy.
   4. Approve passing plans with `hands_off`.
   5. Re-plan a plan that went stale on a moved base or manifest.
   6. Resume paused repairs when the writer slot frees.
   7. Retry a publication whose failure is transient.

   Every step calls the ordinary handlers, so every gate applies unchanged. Every decision is a durable `autonomy.*` event with a reason. A plan the policy refuses is not dropped: it gets a `needs-human` label and the failing rules in a comment, and it appears in `lu home` under "needs you".
3. **Loop safety.** A ticket gets at most `max_cycles_per_ticket` scout→publish cycles. A jev fingerprint that recurs after its fix was merged reopens its ticket once; a second recurrence escalates it to `needs-human`. The steward never edits the policy, the autonomy setting or the manifest, never merges, and never runs more than `max_concurrent` workflows. It counts its own failures, and three failed cycles in a row pause the project with the reason.
4. **The runtime watches the application.** `watch` names a manifest recipe (for example `run` = `npm run dev`). `POST /api/v1/projects/{id}/watch` starts it under runtime supervision in the registered checkout, with the developer's permissions as in ADR 0099 and outside any sandbox. The runtime streams its output through jev's deterministic triage and files new incidents as runtime tickets labelled `jev`, with the same redaction and fingerprinting. When a pull request the loop opened is observed merged (`publication.integrated`) and the checkout's HEAD moves, the watch restarts the application on the new code, so a fix is verified by the next run. `lu watch` stays as the client-side form.
5. **Self-improvement.** Every `explore_every_hours`, the steward starts a read-only exploration (ADR 0088). Its ticket proposals are accepted as tickets labelled `explore`, and the loop picks them up when `pick_up` includes `explore`. Memory and check proposals still need a person, because they change what agents believe and what counts as evidence.
6. **Clients.** The terminal gets `lu autonomy [project]` (status, the last decisions, what needs you), `lu autonomy set <file> --as <name>`, `lu autonomy pause|resume`, `lu watch-app start|stop|status`. The desktop gets an Autonomy panel with the same controls and a live feed of `autonomy.*` events.

## Consequences

- A developer who has written a policy and an autonomy setting and started a watch is out of the loop until a pull request is ready to merge, or until the loop says it needs them and why.
- Everything the loop does is an event with a reason, auditable with `lu run audit` and the project event log.
- Merging stays human, so a wrong fix costs a closed pull request, not a broken main branch. The watch restart after merge is what closes the loop.
- The loop is only as good as the gates it calls. The dogfood tickets of 2026-12-06 (luuna-26b9, luuna-ac47, luuna-15d2, luuna-8fca, luuna-1e92, luuna-3f04) are prerequisites for it to run unattended.

## Amendment (2026-12-06): the personal manager agent, and liquid rules

The owner clarified the roles.

- **Each project drives itself.** The steward of points 2 and 3 is runtime code in every project. It scouts, approves under the standing policy, runs hands-off and publishes. It stops for a person only on work it has labelled `needs-human`, and that label should be rare.
- **One manager agent oversees every project.** The owner's durable assistant (the app agent host of [ADR 0102](0102-app-agent-host.md), first used by Daily Workspace) is a manager, not a developer. It knows every registered project's state: tickets, runs, steward decisions, `needs-human` items and open pull requests. It answers the owner's questions by routing each one to the right project, run or ticket. It prompts the owner through what needs them, and it turns the owner's instructions into actions. It never writes code, and it is never the steward.
- **No hard limits; every rule is a setting.** The policy, the autonomy setting and the manifest checks are all settings. The owner changes them by telling the manager.
  - The manager drafts the change.
  - The change takes effect when the owner confirms the exact diff and hash in Daily Workspace or the Luuna desktop.
  - The confirm step is enforced by the application, not by the model. The manager's app profile may propose changes to authority (policy, autonomy, approving a refused plan) but may not apply them. It may do everything else directly: read status, explain, start a scout, pause or resume the loop.

  The assistant reads untrusted text (ticket bodies, logs, pull request comments). This one boundary keeps an injected instruction from becoming the owner's decision, and it is the only boundary.

## Amendment (2026-12-12): a merge moves the base a waiting plan's baseline binds

Every merge to the default branch moves the current base, and a baseline binds only the current base (luuna-9e7c). A plan that fails the standing policy only on `baseline` is handled this way:

- **One baseline at the current base.** The steward starts a baseline at each repository's current base, not at the plan's base. It starts none when the latest baseline is already at that commit and manifest hash, or one it started this process is still pending, so many waiting plans share one baseline. A refused start (another baseline running, the active-run limit) is tried again next tick and recorded as `autonomy.baseline_refused` once per reason. A baseline a restart interrupted is started again.
- **A stale waiting plan is scouted again.** When the current base is no longer the plan's base, no baseline can ever bind the plan. The steward records `autonomy.replan` with both commits and scouts the ticket again on the new base. Like the replan of the 2026-12-12 amendment to ADR 0105, it uses one of the ticket's cycles but is not a failed cycle.
- **Nothing is silent.** A plan that waits says on what: the running baseline, a refusal, or a baseline at the current base that failed. A failed baseline is not restarted; the plan waits until a person fixes the default branch or runs the baseline again.
- **No reuse of evidence across commits.** Manifest checks do not declare which files they read, so the steward cannot tell that a docs-only merge left them unchanged. It runs a new baseline instead.

## Amendment (2026-12-12): a workflow that spent its budget is scouted again (luuna-020e)

A hands-off workflow whose plan ran out of budget (repairs, attempts, time or cost) pauses with "re-plan required". The steward counted that paused workflow as the ticket's current work, so it never scouted the ticket again, and it offered the paused run a repair every tick that the budget gate always refused. On the 2026-12-08 drive seven tickets sat this way until a person scouted them by hand.

- **Spent means the repair gate says so.** A stopped workflow has spent its budget when the repair gate refuses its current candidate with a budget error. A stale binding or a busy slot is not a spent budget.
- **Not current work.** A hands-off workflow that spent its budget no longer counts as the ticket's current work, so the steward scouts the ticket again. The stop is still a failed cycle: it counts toward `max_cycles_per_ticket` and toward the three failed cycles in a row that pause the project. After the cycle limit the ticket is labelled `needs-human`, as before. A workflow a person drives by hand keeps waiting for that person.
- **The scouts see what failed.** The new scouting names the spent workflow (`previous_workflow`). Its document and view carry `prior_attempt`: the run, why it stopped, the checks that did not pass on its newest checked candidate, and the findings of its newest review that did not pass. Every scout's assignment carries the same as untrusted data, with a note asking for a plan that makes those checks pass, answers those findings and fits one budget. `autonomy.scouting_started` and `autonomy.cycle_failed` name the workflow and the reason.
- **No futile repairs.** The steward no longer offers a repair to a paused run whose budget is spent, so the event log does not grow every tick and the paused runs behind it get their turn.

Budgets themselves are unchanged: a plan's budget, and what a stopped writer reserves, stay as they are.

## Amendment (2026-12-12): a person hands a needs-human ticket back (luuna-2529)

The steward rebuilds each ticket's cycles and `needs-human` state from its `autonomy.*` events, so removing the label did nothing: a ticket that used its cycles on a full disk stayed handed over after the disk was cleaned.

- **An explicit hand-back.** `POST /api/v1/tickets/{id}/autonomy/return` (`lu plan autonomy-return <ticket> --as <name> --reason <why>`) takes a person's name and a reason, like pause and resume. It removes the `needs-human` label and records `autonomy.returned`, which resets the ticket's cycles and needs-human state, so the steward scouts it again with a fresh `max_cycles_per_ticket`. A ticket the steward has not handed over is refused with 409. Removing the label alone still changes nothing.
- **Infrastructure failures are not the ticket's cycles.** A scouting run that could not create its worktree records `autonomy.cycle_failed` with `infrastructure: true`. It does not use one of the ticket's cycles, but it still counts toward the failed cycles in a row that pause the project, so a broken disk stops the steward instead of retrying every tick. A restart already did not count (`autonomy.scouting_interrupted`), and a hands-off workflow continues after a restart.
