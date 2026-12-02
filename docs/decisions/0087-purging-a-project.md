# ADR 0087: Purging a project

Date: 2026-12-01. Status: accepted. The owner asked for a way to start a project over. Removal ([ADR 0063](0063-removing-a-project.md)) keeps every record, and registering the same folders again brings all of them back, so the only way to start over was to stop the runtime and move the whole data folder aside. This record amends ADR 0063: its decision 1 ("nothing is deleted"), the 404 rule of its decision 2 for this one request, and its Consequences, which called deleting a project's records "a manual step".

## Context

A removed project stays in SQLite with `removed_at` set, and its `project-records/<id>/` folder, runtime-mode component stores, worktrees, artifacts and attempt folders stay in the data folder. Its ID stays taken. That is the right default, because removal must be undoable. A developer who wants the project gone needs a second, deliberate action that deletes those records. It must be just as safe: confirmed explicitly, refused while work is running, recoverable from a backup, and never touching the developer's own repositories.

## Decision

1. **Purge is a mode of removal.** `DELETE /api/v1/projects/{id}?purge=true&confirm=<id>`. It keeps the catalog entry `projects.remove` and its title. The client call is `removeProject(id, signal, { purge: true })`. The desktop has a "Delete project records" control in the project panel, whose button carries `data-capability="projects.remove"`. The terminal command is `lu remove-project <project> --purge --confirm`. The contract check allows one catalog entry per method and route and one terminal command per entry, so the purge is not a separate action.
2. **Explicit confirmation.** The request must restate the project ID as `confirm`. A missing or different `confirm` is refused with 400 and nothing changes. So is a `confirm` sent without `purge=true`. With no query the request is the removal of ADR 0063, unchanged. The desktop button stays disabled until the project ID is typed. The terminal refuses `--purge` without `--confirm` before it sends anything.
3. **Scope.** A listed project or a removed one can be purged. A removed project is found by this request, unlike every other route under `/api/v1/projects/{id}`. An unknown ID answers 404.
4. **Refusals (409).** A purge is refused while any run of the project is `queued`, `running`, `exploring`, `implementing`, `validating` or `reviewing`, while a run of the project is still settling in the runtime after its state turned final, and while an Orbit command of the project is in flight. The message names the run or Orbit and says "before purging the project". The component lock is held for the whole purge, so no component operation runs while the project's stores move. Run admission stays closed for the whole purge too: the purge takes the runtime's in-memory runs before the store, in the order admission takes them, and holds both until it has committed or failed. No run of any project is admitted between its checks and the deletion. That includes a publication, which leaves its run `reviewed`, so only the in-memory runs show it. Removal refuses only for runs that may be working in a checkout. A purge refuses for more, because it also deletes the Luuna-owned worktrees that validating and reviewing runs use.
5. **What is deleted.** Every row of the project, in all 27 tables of the database: the project, its repositories, manifest revisions, discoveries, project events, tickets and their Missions bindings, plan requests, component activation, operations, memory bindings and retention, and its runs with their events, attempts, task graphs, leases, baselines and check results, candidates with their checks and reviews, publications and publication intents. Plan revisions and approvals go when their plan names the project. Memory bindings the project created for user memory go too, because their rows belong to the project, but user memory itself stays in `components/user`. Luuna-owned folders under the data folder are moved, never deleted: `project-records/<id>`, `projects/<id>` (store mode and repository-settings trust), `components/projects/<id>` (runtime-mode stores, including the copy ADR 0073 leaves), `sandboxes/<id>`, and `worktrees/<run>`, `artifacts/<run>` and `attempts/<run>` for each run. The same applies to `attempts/<attempt>` for each attempt, `reviews/<session>` for each reviewer session and `orbit/<execution>` for each Orbit execution. An Orbit exec or recipe run records `orbit.started`, naming its execution, before it runs anything or creates `orbit/<execution>`, because its closing event is recorded only once every command has ended. An execution a crash interrupted is therefore found through its start. This adds one project event to the one ADR 0036 records for each Orbit mutation. Every path is checked before anything changes. It must be one plain name one level below one of those folders, or `components/projects/<name>`. A link on the way refuses the purge. An entry that is itself a link is moved as a link, never followed.
6. **Never touched.** The purge leaves alone:
   - registered checkouts, their files and their `.git`, including Git's admin entries for Luuna's worktrees, which Git then reports as prunable;
   - repository-mode `.luuna/` stores, so tickets, memory and prompts kept in a checkout stay there;
   - `components/user`, `scaffolds/`, and remote branches and pull requests.

   The answer says so: `kept_checkouts` lists every checkout left as it was, and `repository_store` names the checkout whose `.luuna/` stores stay. Both clients show this.
