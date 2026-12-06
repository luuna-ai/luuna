# ADR 0103: A scout swarm proposes a ticket's plan; a standing approval is a hashed human policy

Date: 2026-12-06. Status: accepted (the owner accepted it on 2026-12-06); implemented 2026-12-06 (`scout_session.rs`, `approval_policy.rs`). The plan revision's own provenance field is not added yet (luuna-f642); provenance is the plan's idempotency key `scouting:<id>` and the `scouting.plan_proposed` event. Takes up runtime ticket `978b30c0` (Missions `luuna-ac3a`). Builds on exploration ([ADR 0088](0088-lu-explore.md)), the advisory roles `repository_lead` and `project_orchestrator` with `derived_from`, hash-bound plan approval, bounded repair and publication. Keeps "the developer controls merging; no automatic merge in v1".

## Context

After creating a ticket the developer must also write its plan by hand (`lu plan create` with paths, criteria and budgets), and then approve it. The owner wants an option where read-only scouting agents check the ticket against the project's expertise (Atlas memory, Beacon prompts, Intent, the code) and write a complete plan. That plan then moves through implement, validate, review, repair and publish without the developer in the loop.

Most of the parts exist:

- `crates/luuna-runtime/src/explore_session.rs` runs sandboxed, read-only Pi explorers with per-explorer budgets, schema-checked results and a synthesis step.
- Advisory plan tasks record proposals, and the next revision can copy one by `derived_from` (`writer.rs`, `graph.rs`).
- `approve_plan` (`writer.rs`) binds an approval to the exact plan hash and the ticket revision.

Two things are missing: a scouting run scoped to one ticket that ends in a plan revision, and any way to approve without a click. AGENTS.md forbids bypassing approval.

## Decision

1. **Scouting run.** `POST /api/v1/tickets/{id}/scouting` starts a run of `kind = "scouting"` that reuses the explore-session supervisor, sandbox, budgets and accounting. Each scout gets one slice of the ticket and returns `luuna-scout-result/1`. A result cites Atlas record ids, Beacon `name@version#hash`, Intent ids and `file:line` evidence. Scout inputs come from an allowlist of stores; imported history is never loaded. `GET …/scouting/{sid}` shows the run and `POST …/cancel` stops it.
2. **Proposed plan.** When the run settles, the runtime creates the next plan revision through the normal plan-create path. Hashing and schema validation are unchanged, and the revision records the scouting run and evidence hashes as its provenance. It never edits an approved revision. If the ticket revision moved during scouting, the result is a conflict, and the runtime does not quietly scout again.
3. **Standing approval policy.** A project may have an `approval_policy` record. Only a person writes it, through a client that requires acknowledgment; agents never write it. It is versioned and hashed, and it sets:
   - allowed repositories and path globs;
   - maximum budgets for cost, tokens, workers and repair attempts;
   - forbidden kinds of change: dependency or lockfile edits, migrations, secret paths, CI;
   - whether a passing baseline is required;
   - an expiry.

   Inside `approve_plan`, the runtime evaluates the policy against the exact plan hash and ticket revision, after the existing gates. If every rule passes, it records an ordinary approval with `approved_by = "policy:<id>@<hash>"` and the result of each rule. If any rule misses, the plan waits for a person. Scope never widens after approval: new paths or more budget mean a new revision, which is evaluated again.
4. **What stays human.** A person still:
   - writes or changes the policy;
   - resolves hash mismatches and stale revisions;
   - performs irreversible external actions beyond the configured publication mode;
   - merges.

   "Out of the loop" ends at a published branch or pull request ready for review.
5. **Contracts and clients.** New schemas: `scout-result` and `approval-policy`. The approval schema gains approver kind `policy` with the policy hash. New catalog actions: `scout.start`, `scout.get`, `scout.cancel`, `approval_policy.get` and `approval_policy.set` (human only). The TUI gets a Scout action on a ticket, a progress panel and a view of the plan revision's diff. The desktop gets the same, plus the policy editor.

## Consequences

- A plan's provenance becomes a scouting run, and an approval can name a policy. Audits show both.
- The cost of N scouts counts against the ticket's cumulative usage under an exploration-style budget.
- Scouts read untrusted ticket and memory text. Read-only tools, the OS sandbox, contract validation and the policy's path limits bound what a prompt injection can achieve. It can never write policy.

## Implementation order (no two steps share a file)

1. Docs: this ADR, accepted by the owner.
2. Contracts: `schemas/` (new schemas, the approval change, the catalog).
3. Runtime scouting: `scout_session.rs`, `scout_schema.rs` and the routes in `lib.rs`.
4. Runtime policy: `approval_policy.rs`, the hook in `writer.rs` and `tests/approval_policy.rs`. Step 3 owns `lib.rs` and wires this step's handlers into it.
5. TUI: `crates/luuna-tui`.
6. Desktop: `apps/desktop`, `packages/api-client`.
7. Docs: `docs/CURRENT-ARCHITECTURE.md`.
