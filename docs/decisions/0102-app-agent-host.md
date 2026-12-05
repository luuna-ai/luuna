# ADR 0102: An app agent host in the runtime, on its own socket

Date: 2026-12-05. Status: accepted (the owner chose "option A" in the project thread on 2026-12-05). Takes up the "larger change" [ADR 0097](0097-prompt-library-and-agent-sidebar.md) named: the runtime gains an open-ended conversation, for local apps. Adds a second listener beside the service token of [ADR 0069](0069-minted-service-token.md) and [ADR 0089](0089-own-pi-oauth-and-one-local-identity.md), and reads its provider key through the credential chain of [ADR 0070](0070-credential-chain.md). Keeps "Pi is the agent engine" for supervised coding work. The protocol is [APP-AGENT-PROTOCOL.md](../APP-AGENT-PROTOCOL.md).

## Context

The owner has several productivity apps, Daily Workspace first, that each want an assistant. Each app has its own tools and its own access rules, which can differ per app and per situation. Daily Workspace runs its own hand-written agent loop in Swift. That loop keeps its vault rules: writes go through `VaultChanges`, it replays thinking blocks unchanged, and it seals saved chat under a key in its Keychain. A loop inside one app cannot outlive the app, and every new app would have to write its own. On 2026-12-05 the owner chose option A: Luuna hosts one durable agent layer that several apps use, and each app gets its own tools and access rights.

The runtime had no way to do this. It runs only supervised, budgeted agents (writers, reviewers, explorers) on Pi, as jobs with evidence. It knows one caller identity, the bearer service token on 127.0.0.1. A profile name a caller sends with that token would only be an assertion, not a boundary.

The engine choice was researched before this ADR:

- **Pi Durable** has the right model: durable tasks, a `requestId` for idempotent submits, and parked signals. As a dependency it is not ready to own state. It is explicitly experimental. It shipped about 14 releases in 9 weeks, its storage migrations only go forward, and that conflicts with installing the latest Pi every day ([ADR 0074](0074-always-the-latest-pi.md)). Its SQLite runs with `synchronous=NORMAL`, it does not check who sends a signal, it cannot delete conversations, and it does not document byte-exact replay of thinking signatures. It would also need a new long-lived Node supervisor and install path.
- **Temporal, Restate, DBOS and Inngest** each add a server process, or a Rust or SQLite path that is pre-1.0 or not recommended for production. They keep payloads in a journal format Luuna does not control. None of them gives exactly-once side effects, which is the property that matters.
- **The Claude Agent SDK** drives the Claude Code CLI. It serves only Claude, stores plaintext JSONL transcripts, and its own docs say not to rely on resuming a session.

The hard parts are the same under every engine, and none of the engines provides them: which process is calling, what that caller may ever do, byte-exact storage, sealing and deletion. The runtime already owns permissions, limits and retries. The loop itself is small.

## Decision

1. **A Rust-native host in a new crate, `crates/luuna-agent`.** It holds deny-by-default profiles, per-app tokens, AES-256-GCM sealing, a separate crash-safe journal, the turn state machine and the socket server. Engines sit behind an `AgentEngine` trait. Phase 1 has one engine: the Anthropic Messages API, non-streaming, with Daily Workspace's retry rules. The engine returns the provider's message as the exact received bytes, and content is replayed from the journal without being re-serialized.
2. **The protocol is a contract shared with the apps.** It is [APP-AGENT-PROTOCOL.md](../APP-AGENT-PROTOCOL.md), protocol version 1, newline-delimited JSON. A Swift client is written against the same file. Its "Implementation notes" section records how this host reads the points the contract leaves open.
3. **A second listener, on a Unix socket.** The runtime serves `<LUUNA_DATA_DIR>/agent/agent.sock` (folder 0700, socket 0600). It starts only after the runtime holds the data folder's owner lock, and it does not share the HTTP server's admission, run slots or body limit. On accept the peer's uid must be the runtime's, checked through a `CallerVerifier` trait. If the host cannot start, the HTTP API keeps serving.
4. **The credential chooses the profile, never a request field.** `lu agent token <profile>` mints a 64-hex-character app token and stores only its SHA-256, in `agent/tokens.json` (0600). Minting again replaces the old token. The socket refuses the service token, and the HTTP API, which accepts only the service token, never accepts an app token.
5. **Profiles are deny by default.** Each is a TOML file in `agent/profiles/`. The built-in `daily-workspace` profile is written on first run if it is missing. A tool is usable only if a rule covers it. Each rule classifies a tool as `read`, `write` or `egress`, and says whether it is `untrusted`. A profile that could combine a read over private data, an untrusted tool and an egress tool (the lethal trifecta) fails to load. A request may narrow what a profile allows, but never widen it: limits are clamped, and offering a tool outside the profile is `tool_not_allowed`.
6. **Every Phase 1 tool is client-executed.** A tool call parks the run. The app runs the tool with its own adapters and approval rules, then returns the result. The host never runs a tool, and Luuna never touches the app's data.
7. **The journal is durable and sealed.** It is its own SQLite file, `agent/journal.sqlite`, opened with WAL, `synchronous=FULL` and `secure_delete`. Rows that hold content are sealed under the key the app sends in `hello`. Luuna holds that key in memory only, and a conversation is bound to the key's hash. A model step is committed `claimed` before its request and `done` before any event about it. After a crash, a claimed step is retried at most twice in all. A client tool call is committed `parked` before it is sent. Its result is committed before the run continues, and a repeated result is ignored. A run left parked by a restart is offered to the reconnecting app again, and never re-run. `delete` removes every row and keeps only a content-free tombstone.
8. **`lu agent socket|token|profiles`** (each with `--json`) read and write only `<LUUNA_DATA_DIR>/agent/`, and need no running runtime. They appear in `lu --help` under APP AGENTS.