7. **Backup first.** Before any row is deleted, the purge creates `<data>/backups/purge-<id>-<timestamp>/` (0700). The folder holds three things:
   - `luuna.sqlite3`, a consistent snapshot of the whole database, taken inside the purge transaction before any row is deleted (`VACUUM INTO` on a read-only connection, as `luuna-runtime backup` does);
   - `files/<original path>` for every moved folder;
   - `purge.json`, the purge's own record.

   The backup is a folder, not an archive. That needs no new dependency, and a rename is atomic and costs nothing even for large worktrees. The runtime never deletes backups.
8. **One transaction, crash-safe.** The rows are deleted in one IMMEDIATE transaction. The folders move before the commit and move back on any failure. `purge.json` records the state (`staged`, `complete` or `rolled_back`) and the purged project row's `created_at`. When the database opens, an interrupted purge is finished or undone before project files are reconciled, because a left-behind `project.json` would otherwise be indexed again and bring the project back. The database decides. If the same project row is still present, the purge never committed: its folders move back and it is marked `rolled_back`. If the row is gone, or a project registered since holds the ID, it is marked `complete` and its event is logged. A folder that cannot be moved back refuses startup with an error naming the backup folder. A backup folder without a usable `purge.json` is left as it is and logged. A recovered move takes only an allowlisted path and derives its target itself, so a hand-edited `purge.json` can move nothing else. The runtime opens the database only while it holds the data folder's owner lock, so recovery never runs beside a purge in progress.
9. **Immutable rows.** Plan revisions, approvals, manifest revisions, check results, candidate checks and candidate reviews refuse deletion through `BEFORE DELETE … RAISE(ABORT)` triggers. The purge reads those six triggers from `sqlite_master`, drops them, deletes the rows and re-creates them from their exact stored SQL, all inside the same transaction. A failure therefore leaves them as they were. There is no migration, and the schema version does not change.
10. **Durable event.** A `project.purged` event is appended to `<data>/backups/purges.jsonl` (0600, synced). It is an `EventEnvelope` of stream `purges`, with `event_id` `purges:<n>`, and is also stored in `purge.json`. Its payload names the backup folder, whether the project was removed, the rows deleted per table, the folders moved and the checkouts kept. A purge completed by recovery adds `recovered: true`. The line is written before `purge.json` is marked complete, and recovery skips a purge whose line is already there, so a crash never logs it twice. A crash during an append can leave the last record without its newline. Before the next append, such a record is completed with its newline when it parses and cut off when it does not; its purge is still `staged` then, so recovery logs it again. The next sequence number follows the highest valid record. The event is not in SQLite: the project's own stream is among what is deleted, and a new table would need a migration.
11. **Afterwards the ID and folders are free.** Registering the same folders creates a new project (201), and nothing is restored.

## Recovering a purged project

There is no route or command for it; it is a deliberate manual step:

1. Stop the runtime.
2. Run `luuna-runtime restore --input <data>/backups/purge-<id>-<timestamp>/luuna.sqlite3`. This rolls the whole database back to the moment of the purge, so anything any project recorded since then is lost. The replaced database is kept under `backups/replaced-<timestamp>/`.
3. Move each `files/<path>` of the backup back to `<data>/<path>`, as the `moves` of its `purge.json` list them.
4. Start the runtime.

## Consequences

A developer can start a project over with one confirmed request, and get it back from the backup if that was a mistake.

- Backups are never deleted by the runtime. A backup holds the project's worktrees and a snapshot of the whole database, so it can be large.
- Residual races:
  - A baseline or plan request that read the project just before a purge can still admit one run afterwards. Run admission does not require a project row, and demo runs and many tests rely on that. Such a run fails at its first step and stays as a failed run without a project.
