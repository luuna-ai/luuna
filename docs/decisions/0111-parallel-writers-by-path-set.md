# ADR 0111: Writers share a repository when their paths do not overlap

Date: 2026-12-12. Status: implemented 2026-12-12 for the owner's ticket luuna-553b (runtime ticket `925029ad`), which asks for this behaviour. Amends [ADR 0008](0008-approval-worktrees-writer.md) (decisions 4 and 5) and [ADR 0009](0009-candidate-validation-review.md) (the one-writer re-check at admission).

## Context

Every writer took the whole repository: one active worktree lease per repository, enforced by a unique index and re-checked in the transaction that admits implementation, a repair or a re-baselined repair. In Luuna's own repository most tickets touch one crate, so two approved plans for different crates waited for each other although no file could collide.

## Decision

1. **A setting.** `LUUNA_WRITERS_PER_REPOSITORY` (1 to 4, the runtime's four active runs; default 1) says how many writers may hold one repository at a time. Any other value stops startup. An in-process runtime keeps 1 unless `AppState::with_writers_per_repository` says otherwise. The default is today's rule: one writer per repository, whatever the paths.
2. **Writer paths.** A plan's writer paths in a repository are the task paths of its tasks there. The scope guard and the post-session judgement already keep a writer inside them (ADR 0008 decision 6), so they bound what it can change. Two writer paths overlap when they are equal, either is `.`, or one is a directory prefix of the other, compared without ASCII case because macOS and Windows checkouts are case-insensitive.
3. **Admission.** With a limit above 1, a writer may take a repository while fewer than the limit hold it and none of them has a writer path overlapping one of its own. Holders are the workflows with an active lease there and the workflows admitted to implementation with the repository in their plan whose worker has not leased yet; a holder whose plan cannot be read counts as writing `.`. The same rule runs in the admitting transactions (`begin_implementation`, the repair and re-baselined repair starts) and when a worktree is leased, so a race between two requests cannot admit overlapping writers. The early checks in the implement, task-graph and repair routes ask the store (`Store::writer_slot_refusal`) rather than reading leases themselves.
4. **Shared files serialize by listing them.** A writer can change a shared file such as `Cargo.lock`, `capability-catalog.json`, a crate's `lib.rs` or `commands.json` only when its plan lists it (or a folder holding it), so two plans that both need it overlap and queue. Nothing else serializes them.
5. **Refusals keep their words.** Every refusal names the holding workflow and still says "already has an active writer" and "one writer per repository" (with "for overlapping paths" or "beyond that limit" when the limit is above 1), because the terminal, the desktop app, the hands-off driver and the waiting-repair queue read those words as a busy writer slot.
6. **Storage.** Migration 17 replaces the unique index `one_active_lease_per_repository` with a plain index. A workflow still holds at most one active lease per repository; leasing refuses a second.
7. **Restarts keep the limit.** `runtime.started` records `writers_per_repository`, and `lu restart` starts the replacement with the stopped runtime's limit, as it already does for the data folder and the writer drain.

## Consequences

- Unchanged at the default: every admission, refusal and queue behaves as before.
- Publication still waits while any writer holds the repository, and the repairs-first and pipeline-lane holds still apply project- or repository-wide. Both are conservative and may slow a busy repository; relaxing them is a follow-up.
- Concurrent writers start from the same base and may each change `main` once merged; base-follows-main and the publication refresh (ADR 0105 amendment, luuna-5d9d) handle the later one.
- An older runtime refuses a database at schema 17 (ADR 0016); a rollback needs the backup taken before the migration.