### How this relates to "Pi is the agent engine"

Pi stays the engine for supervised coding work: writers, reviewers, explorers and `lu sbx`. Nothing in this ADR changes Pi or its supervisor. The app agent host is a separate conversational host for apps. It has its own engine trait, its own journal and its own listener, and it starts no processes. Daily Workspace's Swift loop stays its default engine. Using the host is opt-in, per app.

### Why socket messages are not catalog capabilities

The capability catalog ([ADR 0020](0020-capability-catalog-and-tui.md), checked by `scripts/check-contracts.mjs`) lists product actions that the desktop, `@luuna/api-client` and `lu` must all reach through the HTTP API with the service token. The agent socket is not a product action for those clients. It serves other apps, under app tokens that the HTTP API refuses, and none of its messages is an action the desktop or `lu` takes for the developer. No agent route was added to the HTTP router, so the catalog and its parity check are unchanged. `lu agent` commands are local administration, like `lu auth` and `lu config`, not catalog commands.

### Deferred

- **Code-signature caller verification.** Phase 2 adds a macOS `CallerVerifier` that reads the peer's audit token (`LOCAL_PEERTOKEN`) and checks its code signature against the app's team and bundle id. Until then, any process of the same user that holds an app token can act as that app. This is why tokens are per app, hashed and replaceable.
- **Server-side write tools.** The host runs no tool. Writes stay client-executed under each app's own review rules.
- **OpenRouter and other providers.** Profiles list `providers`, and only `anthropic` loads today.
- **A Pi Durable engine** behind `AgentEngine`, for a profile that opts in. It can come in only once Pi Durable has gone two minor releases without breaking changes, can delete a conversation, passes a `synchronous=FULL` backend through its conformance suite, and passes this crate's byte-exact thinking-replay test. A Claude Agent SDK engine for a Claude-only profile meets the same bar.
- **Routines that run while an app is closed.** No model call can be made without the app's seal key, so a run waits for its app. Background work needs its own owner decision.
- **Windows.** The socket is Unix-only in Phase 1. On Windows the runtime reports the host as off and keeps serving HTTP.

## Consequences

One host serves every app, and a new app needs a profile file and a token, not a new loop. Durable state is in one inspectable SQLite file whose content cannot be read without the app's key. Ids, states, token counts and tool names stay readable for recovery. The runtime now has two credentials, kept apart by listener. A run cannot continue while its app is away, which is also what keeps the app's key off disk. Luuna now owns the loop's retries, cancellation and journal migrations, and the turn state machine, which no engine library provides.

## Evidence

- `crates/luuna-agent` tests run with a scripted engine and a loopback fake provider, and no real network:
  - `tests/profiles.rs`: deny by default and `tool_not_allowed`; trifecta profiles fail to load; malformed profiles fail; narrowing never widens.
  - `tests/durability.rs`: wrong, replaced and admin tokens are refused; `seal_key_mismatch` and `context_changed`; canary strings never appear in the journal's bytes; `submit` and `tool_result` are idempotent, and a second submit while parked is `busy`.
  - `tests/durability.rs`, crash cases: a crash after a model step is `claimed` retries it; a step interrupted three times fails the turn with `model_retry_exhausted`; a crash while parked re-offers only the unanswered call, never re-runs a tool, and makes no model call; a crash after a result is committed continues the run.
  - `tests/durability.rs`, replay: thinking-block bytes reach the provider unchanged, and the `assistant_message` event carries the exact received bytes.
  - `tests/durability.rs`, limits and endings: the round limit; a call to an unoffered tool; cancel; delete leaves no row or ciphertext on disk; history.
  - `tests/anthropic.rs`: the request shape, retries, a final 429, and a missing key.
  - `tests/socket.rs`: a full conversation over a real Unix socket; reconnecting after the app quit; a refused peer uid; the 4 MiB line cap; stale-socket handling.
- `crates/luuna-runtime/tests/app_agent.rs`: a real runtime process serves the socket (0600, folder 0700), writes the built-in profile, refuses the service token on the socket, and accepts an app token there. The HTTP API refuses that token with 401 and has no agent route. With no provider key, a turn fails with `provider_error` before any request.
- `crates/luuna-tui/src/app_agent.rs` and `tests/app_agent.rs`: `lu agent socket|token|profiles --json` on a data folder, and offline help. The `help-overview.txt` snapshot was updated.
- No real provider run was made. A fixture cannot establish real-provider success, and the first real Daily Workspace session remains open evidence.