- While a purge runs, run admission waits for it, and so does every request that reads the runtime's in-memory runs, event streams included. A purge takes as long as its database snapshot and its renames.
- The checkout keeps prunable `.git/worktrees/<name>` entries for Luuna's moved worktrees. After `git worktree prune`, a backed-up worktree loses its Git link, though its files remain.
- On Windows a folder with an open handle cannot be renamed, so the purge rolls back. Deep paths under `backups/` may exceed MAX_PATH. Neither is verified here.
- The desktop control is shown for listed projects. A removed project is purged with `lu remove-project <project> --purge --confirm` or through the API, or by registering its folders again and then purging it.
- A new table or a new Luuna-owned folder of a project must join the purge. The storage test fails for a table it does not cover; a new folder must be added to `purge_paths` in `crates/luuna-runtime/src/projects.rs` and to the allowlist in `crates/luuna-storage/src/purge.rs`.

## Evidence

- `crates/luuna-storage/tests/purge.rs` covers the storage purge:
  - an alpha and a beta row in every table of the schema, so a new table fails the test until it is covered;
  - after the purge, no alpha row in any table, and beta's counts unchanged;
  - the triggers identical before and after, and deleting a beta plan revision or candidate review still aborts;
  - each of the six busy states refusing with nothing changed;
  - the folders moved into `files/`, `purge.json` complete, a snapshot that still holds alpha's rows, one `project.purged` line, the next purge numbered `purges:2`, and private modes;
  - `..`, absolute, non-allowlisted, `components/user` and nested paths refused with nothing changed, and a link on the way or a linked `backups/` refused with nothing followed;
  - a failure after rows were deleted and folders moved rolling everything back to `rolled_back`;
  - a reopened store with alpha gone and its ID and folder free;
  - an incomplete last record of `purges.jsonl` cut off, and a whole one without its newline completed, before a purge or recovery appends, with the sequence following the highest valid record;
  - recovery rolling back a staged purge whose row is present, completing one whose row is gone (idempotently, and without a second line when the line was written), completing rather than rolling back over a project registered again since, refusing to open when a folder's place is taken, and leaving an unusable `purge.json` alone;
  - `:memory:` refused;
  - the inventory listing runs, attempts, reviewer sessions and Orbit executions, and a removed project purged with `was_removed: true`.
- `crates/luuna-storage/src/purge.rs` unit test: the path allowlist.
- `crates/luuna-runtime/tests/project_purge.rs` covers the API with a real git checkout and Python checks:
  - 401 without a token; 400 without `confirm`, with another ID, with `confirm` but no `purge`, and with an unknown parameter, each with the project still there; 404 for an unknown project;
  - 409 naming a sleeping baseline run, then its cancellation;
  - after a completed baseline, a ticket, a discovery and Luuna-owned folders, 200 with the answer's fields, the folders in the backup, the project and its runs answering 404, and the checkout (`.git` included) byte for byte unchanged;
  - a restart keeping it gone, and the same folder registering a new project (201) with no removal or restore events and no baselines;
  - removing and then purging answering `was_removed: true`;
  - an Orbit command whose runtime stopped while it ran (its own tokio runtime, shut down) leaving `orbit/<execution>`, which the purge after the restart moves into the backup.
- `crates/luuna-runtime/src/projects.rs` unit tests: `purge_paths` names the folders and skips unsafe IDs; while a purge waits for the store, run admission stays closed, and an admission that waited finds the run purged.
- `crates/luuna-tui/tests/purge.rs`: `--purge` without `--confirm` sends nothing and names `--purge --confirm`; with it, one DELETE with `purge=true&confirm=walkthrough`, and the output names the backup, the untouched checkout and the `.luuna` stores.
- `packages/api-client/test/purge.test.ts`: plain removal sends no query; a purge sends the encoded ID as `confirm`; the result is typed `ProjectPurgeResult`.
- `apps/desktop/src/projects/PurgeProject.test.tsx`: the button carries `projects.remove` and starts disabled, the text names the backup and the untouched checkouts, and the notice names the backup, every checkout and, only in repository mode, the `.luuna` stores.
- `scripts/check-contracts.mjs`: the catalog entry still matches the served route, the typed client and both clients.

Not run here: the interactive terminal audit (tmux on Linux) and any Windows check.
