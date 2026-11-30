# ADR 0072: Every agent runs in the OS sandbox by default

Date: 2026-11-30. Status: accepted. Builds on [ADR 0036](0036-orbit-and-project-sandbox.md) (the project sandbox and `luuna-sbx`) and [ADR 0071](0071-committed-repository-settings-and-trust.md) (committed settings and trust).

## Context

Until now only `lu sbx` shells ran inside the OS sandbox. Writer and reviewer agents (Pi sessions) ran with the runtime's own permissions: the scope guard limited their tools to the worktree, but a tool bug, a malicious extension or a prompt injection that escaped the guard could read the developer's home, SSH keys, other checkouts and the runtime's data. Codex and Claude Code both run their agents under Seatbelt on macOS and bubblewrap or Landlock on Linux by default, with an explicit, visible way out. The owner decided on 2026-11-30: sandbox every agent by default, allow a repository to opt out only through a trusted `.luuna/config.toml`, and warn clearly wherever the sandbox is unavailable.

## Decision

1. **On by default.** The service binary always starts with agent sandboxing on. Each writer and reviewer session is wrapped in the host's backend (bubblewrap on Linux, Seatbelt on macOS) by `luuna_sandbox::launch::wrap`, using the same plan and launcher code as `lu sbx`.
2. **What a session reaches.** Read-write: its worktree and its own private session folder (Pi's home, prompt, scope guard). Read-only: the system directories, the toolchain directories on `PATH`, Pi's own installation (its `node_modules` tree or folder, and Node's folder) and, for a task-graph writer or a multi-repository reviewer, the other worktrees it was given. The program and script paths are resolved to their real locations before the command runs, so a symlinked launcher works and only its real folder is granted. An installation folder passed to the launcher (`--luuna-pi-root`) is read-only; the folder of a shared OAuth credential file (`--luuna-auth-file`, an explicit opt-in) is read-write, because Pi refreshes it under a lock. CA bundles named by `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE` or `SSL_CERT_DIR` are granted file by file. On macOS the shared temporary folders (`/private/tmp`, `/private/var/folders`) are not granted to agents; `TMPDIR` is a folder in the session's own home. Nothing else of the host is reachable: not the developer's home, other checkouts, the runtime's database, tokens or other sessions. The environment is still the explicit list Pi always received; the runtime token never reaches it.
3. **The network stays open for agents**, because a session reaches its model over it. `network = "none"` in a repository's settings applies to `lu sbx` shells, and the orbit sandbox route now applies it whatever the request asks.
4. **The only way out is a trusted file.** When every repository with usable settings asks for `[sandbox] agents = "off"` in a file this developer trusted (ADR 0071), sessions run without the sandbox. There is no environment variable or flag to turn it off.
5. **Never silently.** Each session records an `agent.sandbox` event (`on` with the backend, `off` with the reason, or `unavailable` with the reason) and repeats it in `pi.spawned` and `review.started`. When a session runs without the sandbox, the event carries a `warning`, which the desktop shows above the event and `lu` prints on the event line. `luuna-runtime doctor`, `lu doctor` and the desktop settings show an `agent_sandbox` item that warns "agents run WITHOUT the OS sandbox" with the reason: bubblewrap missing, user namespaces disabled, or Windows.
6. **Where the sandbox cannot run, the session still runs, with that warning.** The backend is probed once per runtime (`launch::probe`), so a host whose user namespaces are disabled reports it rather than failing every session.

## Consequences

On macOS and Linux with bubblewrap, a writer that leaves its scope reaches only its worktree. Repository checks still run with the developer's permissions, because they need the developer's toolchain caches (Cargo, npm, Gradle); sandboxing them with a read-write cache allowance is the next step. Windows sessions are not wrapped yet, because the AppContainer launcher owns its process; they run with the warning, and `lu sbx` remains sandboxed there. An in-process router built with `AppState::open` (tests) keeps sandboxing off unless `with_agent_sandbox(true)` is set, and records that too.

## Evidence

- `crates/luuna-sandbox/tests/wrap.rs`: a wrapped command cannot read or write outside its grants, can read a single granted file but not its folder, writes its worktree and session folder, and starts in the worktree; an empty command is refused. `seatbelt.rs`: the agent profile grants no shared temporary folder.
- `crates/luuna-engine-pi`: a symlinked launcher resolves to its real package, whose `node_modules` tree is granted read-only, and only the OAuth file's folder is writable.
- `crates/luuna-runtime/tests/accounting.rs`: with sandboxing on, a writer and a reviewer complete a run with the synthetic Pi inside bubblewrap and record `agent.sandbox` status `on` (or `unavailable` with the probe's reason on a host without it); a trusted `agents = "off"` file turns it off and the run records why.
- `crates/luuna-runtime/tests/doctor.rs` lists the `agent_sandbox` item; `crates/luuna-tui/src/format.rs` shows a warning on the event line.
