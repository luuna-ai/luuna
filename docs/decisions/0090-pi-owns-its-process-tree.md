# ADR 0090: A Pi session owns its process tree, as a check does

Date: 2026-12-05. Status: accepted. A review of the repository found that cancelling a run could leave Pi's tool processes running, and that a runtime killed hard left Pi itself running. This record extends the process-tree ownership of [ADR 0007](0007-baseline-executor.md) (checks) to Pi sessions.

## Context

Checks run in their own process group on Unix and in a kill-on-close job object on Windows (`luuna-executor`'s private `process` module). Stopping a check kills the whole tree, Linux kills the direct child with the runtime (`PR_SET_PDEATHSIG`), and startup recovery reconciles the process group recorded in `check.spawned`.

Pi was started with a plain `tokio::process::Command` and `kill_on_drop`. `PiProcess::stop` killed only Pi. On macOS, Windows and unsandboxed Linux, a cancel during a search tool call left `rg` or `fd` running while the run reported that it had cleaned up (bubblewrap's PID namespace already covered sandboxed Linux). A runtime killed hard left Pi running, with nothing to find it on restart.

## Decision

1. **One owner for long-lived children.** `luuna-executor`'s process-tree owner and its Windows job object move to `luuna-process::tree` (feature `tokio`): `spawn` (own process group on Unix; created suspended, assigned to a kill-on-close job, then resumed on Windows; a child that cannot be owned is killed), `Owner::stop`, `die_with_parent` (Linux parent-death signal), `GROUP_MARKER_VARIABLE` and `group_marker`. The executor uses it unchanged in behaviour, and its copies are deleted.
2. **Pi is started through it.** `PiProcess::spawn` gives Pi its own tree, a group marker in its environment, and the Linux parent-death signal. `PiProcess::stop` kills the whole tree after the graceful abort window, whether or not Pi itself already exited, then reaps Pi. Dropping a `PiProcess` kills the tree too.
3. **Restart recovery covers Pi.** The events that start a Pi session (`pi.spawned` for the writer and runs, `review.started`, `explorer.started`) record `process_group`, captured as for checks. Startup recovery reconciles those groups with the check rule (the leader with its recorded start time, or on Linux the marker in a member's environment; otherwise nothing is signalled) and records `pi.orphans_reaped` or `pi.orphans_unverified` with `started_by`. Start events written before this change carry no group and are skipped.

## Consequences

A cancel, a deadline or a failed session stops every process Pi started in its group or job. A tool that deliberately leaves the group (a new session or process group of its own) is still outside it on Unix, as for checks; on Windows the job holds it regardless. Pi no longer receives a terminal's Ctrl-C directly, which the runtime already handles by stopping its work. macOS has no parent-death signal, so a Pi left by a hard kill runs until the next start of the runtime reaps it.

## Evidence

- `crates/luuna-engine-pi/tests/supervision.rs` `stopping_pi_stops_the_tool_processes_it_started`: the mock Pi starts a long-running helper; after `stop` the helper is gone, and on Linux it carries the tree's marker. It fails on the old stop.
- `crates/luuna-runtime/src/baselines.rs` `pi_orphan_tests::restart_recovery_reaps_a_recorded_pi_tree` (Linux): a recorded `pi.spawned` tree is reaped by startup recovery and recorded as `pi.orphans_reaped`; a start event without a group is ignored.
- The executor's existing process-group, deadline, cancellation and restart-recovery tests pass on the shared owner. `cargo check` of `luuna-process`, `luuna-executor` and `luuna-engine-pi` passes for `x86_64-pc-windows-gnu` and `x86_64-apple-darwin` from Linux; nothing was run on Windows or macOS.
