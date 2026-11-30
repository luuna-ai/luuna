# ADR 0073: `lu migrate` moves a runtime-store project into its repository

Date: 2026-11-30. Status: accepted. Builds on [ADR 0062](0062-choosing-the-store-mode.md) (choosing the store mode) and [ADR 0067](0067-repository-store-by-default.md) (repository store by default). The last step of the repo-local plan.

## Context

New projects keep their records in their checkout's `.luuna/` (ADR 0067). Projects registered before that keep them in the runtime store under the data folder, and ADR 0062 refuses to change the mode of a project that already has tickets or memory, because a mode change never moves or merges records. Those projects need a way to reach the repository layout. The research behind the repo-local design said a migration should be offered, never forced.

## Decision

1. **One explicit action.** `POST /api/v1/projects/{id}/store-mode/migrate` with an optional `repository` (the project's first repository by default). It is `lu migrate` in the terminal and "Move records into this repository" in the desktop's store panel. Nothing migrates on its own.
2. **Copied whole, never merged.** Each runtime component store (`missions`, `atlas`, `beacon`, `roots`) is copied as it is into the checkout's `.luuna/<component>`. The ids in Luuna's database (Missions bindings, memory bindings) name records, not paths, so they keep resolving. A target store that already holds records refuses the migration. A target store that a fresh init created with no records is replaced.
3. **All or nothing.** The copy is staged in a private folder inside the checkout's `.git` folder. Only plain files and folders are copied; a link or special file refuses the migration. Each store is renamed into `.luuna/` only after every store copied, and a failed rename puts back what was already moved. The store mode is written last, and the stores moved aside are kept until it is written, so even a failed mode write puts the checkout back. A failure leaves the checkout and the mode as they were. Every folder from the data folder down to each runtime store must be a real folder, so a link never brings records from elsewhere into the checkout, and a runtime store still in the pre-ADR-0028 layout (`.seeds`, `.mulch`, `.canopy`) is upgraded first, exactly as a component call would.
4. **The runtime copy stays as a backup.** It is not deleted. The result and the `project.store_mode.migrated` event name where it is.
5. **The same guards as a mode change.** The checkout must pass ADR 0061's checks. A project with an unrecorded component write must retry that write first. A legacy upstream store in the checkout is refused, and the component lock is held throughout. When auto-commit is on (ADR 0068), the moved stores are committed like any other `.luuna` change.
6. **Repeatable.** Migrating a project that is already in that repository's mode changes nothing.

## Consequences

Every existing project can reach the repo-local layout with one command, and its tickets and memory then travel with the repository. Only a runtime-store project can be migrated; moving between two repositories, or back, still goes through an empty side, as ADR 0062 says.

## Evidence

`crates/luuna-runtime/tests/store_repository_git.rs`:
- A runtime project with memory and a ticket migrates into its checkout. The records are found there, and memory and the ticket keep resolving. The runtime copy stays, nothing is left staged in `.git`, the event is recorded once, and running it again changes nothing.
- A checkout whose Missions store already holds a record refuses the migration and is left byte for byte as it was, with no mode written.
- An unknown repository is refused.
- A legacy-layout runtime store migrates its records, and a linked runtime `.luuna` is refused before anything is read.
- A failed mode write puts the checkout back, and a retry then succeeds.

`node scripts/check-contracts.mjs` traces the new action to the client, the desktop control and the terminal command.
