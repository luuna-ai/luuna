# ADR 0104: Missions writes every record in one canonical key order

Date: 2026-12-06. Status: accepted (the owner chose "canonical order now" on 2026-12-06). Revises the byte compatibility with the Go Seeds tool that `crates/luuna-missions` kept for record rewrites ([ADR 0053](0053-native-component-runtime.md) context). Fixes the cause class behind ticket luuna-6c77.

## Context

`.luuna/missions/*.jsonl` is tracked in git with `merge=union`, which keeps every distinct line from both sides of a merge. Reads take the last line for an id. Rewrites refuse a file that holds an id twice, so one duplicate blocks every claim, update and close, and the runtime's ticket edit too ("Missions refused the request").

Duplicates appear whenever two lines describe the same record with different bytes. On 2026-12-05 this happened in this repository. `doctor --fix` had written keys in sorted order, while the CLI and runtime write `id` first. A second path remained after that fix. `RecordState::merge`, a port of Go's `recordState.merge`, keeps a stored line's key order and appends newly set keys at the end. So two edit histories that reach the same state produce different lines, and a union merge keeps both.

## Decision

1. Every Missions write (create, claim, update, close, block, dependency changes, breakdown, doctor and the runtime's adapter) emits known keys in the record struct's order, followed by unknown keys sorted by name with their values unchanged. A rewrite normalizes the lines it writes, so identical records are byte-identical whatever their history.
2. This departs from byte-for-byte compatibility with the Go tool's rewrites. Field names, value encodings and readability by older tools are unchanged. Only key order differs, and JSON readers ignore it.
3. `doctor --fix` stays the repair for stores that already hold duplicates. It keeps the newest `updatedAt` (ties: the later line) and reports which line it kept. Every duplicate refusal names `lu tickets doctor --fix`.
4. `crates/luuna-runtime/tests/onboarding_stores.rs` drives the onboarding sequence through the real runtime in both store modes, plus a simulated union merge. After every step it asserts no duplicate ids and canonical lines.

## Consequences

- The tests that pinned Go's rewrite bytes now pin the canonical form.
- A store last written by the Go tool converges to canonical order as records are rewritten. Running `lu tickets doctor --fix` once converges it immediately.
