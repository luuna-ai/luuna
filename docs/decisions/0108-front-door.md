# ADR 0108: Two agents are Luuna's front door: the owner's manager, and an orchestrator per repository, the same from every harness

Date: 2026-12-06. Status: accepted (the owner, 2026-12-06: "bake that deep into the infrastructure … my personal assistant and the per-repo orchestrator … the underlying cornerstone … I should be able to drive everything like I have through Claude Code, or in the future from the GUI, from either my personal assistant or my per-repo orchestrator"). Builds on [ADR 0102](0102-app-agent-host.md) (agent host), [ADR 0106](0106-self-healing-loop.md) (steward) and [ADR 0107](0107-manager.md) (manager).

## Context

On 2026-12-06 the owner built Luuna by talking to one Claude Code session that drove the runtime. That session adopted tickets, scouted, approved, followed runs, nudged stuck ones, filed every pain point and reported in plain words. That working style was captured as the `luuna-orchestrator` skill. It is the product the owner wants, but it lived in one harness and in one person's home folder.

## Decision

1. **Three roles, one runtime.**
   - The **steward** (ADR 0106) is runtime code in every project. It does the work.
   - The **orchestrator** is a conversational agent for each repository. It knows that project, explains what the steward is doing, drives it on request (adopt, scout, baseline, nudge, file dogfood tickets) and asks the owner only for real decisions.
   - The **manager** (ADR 0107) is the owner's single assistant across every project. It routes each question to the right orchestrator and drafts rule changes for the owner to confirm.

   All three act only through the runtime's API and catalog, so every action has the same gates and events no matter who started it.
2. **The orchestrator is portable.** Its definition is a versioned Beacon skill, `luuna-orchestrator`, stored in Luuna's prompt store with its seed lessons, playbook, scripts and evals. `lu prompts skill export luuna-orchestrator --target claude|codex` installs it for Claude Code or Codex today. `lu orchestrator install [--target …]` installs it into a registered repository and seeds that repository's `orchestrator` memory domain. `lu init` offers it as a step. Pi and OpenCode exports follow.
3. **The orchestrator also runs on the agent host.** A per-project profile `orchestrator:<project>` has read tools over that project, plus the actions listed in point 1. Authority changes are propose-only, as for the manager. It runs the same instructions as the skill, so Claude Code, Codex, `lu ask`, the desktop and Daily Workspace all talk to one orchestrator with one memory.
4. **Memory.** Each repository's `orchestrator` Atlas domain holds its lessons. Its `.luuna/orchestrator/events.jsonl` (ignored by git) holds the orchestrator's own decisions. The skill's seed lessons are shared and versioned with the skill. A lesson that holds everywhere is promoted from a repository's domain into the seed through `lu prompts skill update`.
5. **Clients.**
   - `lu ask [project] "<question>"` talks to that project's orchestrator, or to the manager when no project is given.
   - The desktop gets a conversation panel for each project's orchestrator and one for the manager.
   - Daily Workspace's assistant is the manager.
6. **The skill's scripts are a bridge.** The `drive` and `nudge` scripts stand in for the steward until ADR 0106 ships. Every workaround they contain is a ticket, and each is deleted from the skill once its fix lands.

## Consequences

- The working style the owner liked becomes the product's default interface in every harness and client, not one session's habit.
- New repositories start with the orchestrator and the seed lessons, so nothing learned on 2026-12-06 is relearned.
