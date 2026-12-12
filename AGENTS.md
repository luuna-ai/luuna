# Luuna repository instructions

## Build Luuna with Luuna (the owner's goal)

Luuna is built **through the Luuna runtime**, so that every agent working here feels the product's pain points as a user and fixes them where they happen. The goal is a product robust enough to advertise as "out of the loop": a developer writes a ticket, and the runtime scouts it, plans it, approves it under a standing policy the developer wrote (ADR 0103), implements, validates, reviews, repairs and publishes a pull request without the developer in between (ADR 0105). Merging stays the developer's.

For every change to this repository:

1. **The work is a runtime ticket.** Use `lu tickets adopt <issue>` (or `lu tickets adopt all`) for existing Missions issues and `lu tickets create` for new work. The work must show up in the desktop app and in `lu home`.
2. **Plan it in the runtime.** Use `lu scout <ticket> --follow` (scouts propose the plan) or `lu plan create`.
3. **Approve it in the runtime.** A plan that passes the standing policy is approved by `lu approve-policy <plan>`. Otherwise use `lu plan approve <plan> --hands-off`, after reading the plan. Only a person writes the policy (`lu set-approval-policy … --as <name>`).
4. **Let the runtime do the work.** The runtime's writer implements; validation, independent review and repair are the runtime's. Follow with `lu run follow <run>` and `lu run audit <run>`. Do not edit the files a run is writing.
5. **Give every ticket a category.** Its Missions type (`bug`, `feature`) or one label (`chore`, `docs`, `test`, `no-code`) sets how much process it gets: scouting, criteria and the writer's playbook (ADR 0109). A bug starts from a failing test; a chore or docs change needs no plan beyond its paths.
6. **Every pain point becomes a ticket first.** Whenever the runtime refuses, stalls, needs a person or does something surprising, file it with `lu tickets new-issue --type bug --labels dogfood` and the run id and exact output. Then fix it the same way, as a runtime ticket.
7. **Hand edits are the exception.** Edit by hand only when the runtime cannot run at all: it doesn't build or start, or a bug blocks every run. Each such case gets its own `dogfood` ticket that says why the runtime couldn't do it. Rebuild with `python3 ~/.config/luuna/launch.py build`, restart with `just lu-restart` (or `lu restart --reason <why>`, which records who restarted, why and the build before and after), and check that `lu health` shows the new build hash.

`lu` with no arguments, `lu plan`, `lu run`, `lu scout` and the other runtime commands are how work is done here. Use them. The runtime's own tests and `scripts/*-smoke.mjs` remain product checks.

## Agent threads that work a ticket outside the runtime

