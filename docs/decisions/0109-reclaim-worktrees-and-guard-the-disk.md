# ADR 0109: Finished workflows give their worktrees back, and a nearly full disk stops new work

Date: 2026-12-11. Status: proposed (ticket luuna-109a, P0). Amends [ADR 0008](0008-approval-worktrees-writer.md) point 5 ("Worktrees are preserved on success, failure, cancellation and restart"). Builds on [ADR 0075](0075-stopped-workflows-never-block.md) (dismissal), [ADR 0105](0105-hands-off-workflows.md) and [ADR 0106](0106-self-healing-loop.md) (the steward).

## Context

On 2026-12-07 the owner's Mac reached 100% full (121 MB free). `~/.luuna-data/worktrees` held 73 workflow worktrees, each with its own Rust `target/` of 7 to 10 GB, 518 GB in all: 29 for runs that would never run again (cancelled, failed, interrupted, reviewed and published) and 42 for paused or testing-blocked runs whose plans newer revisions had replaced. They were removed by hand with `git worktree remove`. ADR 0008 kept every writer worktree forever for inspection, which an attended runtime survives and an unattended steward, creating worktrees all day, does not: it fills the disk within days and stops itself.

## Decision

1. **A worktree goes when its run can never use it again.** The runtime removes a run's writer worktrees (`worktrees/<run>/<attempt>/<repository>`) when:
   - the run is `cancelled` or `completed` (no state leaves either);
   - the run is `reviewed` and the latest publication of its current candidate is complete and not superseded by a repair, and either `integrated`, or `pr_open` for a single-repository candidate. A complete publication is never reconciled again, and a CI repair starts in a fresh worktree from the candidate commit. A multi-repository candidate keeps its worktrees until its pull requests are merged, because a repair of one repository revalidates the others in their existing worktrees;
   - the run is `paused` or `testing_blocked` on a superseded binding (a newer plan revision, a changed ticket or a changed manifest, as the steward's stale check reads it). The steward already abandons and dismisses such a run (ADR 0075); it can only be planned again.

   `failed` and `interrupted` runs keep their worktrees: re-validation (ADR 0009 point 7) and task resumption use them. A lease still `active` is never touched. The run, its leases, attempts, candidate and evidence stay on record; only the files go.
2. **The candidate commit is kept.** Before a worktree that held a candidate is removed, its commit is pinned under `refs/luuna/candidates/<run>/<lease>` in the developer's repository, so the diff, the pull request and a later repair still find it after `git gc`. The developer's branches, index, HEAD and files are untouched; `git for-each-ref refs/luuna` lists the pins and `git update-ref -d` removes one. If the pin cannot be written, the worktree stays.
3. **When it happens.** After every run worker settles and after an idle run is cancelled (for that run's project), on every steward tick (for its project), and at startup (for every run with a worktree folder, which clears what earlier runtimes left). Removal goes through `git worktree remove --force` and then, if Git cannot, the verified-binding removal used for baseline worktrees (ADR 0084). Each removal records `worktree.removed` (path, lease, `candidate_ref`, reason) or `worktree.cleanup_failed` on the run; a failure is retried by the next sweep.
4. **The diff survives.** `GET /api/v1/runs/{id}/diff` of a run whose worktrees were removed reads the frozen commit pair in the developer's repository and says `worktree_reclaimed: true` instead of a drift note.
5. **A nearly full disk stops new work with a reason.** `LUUNA_MIN_FREE_DISK_MB` (default 20480, 20 GiB, about two Rust candidate worktrees; `0` turns the guard off) is the free space the disk holding the data directory must keep. Below it, `implement` and `repair` (including the CI repair and automatic repair, which go through the same writer admission) answer `507 Insufficient Storage` naming what is free and what is required, and the steward, after its sweep, records `autonomy.disk_low` and pauses the project through the ordinary pause (ADR 0106 point 3) until a person frees space and resumes it. A free-space reading that fails allows the work: an unknown is not proof of a full disk.

## Not yet done

- **A shared, size-capped build cache for candidate checks** (one `CARGO_TARGET_DIR` per repository, or a capped cache). Checks run the developer-confirmed manifest recipes under the executor with candidate identity bound to the worktree; sharing build output across candidates changes what a check's evidence rests on and needs its own decision. Until then, removal bounds the disk to the worktrees of live workflows.
- Baselines' and explorations' worktrees already remove themselves (ADR 0084, ADR 0088) and are unchanged here.

## Consequences

A finished, published or superseded workflow leaves no worktree behind, and an unattended steward stops with a reason instead of filling the disk. The editor handoff on the candidate view names a path that no longer exists once a workflow is finished; inspecting a finished candidate means checking out its pinned commit. Developers who want a finished candidate's build output must copy it before the run is cancelled or its pull request opens.

## Evidence

- `crates/luuna-runtime/tests/writer.rs`: `an_approved_writer_changes_only_its_worktree_and_records_a_candidate` cancels a validating run and asserts the worktree is removed, the lease kept, the candidate commit pinned under `refs/luuna/candidates/`, the diff still served with `worktree_reclaimed`, and the developer's HEAD and branch unchanged; `a_second_writer_is_refused_and_cancellation_removes_the_worktree` covers a writer cancelled mid-session.
- `crates/luuna-runtime/tests/publication.rs`: `publication_opens_exactly_one_pull_request_at_the_exact_candidate_commit` asserts the worktree is removed once the pull request is open, with the commit pinned and the diff served; the CI-repair tests still pass with the worktree gone.
- `crates/luuna-runtime/tests/steward.rs`: `a_superseded_paused_workflow_gives_its_worktree_back` registers a real worktree and lease for a paused workflow, supersedes its plan, and asserts the steward removes the worktree, Git no longer lists it, the commit is pinned and the run stays paused with its lease on record.
- `crates/luuna-runtime/tests/disk_guard.rs`: below the threshold, `implement` and `repair` answer 507 naming `LUUNA_MIN_FREE_DISK_MB`. `crates/luuna-runtime/src/reclaim.rs` unit tests cover the threshold setting and the reason text.
