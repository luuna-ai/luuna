# ADR 0093: One lock protocol and one atomic write for every `.luuna/` store

Date: 2026-12-05. Status: accepted. A review of the repository found the store lock and atomic-write code copied five to seven times across Missions, Atlas, Beacon and Intent, with a lost-write race in two copies and an endless loop in a third (review findings 19 and 9). The owner asked for the findings to be fixed. This record amends the store notes of [ADR 0044](0044-one-repository-and-agent-shipping.md)'s ports, which copied each Go or TypeScript tool's protocol exactly, and changes Missions' recorded upstream behaviours SD3, SD18 and SD26.

## Context

Every store writes JSONL or YAML files that several processes can change at once: `lu` commands, agents of a `/do-teams` run, the runtime and the desktop. Each store guarded a file with `<file>.lock` and replaced it through a temporary file, but each crate had its own copy:

- **Atlas and Beacon removed a stale lock by name.** Two processes that both judged a lock older than 30 s stale could both proceed: A removed it and took a fresh one, B then removed A's fresh lock and took it too, and A's rewrite dropped B's change.
- **Missions and Intent renamed a stale lock aside and compared it.** That closes the case above but not all of it. When the lock moved aside turned out to be a fresh one, they renamed it back, and that rename could overwrite a lock a third process had created in between, so two holders again believed they had the lock. A test with eight threads racing for one stale lock reproduces two holders within a few rounds.
- **Missions spun on a permission error.** When creating the lock failed with "permission denied" and no lock existed (a store folder the user cannot write), the loop retried at once, forever, at full CPU (SD26). The runtime held a shared gate while waiting, so every later ticket call hung too.
- **The timeouts disagreed**: 5 s in Atlas and Beacon, 30 s in Missions and Intent. With a 5 s timeout, a lock left by a killed process (reclaimed only after 30 s) made the next write fail.
- **The atomic writers disagreed**: some synced, some kept the old file's mode, some did neither, and two more copies lived in Missions' doctor and config writer, and one in Atlas's config writer.

## Decision

1. **One crate, `crates/luuna-fs`**, std only, used by `luuna-missions`, `luuna-atlas`, `luuna-beacon` and `luuna-intent`. Each store keeps its own error messages and maps the crate's errors onto them. The copies are deleted: Missions' `acquire`, reclaim and `atomic_replace` internals, `command/project/stale_lock.rs` and the writers in `doctor_fix.rs` and `config_tree/tree.rs`; Atlas's lock loop, `write_file_atomic` internals and config `write_atomic`; Beacon's `acquire` and `atomic_write` internals; Intent's lock, reclaim and `atomic_write` internals.
2. **The lock.** `<file>.lock`, created exclusively, empty, mode 0600, removed when the holder drops it (also on failure or panic). A taker that finds it held retries every 50 ms plus up to 25 ms of jitter for up to 30 s, then fails with the store's timeout message.
3. **Stale locks are reclaimed under a guard.** A lock whose modification time is more than 30 s old was left by a process that died. The taker takes `<file>.reclaim.lock` with an operating-system lock (`File::lock`: `flock` on Unix, `LockFileEx` on Windows), which the system releases if its holder dies, so a crash during a reclaim never blocks the next one. Under it the taker looks at the lock again and removes it only if it is still stale. Takers never remove a lock they do not hold and a stale lock's holder is gone, so between that second look and the removal the lock cannot change: two takers can no longer both reclaim one lock. The guard file is removed while still locked; a taker that locked a guard file which was removed meanwhile sees that the path names another file and tries again. The name ends in `.lock`, so the stores' `*.lock` ignore rule covers it.
4. **The timeout equals the stale age, and the stale check runs before the deadline check**, so a lock left by a crash is always reclaimed instead of reported as a timeout.
5. **Errors other than contention fail at once.** Only "already exists" means a held lock. On Windows "access denied" also means a lock being deleted, so there it waits like a held lock, within the same deadline. Elsewhere a permission error is returned immediately (finding 9, SD26).
6. **The atomic write.** `<name>.tmp.<16 hex>` in the target's folder, created exclusively with mode 0600; the old file's permission bits are copied when it exists; the data is written and synced (`sync_all`); the file is renamed over the target, retried briefly on Windows while the target is open elsewhere. The temporary file is removed on any failure. A crash after the rename keeps the new content.

## Consequences

- One place to fix and test locking. `crates/luuna-fs` has tests for the timeout, waiting, stale reclaim, the guard, a read-only folder failing at once, and eight threads racing for one stale lock without two holders.
- Lock and data files stay compatible with the old tools: a process that only knows "create `<file>.lock` exclusively, remove it when done" still interoperates. The Go and TypeScript originals differ only in timing and in how they reclaim a stale lock.
- Beacon and Atlas wait up to 30 s instead of 5 s for a held lock; Beacon's message now says `after 30000ms`. Beacon's Go parity test no longer compares the wait for a fresh foreign lock.
- A new Atlas expertise file gets mode 0600 rather than the umask default, as Missions, Beacon and Atlas config files already did. Git does not record the difference.
- Each write now syncs its temporary file. On macOS this is a full flush and costs a few milliseconds per write.
- A lock held by a live process for more than 30 s is still judged stale; no store holds a lock that long.
