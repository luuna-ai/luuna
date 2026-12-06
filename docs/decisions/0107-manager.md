# ADR 0107: The manager: autonomy levels, trust per project, kill switch, question digest and one identity

Date: 2026-12-06. Status: accepted (the owner's note "My dream of Luuna", 2026-12-06, which describes one durable assistant that brings the owner only the decisions). It amends [ADR 0106](0106-self-healing-loop.md) and keeps its naming:

- The **steward** is the runtime's deterministic loop for each project.
- The **manager** is the owner's durable assistant. It oversees all projects, routes questions, and drafts rule changes that apply only after the owner confirms them in the app. It never writes code and is never the steward. It runs on the agent host of [ADR 0102](0102-app-agent-host.md).

## Decision

1. **Levels.** `luuna-autonomy/1` gains `level`: `off`, `ask`, `propose` or `run`.
   - `off`: the steward does nothing.
   - `ask`: the steward starts nothing, and the manager surfaces what needs a decision.
   - `propose`: the steward adopts, scouts and drafts plans, and the owner approves each one.
   - `run`: the steward starts runs on approved tickets within the caps.

   The levels match intent tiers 0 to 3. The default for a new project is `ask`; the luuna project runs at `run`, because the owner wants projects to drive themselves. The setting is per project, so trust is per project.

   The setting also gains `models_allowed`, an optional `daily_spend_cap` (unset means none), `question_digest` and `quiet_hours`. Every change is a project event recording who made it and when, and the clients show that log beside the setting. Agents still never write the setting: the manager only drafts a pending proposal, which the owner confirms by its exact hash.
2. **Kill switch.** `lu autonomy pause --cancel-running` (in the desktop, "Stop everything") also cancels every active workflow, scouting and exploration of the project, through the ordinary cancel handlers. It records `autonomy.killed` with who did it and the run ids, and it needs no hash.
3. **Question digest.** The manager never interrupts. At each `question_digest` moment, outside `quiet_hours`, the runtime records one `manager.digest` event. The digest lists what newly needs the owner, each item with its next step:
   - refused plans, with their failing rules;
   - failed or paused steward runs;
   - intent questions;
   - pending proposals;
   - pull requests opened.

   Daily Workspace, both Luuna clients and the luuna Claude Code plugin render that event. `lu autonomy today` shows the day on one screen.
4. **One identity, two permission sets.** The manager has one name and voice, defined once as a Beacon prompt and used in Daily Workspace and in the runtime. It runs on two profiles that share memory (Atlas, tickets, intent) and never share tools:
   - `daily-workspace`: untrusted reads, app writes, no egress;
   - `manager`: project reads and propose-only authority.

   A test asserts that no profile combines untrusted-content reads with tools that change authority or start runs, so the lethal-trifecta guard keeps passing.
5. **Memory is the product.** Conversation ids survive an app relaunch (luuna-4cad). Routines while the app is closed are decided in luuna-539f.
6. **Order.** First comes the live end-to-end agent-host run on the Mac, with a `lu agent check` smoke so the only manual step is pasting the token (luuna-0dc1). The manager layer builds on that.

## Consequences

The owner reads one digest and one Today screen, confirms rule changes in the app and merges pull requests. Everything else belongs to the steward, within settings only the owner changes.

Tickets: epic luuna-6e0e, with luuna-2e60, luuna-9412, luuna-1f49, luuna-bd66, luuna-abd2, luuna-4cad, luuna-0dc1, luuna-dfce and luuna-539f. Daily Workspace: daily-workspace-119e.