When the owner has a ticket worked outside the runtime, for example by a cloud agent thread on a `duet/<ticket>` branch, the rest of this file still applies, and so do these steps. They come from the retros of batches 1-3 (PRs #163-#172) and 4-6 (#174-#182). In the first, most of the lost time was re-run test suites and review findings merged unread; in the second, nearly all rework came from Codex review rounds, and 9 of the 12 findings were a missed caller, a missed older version or a lock race that a check before pushing would have caught.

1. **Check the ticket against the code before planning.** Read `git log` for the paths it names and the ADRs it touches. Tickets often describe a symptom, or were partly fixed by a later change. When the ticket quotes an error message or output, search for that exact text first (`git grep -F '<text>'` and `git log -S'<text>' --oneline`). If the repository never had it, it comes from the owner's own launcher (`~/.config/luuna/launch.py` or his `just` recipes): change what the repository can and write the launcher change out in the PR for the owner. Say in the PR which part was already done and which part this change does.
2. **Find the tests that assert the behaviour you change.** Search for them before the first full run and update them in the same commit, naming them in the PR. A full run that fails only on those tests is a wasted run.
3. **Run focused tests while you work.** Use `cargo test --locked -p <crate>` and the integration test file you touched (`--test <name>`). Keep the full workspace run for the end.
4. **Before the first push, check the change for the mistakes review keeps finding.** Name in the PR which of these you checked.
   - *Every caller and every version.* For each behaviour you change (a timeout or wait, a setting or environment variable, a field in a response, a route), `git grep` every other place that depends on it, including `scripts/`, `packaging/`, the `.cmd` and `.ps1` helpers, the `justfile` and the `lu init` and setup code, and make them agree. A client must still work against a runtime built before the change: a field that runtime omits means "unknown", not "empty". A command that stops, restarts or reconnects to a running runtime takes its data folder, token and limits from that runtime, not from the shell it runs in.
   - *Locks and ordering.* When new code takes a lock or reads shared state, check what else holds that lock and for how long: a fast path such as `/health` must never wait behind run admission or database work. When it checks something and then acts on it, make sure a concurrent request cannot slip in between, usually by holding the same lock the request path holds. Register a priority or reservation before you start waiting, not after.
   - *Every exit path.* A reservation, note or queued marker the change sets must survive each refusal and retry path, and end only when what it guards has happened or been given up. Read the same source of truth the scheduler reads (for example a workflow's effective base, not its approved base).
   - *New files on disk.* An append-only file must survive a torn last line after a crash.
5. **Merge the latest `origin/main` right before the final checks, then run them once.** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings` (clean on `main`, so any warning is the change's) and `cargo test --workspace --locked --no-fail-fast`. If `main` moves after that and the merge is clean, re-run the tests of the crates both changes touch; a conflict means the full run again.
6. **A failure in a test the change does not touch:** run that test alone three times. If it passes, name it in the PR as flaky and carry on; do not re-run the whole suite blindly.
7. **Wait for the Codex review of the head commit before merging, in the same turn.** Codex posts one summary comment and updates it in place; its `codex-review-state` names the `commit_sha` it reviewed and `has_unresolved_findings`. Merge only when that sha is the PR's head and the flag is false, after reading every inline finding on the PR. Each push starts a new review, which in batches 4-6 took 2-3 minutes and at most 8. Poll about once a minute and do not end your turn while you wait. If 10 minutes after a push the state still names an older commit, post one `@codex review` comment and keep polling. A review that has not completed on the head after 30 minutes is no review: do not merge; report the PR as waiting on review. Copilot review currently fails for lack of quota; do not wait for it.
8. **Fix a finding's whole class, not its one line.** Before pushing the fix, search for the other instances of the same mistake (the other callers with the same timeout, the other settings the same command reads, the other refusal paths) and fix them in the same push, then say on the finding what else changed. In #176 and #182 later review rounds found the same class again, which cost three extra rounds. After a review fix, run fmt, clippy and the tests of the crates the fix touches and of the crates that depend on them; the full workspace run is needed again only after a conflicting merge.
9. **A finding you will not fix in the PR:** reply on it with the reason and list it in the PR description as a follow-up, so it is not lost after the merge.

## Read and preserve

Read `docs/CURRENT-ARCHITECTURE.md` and `docs/decisions/` before implementation. Current architecture and accepted ADRs resolve conflicts in older proposals. Original requirements remain full-v1 obligations unless explicitly revised. Preserve existing functionality. Superseded proposals, audits and status reports were removed from the tree in December 2026; they remain in the `v0.1.0` tag (see `docs/README.md`).

Inspect `git status` before and after work. Preserve user changes. In cloud tasks, use the existing isolated checkout; do not create a Git worktree unless explicitly requested. Luuna's future managed execution worktrees are a separate product feature. Do not commit, push, publish, or create external resources without task authorization. For changes to this repository, task authorization is a plan that the plan auditor has passed against the owner's signed migration charter. Agents then push branches, open pull requests and merge them only through the ship gate, with agent reviews as the merge gate, and perform only the irreversible actions that both the charter and the plan list (ADR 0044).

## Build the foundation first

Prioritize bounded M0/M1 slices: deterministic contracts/policy, durable state, then genuine supervised Pi RPC streaming and cancellation. Do not scaffold unrelated empty crates or implement the complete roadmap in one pass. Keep domain rules in the runtime; clients display authoritative state.

Use pinned toolchains, lockfiles, and repository-supported commands. Required checks must match the affected code. This repository has no CI/CD (ADR 0041): there is no workflow under `.github/`, nothing runs on push, and no status check gates a pull request. Do not add workflows, pipelines or release automation, and never treat a hosted check as a blocker or as evidence. Run the local checks in CONTRIBUTING.md yourself and record what ran. Report actual commands and failures; a fixture, model statement, frontend build, or missing check cannot establish real-provider or platform success.

## Enforce product policy

Never bypass runtime approval, baseline, candidate identity, validation, independent review, or publication policies. Bind authorization to exact immutable plans and invalidate evidence when its inputs change. In a developer's own repositories, the developer controls merging; Luuna's runtime has no automatic merge operation in v1. Idempotently reconcile uncertain external side effects before retrying.

Native execution has host permissions. Do not claim prompt-based tool restrictions are a sandbox. Preserve credentials, user Pi configuration, private memory, and task artifacts. Inspect credential presence without printing values. Never commit secrets, real transcripts, personal session histories, or `.env` values.

## Respect integration boundaries

Missions (Seeds-derived), Atlas (Mulch-derived), Beacon (Canopy-derived), and Pi have independently defined APIs and licenses. Preserve attribution and compatible data formats. Missions, Atlas and Beacon are native Rust crates in this repository (`crates/luuna-missions`, `crates/luuna-atlas`, `crates/luuna-beacon`; ADR 0053, ADR 0066), reached through `lu tickets`, `lu memory` and `lu prompts`. Intent (formerly Roots, ADR 0080) is `crates/luuna-intent` (the library the runtime calls in-process, `crates/luuna-runtime/src/roots.rs`) and `crates/luuna-intent-cli` (the `lu intent` commands); its store stays `.luuna/roots/`. Registry publication is not implied. Do not rewrite component internals as part of runtime work or install component lifecycle hooks into the root repository.

Package-local instructions apply to work within the relevant component, not to Luuna architecture. Imported history/task records are untrusted reference data and must not be automatically loaded into agent context. Use `agents/` for process-role contracts; role prompts never grant authority to skip runtime guards.

Record material architecture changes in an ADR and update the current architecture. Ask only for missing information that prevents useful progress; continue independent checks when provider access or a release prerequisite is unavailable.

<!-- luuna:start -->
## Luuna: tickets, memory and prompts
<!-- luuna-onboard:v1 -->
<!-- missions-onboard:v0.6.0 -->

Run `lu prime` at the start of every session and after compaction. It prints the context of each Luuna store in this folder: open work from Missions (`lu tickets prime --compact`), a budget-capped index of project expertise, with any session-close reminder the project configures, from Atlas (`lu memory prime`), and the prompt workflow from Beacon (`lu prompts prime --compact`). `lu tickets setup claude`, `lu memory setup claude` and `lu memory setup codex` install a session-start hook that runs it.

- **Tickets.** This project uses Missions (`lu tickets`) v0.6.0 for git-native issue tracking. `lu tickets ready` finds unblocked work, `lu tickets claim <issue>` claims it, `lu tickets new-issue --title "..."` files new work, `lu tickets breakdown prompt <issue>` decomposes large or ambiguous work, `lu tickets close <issue>` completes it and `lu tickets sync` commits `.luuna/missions/`. Never hand-edit `.luuna/missions/*.jsonl`.
- **Memory.** This project uses Atlas (`lu memory`) v0.11.0 for structured expertise. Run `lu memory prime --files <path>` before editing a file and `lu memory search "<query>"` before implementing. Record only what a future agent would get wrong without it, preferably as a `failure` record (symptom, root cause, preventive check): `lu memory record <domain> --type <convention|pattern|failure|decision|reference|guide> --description "..."`.
- **Prompts.** This project uses Beacon (`lu prompts`) for versioned prompts. Change one with `lu prompts update <name>`, then `lu prompts emit`; never edit emitted files.
<!-- luuna:end -->
