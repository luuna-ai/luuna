# Luuna app agent protocol, version 1 (Phase 1)

Shared contract between the Luuna runtime (`crates/luuna-agent`) and app clients (first: Daily Workspace). Both implementations must follow this file exactly. Background and rationale: [ADR 0102](decisions/0102-app-agent-host.md). The sections up to "Implementation notes" are the shared contract as agreed with the first client; the notes after them record how `luuna-agent` reads the points the contract leaves open.

## Goals of Phase 1

- One durable agent host in Luuna that several apps use, each through its own **profile** (per app / situation).
- The profile is chosen by the **credential the caller presents**, never by a request field.
- Every tool in Phase 1 is **client-executed**: the run parks, the app executes the tool with its own adapters and approval rules (Daily Workspace keeps `AssistantToolRunner`, `VaultChanges`), and returns the result. Luuna never touches the vault.
- Crash-safe: a `kill -9` of the runtime at any point loses no committed turn, never repeats a client tool, and resumes a parked run.
- Transcripts at rest are sealed with a key only the app holds.
- Opt-in only. Daily Workspace's Swift loop stays the default engine.

## Transport

- A Unix domain socket at `<LUUNA_DATA_DIR>/agent/agent.sock` (directory mode 0700, socket 0600). The path is also printed by `lu agent socket --json` → `{"socket": "<abs path>"}`.
- On accept, the server checks the peer's uid equals the runtime's uid (`peer_cred`) and refuses otherwise. (Phase 2 adds macOS code-signature checks of the peer via `LOCAL_PEERTOKEN`, behind the `CallerVerifier` trait.)
- Framing: newline-delimited JSON (one UTF-8 JSON object per `\n`-terminated line, max 4 MiB per line). Every client message has a string `id`; every direct response echoes it in `reply_to`. Server-pushed events carry no `reply_to` but carry `conversation_id`.
- Field names are `snake_case`. Unknown fields are ignored. Unknown `type` → `error` with code `unknown_type`.

## Authentication and profiles

- Each app has a profile file in `<LUUNA_DATA_DIR>/agent/profiles/<profile>.toml` and a per-app token minted by `lu agent token <profile> --json` → `{"profile": "...", "token": "<64 hex chars>"}`. Only the SHA-256 of the token is stored (`<LUUNA_DATA_DIR>/agent/tokens.json`, 0600). Minting again replaces the old token. The admin `LUUNA_API_TOKEN` is never accepted on the socket and an app token is never accepted by the HTTP API.
- Built-in profile `daily-workspace` (written on first run if missing):

```toml
profile = "daily-workspace"
providers = ["anthropic"]
models = ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"]
max_tool_rounds = 20
max_output_tokens = 64000
# Every tool is client-executed. kind: read | write | egress.
# untrusted = the tool can return text written by third parties.
[[tools]]
name = "*"          # Phase 1: any tool name the client offers, classified below
kind = "read"
untrusted = true
[[tools.overrides]]
names = ["create_note", "edit_note", "append_to_note", "capture", "add_under_heading", "memory"]
kind = "write"
```

- **Deny by default.** A tool is usable only if the profile allows it. The client offers tool definitions (name, description, input_schema) at `open`; the server keeps only those the profile allows and rejects the open with `tool_not_allowed` naming any offered tool it refuses. The model is only given the allowed set; a model call to any other name is answered with an error tool_result and never sent to the client.
- **Lethal trifecta guard.** A profile that would combine a `read` tool over private data, an `untrusted` tool and an `egress` tool fails to load (`profile_invalid`). Phase 1 profiles have no `egress` tools.
- Requests may narrow (fewer tools, lower limits) but never widen what the profile allows. Limits from the client are clamped to the profile.

## Sealing

- `hello` carries `seal_key`: 32 random bytes, base64. The client keeps it in its own Keychain. Luuna holds it in memory for the connection only and never writes it.
- Every journal row that holds content (user text, system prompt, tool definitions, model content blocks, tool results) is stored AES-256-GCM sealed with that key (random 96-bit nonce per row, AAD = conversation_id + row kind + sequence). Metadata (ids, sequence numbers, step states, token counts, timestamps, stop reasons, tool names) is plaintext for recovery and inspection.
- A conversation is bound to the SHA-256 of its seal key; opening it with another key → `seal_key_mismatch`.
- Resuming a parked run after a restart needs the client to reconnect with the same key; until then the run stays parked (no model call can be made without the plaintext).

## Messages (client → server)

| type | fields | response |
| --- | --- | --- |
| `hello` | `token`, `protocol` (1), `seal_key`, `client` (`{name, version}`) | `hello_ok {profile, protocol, limits:{max_tool_rounds,max_output_tokens}, models}` |
| `open` | `conversation_id?` (omit = new, UUIDv7 assigned), `system` (string), `tools` ([{name, description, input_schema}]), `model`, `max_output_tokens?`, `effort?` (`low`..`max`), `thinking?` (`{"type":"adaptive"}` or omitted) | `opened {conversation_id, state, pending_tool_calls:[...]}` |
| `submit` | `conversation_id`, `request_id` (client UUID; idempotency key), `content` (Anthropic user content: string or blocks) | `accepted {turn_id, duplicate:bool}`, then events |
| `tool_result` | `conversation_id`, `call_id`, `park_token`, `content` (string or blocks), `is_error` | `tool_result_ok {duplicate:bool}` |
| `cancel` | `conversation_id` | `cancelled {state}` |
| `history` | `conversation_id` | `history {turns:[{turn_id, request_id, user, assistant:[raw message objects], state}]}` |
| `delete` | `conversation_id` | `deleted {}` (rows removed, `VACUUM`-free; journal records only a tombstone with no content) |

`open` on an existing conversation re-binds the connection to it, re-validates tools/system against a stored fingerprint (SHA-256 of system+tools+model) and returns `context_changed` error if different, so the client can fork a new conversation (matches Daily Workspace's `contextFingerprint` rule).

## Events (server → client)

| type | fields |
| --- | --- |
| `turn_started` | `conversation_id`, `turn_id`, `round` |
| `text_delta` | `conversation_id`, `turn_id`, `text` (display only; Phase 1 may send whole text once per message) |
| `assistant_message` | `conversation_id`, `turn_id`, `round`, `message` (the provider's assistant message JSON **byte-for-byte as received**, including thinking blocks and signatures), `usage`, `stop_reason` |
| `tool_call` | `conversation_id`, `turn_id`, `call_id` (= provider `tool_use.id`), `name`, `input`, `park_token` |
| `turn_finished` | `conversation_id`, `turn_id`, `stop_reason`, `rounds`, `usage` (summed) |
| `turn_failed` | `conversation_id`, `turn_id`, `code`, `message` (no content) |

## Durability rules (the journal)

SQLite file `<LUUNA_DATA_DIR>/agent/journal.sqlite`, WAL, `synchronous=FULL`, separate from the runtime database. Tables (sketch): `conversations(id, profile, seal_key_hash, fingerprint, created_at, deleted_at)`, `turns(id, conversation_id, request_id UNIQUE per conversation, state, created_at)`, `entries(conversation_id, seq, turn_id, kind, sealed BLOB, meta JSON)` append-only, `steps(id, turn_id, round, kind model|tool, call_id, state claimed|done|unknown|parked, attempts, park_token_hash)`.

1. A `submit` is committed (turn row + sealed user entry) before `accepted` is sent. A repeated `request_id` returns `duplicate:true` and re-emits nothing new.
2. A model call is a step: `claimed` is committed before the HTTP request; the full assistant message is committed (`done`) before any event about it is sent. After a crash, a `claimed` model step is retried (max 2 retries per step, then `turn_failed` code `model_retry_exhausted`).
3. A client tool call is committed `parked` (with SHA-256 of a random `park_token`) before `tool_call` is sent. The tool result is committed before the run continues. A repeated result for the same `call_id` is `duplicate:true` and ignored. Server never re-runs a client tool; after a restart it re-sends parked `tool_call`s to a reconnecting client (in `opened.pending_tool_calls`), and the client deduplicates by `call_id` (Daily Workspace: a write already proposed is found in VaultChanges, not proposed twice).
4. Round limit: after `max_tool_rounds` the last request tells the model to answer from what it has (same as Daily Workspace's loop).
5. Transcript is append-only; content blocks are replayed to the provider exactly as stored.
6. Nothing is logged with content. Logs carry ids, counts, stop reasons, durations.

## Provider

Phase 1: Anthropic Messages API, non-streaming (`POST https://api.anthropic.com/v1/messages`, `anthropic-version: 2023-06-01`), key from Luuna's credential chain (`ANTHROPIC_API_KEY`, ADR 0070). Retries follow Daily Workspace's `RetryingAgentTransport` rules (408/409/429/5xx/529, `retry-after`, max 2, a 429 without retry-after is final). Engine is behind an `AgentEngine` trait so Pi Durable / Agent SDK / OpenRouter can be slotted in later.

## Error codes

`unauthorized`, `protocol_unsupported`, `unknown_type`, `bad_request`, `not_found`, `tool_not_allowed`, `profile_invalid`, `seal_key_mismatch`, `context_changed`, `busy` (a turn is already running in that conversation), `model_retry_exhausted`, `provider_error`, `internal`.

## Implementation notes (`luuna-agent`, Phase 1)

These fill gaps the contract above leaves open. They add fields or cases; they change no field the contract defines.

- **Error replies.** Every error is `{"type":"error","reply_to":<id>,"code":<code>,"message":<text>}`. `reply_to` is absent only when the line could not be read (not JSON, no string `id`, or longer than 4 MiB); the connection stays open and the next line is read. Messages never carry content or provider response bodies.
- **Order of checks in `hello`.** `protocol` other than 1 → `protocol_unsupported`; the service token or an unknown app token → `unauthorized`; a token whose profile file is missing or does not load → `profile_invalid`; a `seal_key` that is not base64 of 32 bytes → `bad_request`. A second `hello` on one connection → `bad_request`. Any other message before `hello` succeeds → `unauthorized`.
- **Which messages need `open` first.** `submit`, `tool_result`, `cancel` and `history` act on a conversation this connection has opened (it holds the validated system, tools and model); otherwise `not_found`. `delete` needs only the profile, so an app that lost its seal key can still delete. A conversation of another profile is `not_found`, never named.
- **`open` validation.** `system` defaults to `""` and `tools` to `[]`. Each tool needs a string `name` and an `input_schema` object; a name offered twice is `bad_request`. A model the profile does not list is `bad_request`. `thinking`, when present, must be exactly `{"type":"adaptive"}`; `effort` one of `low`, `medium`, `high`, `xhigh`, `max`. `max_output_tokens` is clamped to the profile (0 is `bad_request`).
- **Fingerprint.** SHA-256 of `{model, system, tools}` serialized with object keys sorted, so a client that reorders JSON keys between launches does not see `context_changed`. `max_output_tokens`, `effort` and `thinking` are not part of it and may change on each `open`.
- **States.** `opened.state` is `idle`, `running` (a turn is running; after a restart its driver resumes now) or `parked` (waiting on `pending_tool_calls`). `cancelled.state` is always `idle`. History turn states are `running`, `parked`, `done`, `failed` and `cancelled`.
- **`pending_tool_calls` entries** have the `tool_call` event's fields: `turn_id`, `call_id`, `name`, `input`, `park_token`. Each offer mints a fresh park token and replaces the stored hash, so only the newest token is accepted for a parked call (`bad_request` otherwise). A result for a call already answered is `duplicate:true` whatever token it carries.
- **Rounds.** `turn_started` is sent before every model call of a turn, with `round` = the 1-based number of that call in the turn; `assistant_message.round` is the same number. `turn_finished.rounds` is the number of model calls the turn made. `usage` is summed over them.
- **Every `tool_use` gets a `tool_result`,** so the transcript is always valid to replay: a call to a tool this conversation does not offer, a call in a response that stopped for another reason (for example `max_tokens`), and a call answered by `cancel` get an error result that is journaled and never sent to the client.
- **Round limit.** After `max_tool_rounds` tool rounds the last request carries the round-limit text block after the tool results and `tool_choice: {"type":"none"}`. If the model still asks for tools, they get error results and the turn fails with `provider_error`.
- **`pause_turn`** is resumed with another model call. A turn makes at most `2 × max_tool_rounds + 4` model calls.
- **Retries.** Transient HTTP failures are retried inside one model step (the provider rules above); when they are exhausted the turn fails with `model_retry_exhausted`. A final status (a 4xx other than 408/409/429, a 429 without `retry-after`, `x-should-retry: false`) fails it with `provider_error`. Separately, a step left `claimed` by a crash is tried at most three times in all.
- **Cancel** abandons an in-flight model call (its step is recorded `unknown` and never retried), answers parked calls with error results, and records the turn `cancelled`.
- **Events go to the connection that last opened the conversation.** With no connection bound they are dropped; the journal is the record, and `open` and `history` recover it. A model call already in flight when the app disconnects finishes and is committed (the key it was started with stays in memory until that step ends); the run then parks or finishes, and nothing further runs without a connection.
- **Sealing.** AES-256-GCM (`ring`), row = 12-byte random nonce ‖ ciphertext ‖ tag, AAD = `conversation_id` NUL `kind` NUL `seq`. Kinds are `config` (system, tools, model and limits), `user`, `assistant` (the provider's message bytes), `tool_result` and `note` (the round-limit text). The journal also sets `secure_delete=ON`, and `delete` checkpoints the WAL, so deleted rows do not stay on disk.
- **Tokens file.** `tokens.json` is `{"version":1,"profiles":{"<profile>":{"sha256":"<hex>","minted_at":"<RFC 3339>"}}}`, mode 0600, written atomically and read on every `hello`.
- **Profiles.** Unknown keys make a profile fail to load. Every `read` tool is treated as reading private data for the trifecta check. An override inherits its rule's `untrusted` unless it sets one; an override wins over an exact rule, which wins over `*`.
