# Luuna app agent protocol, version 1 (Phase 1)

Shared contract between the Luuna runtime (`crates/luuna-agent`) and app clients (first: Daily Workspace). Both implementations must follow this file exactly. Background and rationale: [ADR 0102](decisions/0102-app-agent-host.md). The sections up to "Implementation notes" are the shared contract as agreed with the first client; the notes after them record how `luuna-agent` reads the points the contract leaves open.

The contract includes the amendments of 2026-12-05 (A1 to A10, made after an independent review and before anything shipped, so the protocol number stays 1). Each is folded into the section it changes and marked with its number.

## Goals of Phase 1

- One durable agent host in Luuna that several apps use, each through its own **profile** (per app / situation).
- The profile is chosen by the **credential the caller presents**, never by a request field.
- Every tool in Phase 1 is **client-executed**: the run parks, the app executes the tool with its own adapters and approval rules (Daily Workspace keeps `AssistantToolRunner`, `VaultChanges`), and returns the result. Luuna never touches the vault.
- Crash-safe: a `kill -9` of the runtime at any point loses no committed turn, never repeats a client tool, and resumes a parked run.
- Transcripts at rest are sealed with a key only the app holds.
- Opt-in only. Daily Workspace's Swift loop stays the default engine.

## Credential diagnostics and remediation

`lu doctor` includes an advisory `app-agent-host` item. It checks successfully loaded
profiles in the reporting runtime's own data directory and warns when any allows
Anthropic but that runtime's environment has no usable Anthropic key. Other
providers, including OpenAI OAuth, do not satisfy that requirement. Invalid profiles
are not treated as loaded permissions.

`lu agent profiles` remains an offline inspection command. Structural `valid` is
independent of `credentials`, which lists each allowed provider with a boolean
`present` and `source: "credential_chain"`. Text output labels the same evidence.
These observations describe the CLI's current credential chain, **not** an
already-running host; host readiness is unknown here. Only presence is shown,
never credential values. Provider lookup uses the nonblank `LUUNA_PI_` alias
before the nonblank canonical variable.

For a missing Anthropic key, run `lu auth set ANTHROPIC_API_KEY` and restart the
runtime. Saving a key does not update an already-running host. A missing-key turn
still fails with `provider_error` before any provider request and includes this
remedy; it does not prevent unrelated providers from running.

## Transport

- A Unix domain socket at `<LUUNA_DATA_DIR>/agent/agent.sock` (directory mode 0700, socket 0600). The path is also printed by `lu agent socket --json` → `{"socket": "<abs path>"}`.
- On accept, the server checks the peer's uid equals the runtime's uid (`peer_cred`) and refuses otherwise. (Phase 2 adds macOS code-signature checks of the peer via `LOCAL_PEERTOKEN`, behind the `CallerVerifier` trait.)
- Framing: newline-delimited JSON (one UTF-8 JSON object per `\n`-terminated line). The server accepts client lines of at most 4 MiB; the client accepts server lines of at most 64 MiB, since a `history` reply can be large (A10). Every client message has a string `id`; every direct response echoes it in `reply_to`. Server-pushed events carry no `reply_to` but carry `conversation_id`.
- Field names are `snake_case`. Unknown fields are ignored. Unknown `type` → `error` with code `unknown_type`.

## Authentication and profiles

- Each app has a profile file in `<LUUNA_DATA_DIR>/agent/profiles/<profile>.toml` and a per-app token minted by `lu agent token <profile> --json` → `{"profile": "...", "token": "<64 hex chars>"}`. Only the SHA-256 of the token is stored (`<LUUNA_DATA_DIR>/agent/tokens.json`, 0600). Minting again replaces the old token. The admin `LUUNA_API_TOKEN` is never accepted on the socket and an app token is never accepted by the HTTP API.
- Built-in profile `daily-workspace` (written on first run if missing; a file that is byte for byte the first Phase 1 text, which used `name = "*"`, is replaced). Its tools are Daily Workspace's `AssistantTool` cases, listed by name (A8):

```toml
profile = "daily-workspace"
providers = ["anthropic"]
models = ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"]
max_tool_rounds = 20
max_output_tokens = 64000
# Every tool is client-executed. kind: read | write | egress.
# untrusted = the tool can return text written by third parties.
# Tools are listed by name: a profile may not combine name = "*" with untrusted = true.
[[tools]]
name = "get_agenda"
kind = "read"
untrusted = true
# ... one [[tools]] entry each, all kind = "read", untrusted = true:
# get_agenda, list_projects, get_project, list_open_loops, read_note, search_notes,
# get_daily_note, list_notes, get_backlinks, resurface_notes
# kind = "write", untrusted = false: create_note, edit_note, append_to_note, capture,
# add_under_heading
# kind = "write", untrusted = true (its view command returns stored text): memory
```

The exact file is `DAILY_WORKSPACE` in `crates/luuna-agent/src/profile.rs`.

- **Deny by default.** A tool is usable only if the profile allows it. The client offers tool definitions at `open`; the server rejects the open with `tool_not_allowed` naming any offered tool the profile does not allow. The model is only given the allowed set; a model call to any other name is answered with an error tool_result and never sent to the client.
- **Tool definitions are `{name, description, input_schema}` only (A7).** A definition with any other field (`type`, which could select a provider-run server tool, `strict`, `cache_control`, …) is `bad_request`. The server rebuilds each definition from those three fields before it reaches the provider.
- **Profile tools are explicit (A8).** A rule `name = "*"` may not be `untrusted = true`; such a profile fails to load (`profile_invalid`). Untrusted tools are listed by name.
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
| `hello` | `token`, `protocol` (1), `seal_key`, `client` (`{name, version}`) | `hello_ok {profile, protocol, limits:{max_tool_rounds,max_output_tokens}, models, providers}` |
| `open` | `conversation_id?` (omit = new, UUIDv7 assigned), `system` (string), `tools` ([{name, description, input_schema}], A7), `model`, `provider?` (optional compatibility assertion: `anthropic` or `openrouter`; inferred from `model`), `max_output_tokens?`, `max_tool_rounds?` (A1), `effort?` (`low`..`max`), `thinking?` (`{"type":"adaptive"}` or omitted) | `opened {conversation_id, state, pending_tool_calls:[...]}` |
| `submit` | `conversation_id`, `request_id` (client UUID; idempotency key), `content` (a non-empty string, or a non-empty list of `text`, `image` and `document` blocks, A7) | `accepted {turn_id, duplicate:bool}`, then events |
| `tool_result` | `conversation_id`, `call_id`, `park_token`, `content` (a string, or a list of `text` and `image` blocks, A7), `is_error` | `tool_result_ok {duplicate:bool}` |
| `cancel` | `conversation_id`, `keep_partial?` (bool, default false, A4) | `cancelled {state:"idle", turn_id?, turn_state?}` |
| `history` | `conversation_id`, `turn_id?` (A12) | `history {turns:[{turn_id, request_id, user, assistant:[raw message objects], state}]}` |
| `delete` | `conversation_id` | `deleted {}` (rows removed, `VACUUM`-free; journal records only a tombstone with no content) |
| `delete_all` | `keep?` ([conversation_id], A11) | `deleted {count}`: every conversation of the caller's profile except those in `keep`, each removed as by `delete` |

Content of any other block type (`tool_use`, `tool_result`, `thinking`, server-tool blocks, a block with no `type`) is `bad_request`, and nothing is committed (A7).

`open.max_tool_rounds` (A1) narrows the profile's limit: it is clamped to `1..=profile.max_tool_rounds`, stored with the conversation (an `open` without it uses the stored value, else the profile's) and is not part of the fingerprint. Daily Workspace sends its `maxToolRounds` setting.

`cancel.keep_partial` (A4): when true, the turn's completed rounds (model messages whose every tool call has a committed result) stay in replay; still-parked calls of the last round are closed with the error result "Cancelled by the user before this tool ran."; the turn becomes `cancelled_partial`. If no model message of the turn was committed yet there is nothing to keep, and the turn becomes `cancelled`. When false, the whole turn becomes `cancelled` and is excluded from replay. `cancelled.turn_id` and `cancelled.turn_state` (`cancelled` or `cancelled_partial`) are present when the cancel ended a turn. Client flow on Stop after tools already ran: send the `tool_result` of every call that finished, then `cancel {keep_partial:true}`; if no tool changed anything, `cancel` without it.

`history.turn_id` (A12) returns only that turn (`not_found` if it is not this conversation's). A `history` reply longer than the client's 64 MiB line cap is refused with `bad_request` instead of being sent; a client resyncing one turn asks for it by `turn_id`, which its own limits keep well under the cap.

`delete_all` (A11) lets a client honour "delete all history" for conversations it no longer has ids for (an earlier launch, a crash before the id was saved). It only ever touches the caller's profile. Like `delete`, it needs no seal key and stops any run first.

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

## Turn states and replay

A turn is `running`, `parked` (waiting on client tool results), `done`, `failed`, `cancelled` or `cancelled_partial`. `history` lists every turn with its state.

- **Excluded from replay (A3).** The entries of a `failed` or `cancelled` turn (its user content, model messages and tool results) are not sent to the provider on later turns. They stay sealed in the journal until `delete`. A `cancelled_partial` turn is replayed (A4).
- **Stopped (A3).** A model message whose `stop_reason` is `refusal`, `max_tokens` or `model_context_window_exceeded` is committed and sent as `assistant_message`, and then the turn fails with code `stopped`, so it is excluded from replay. This matches the client's local rule: nothing from that turn was kept.
- **Round limit outcome (A2).** If the model still asks for tools on the final request (after `tool_choice: none`), its calls get error results and the turn fails with code `tool_limit`. The client maps it to its "needed more than N rounds" error.
- **A tool call with no tools.** If the model calls a tool in a conversation that offered none, the call gets an error result and the turn fails with `provider_error`; being failed, it is never replayed, so no request carries tool blocks without `tools`.

## Durability rules (the journal)

SQLite file `<LUUNA_DATA_DIR>/agent/journal.sqlite`, WAL, `synchronous=FULL`, separate from the runtime database. Tables (sketch): `conversations(id, profile, seal_key_hash, fingerprint, created_at, deleted_at)`, `turns(id, conversation_id, request_id UNIQUE per conversation, state, created_at)`, `entries(conversation_id, seq, turn_id, kind, sealed BLOB, meta JSON)` append-only, `steps(id, turn_id, round, kind model|tool, call_id, state claimed|done|unknown|parked, attempts, park_token_hash)`.

1. A `submit` is committed (turn row + sealed user entry) before `accepted` is sent. A repeated `request_id` returns `duplicate:true` and re-emits nothing new.
2. A model call is a step: `claimed` is committed before the HTTP request; the full assistant message is committed (`done`) before any event about it is sent. After a crash, a `claimed` model step is retried (max 2 retries per step, then `turn_failed` code `model_retry_exhausted`).
3. A client tool call is committed `parked` (with SHA-256 of a random `park_token`) before `tool_call` is sent. The tool result is committed before the run continues. A repeated result for the same `call_id` is `duplicate:true` and ignored. Server never re-runs a client tool; after a restart it re-sends parked `tool_call`s to a reconnecting client (in `opened.pending_tool_calls`), and the client deduplicates by `call_id` (Daily Workspace: a write already proposed is found in VaultChanges, not proposed twice).
4. Round limit: after `max_tool_rounds` the last request tells the model to answer from what it has (same as Daily Workspace's loop). See A2 for the outcome when it still asks for tools.
5. Transcript is append-only; content blocks are replayed to the provider exactly as stored, except the turns A3 excludes.
6. Nothing is logged with content. Logs carry ids, counts, stop reasons, durations.
7. **Park tokens (A5).** Re-offering a parked call (at `open`) issues an additional token. Every token issued for a call stays valid until the call has a result. The client still prefers the newest token.
8. **Duplicates start work; a start is never dropped (A6).** A duplicate `submit` whose turn is `running`, or a duplicate `tool_result` whose turn is `running` (its round complete), starts the turn's driver if none is live. A driver start that arrives while the previous driver is still ending waits for it and then runs; it is never dropped.
9. **A disconnected driver stops (A9).** With no connection bound to the conversation, the driver commits what is in flight (a model call already sent) and then starts no new model call. The turn stays `running` (or `parked`, if the committed message parked it) and resumes on the next `open`.
10. **A late result changes nothing.** A model result is committed only while its step is still `claimed` and its turn still `running`; one that arrives after the turn was cancelled or failed is dropped. A turn is failed (and `turn_failed` sent) only if it was still active, and only after that is committed.

## Provider

Phase 1: Anthropic Messages API, non-streaming (`POST https://api.anthropic.com/v1/messages`, `anthropic-version: 2023-06-01`), key from Luuna's credential chain (`ANTHROPIC_API_KEY`, ADR 0070). Retries follow Daily Workspace's `RetryingAgentTransport` rules (408/409/429/5xx/529, `retry-after`, max 2, a 429 without retry-after is final). A request that times out is never retried (the provider may still be generating, and billing, the answer): the turn fails with `provider_error`. The runtime gives one request 30 minutes. The stored message is the response body exactly as received. Engines sit behind an `AgentEngine` trait, so Pi Durable or the Agent SDK can be slotted in later.

**OpenRouter chat completions (supersedes A13's incompatible Messages wire format).** OpenRouter uses non-streaming `POST https://openrouter.ai/api/v1/chat/completions` with `stream:false` and `Authorization: Bearer`. Credentials come from the runtime's existing ADR 0070 environment, `LUUNA_PI_OPENROUTER_API_KEY` first, then `OPENROUTER_API_KEY`. A missing key fails only that provider's turns, naming its variable; Anthropic credentials are not a fallback.

Routing is model-based: a model containing `/` (including `~vendor/model` aliases) selects OpenRouter; other ids select Anthropic. The profile must allow both the provider and exact model. Thus `open {model:"deepseek/deepseek-v4-flash", ...}` needs no provider field. Existing `open.provider` clients remain supported: the field is an assertion and must match the model or the host returns `bad_request`. Omitted and matching explicit providers are equivalent on reconnect. The model remains in the context fingerprint, so changing it on reconnect returns `context_changed`; a mismatched explicit provider is rejected before that check. `hello_ok.providers` advertises allowed providers. The built-in Daily Workspace and Sentinel provider/model lists, edited installed profiles and Sentinel restrictions are unchanged.

Client and journal mapping:

- The sealed assistant row stores the **full completion envelope**, exactly as received, not a reconstructed assistant object. `assistant_message.message` and each `history.turns[].assistant[]` expose that same raw envelope, including whitespace, escaping, native usage and all provider fields. Daily Workspace must read `choices[0].message.content` for visible text (null means no text), rather than Anthropic's `content[]`. `text_delta` is a convenience derived from a string content, not a source for reconstruction.
- Live execution, history replay and parked-call recovery use the same parser: the first choice's `message` must have `role:"assistant"`. Request replay inserts the exact raw JSON substring of `choices[0].message` as a chat message. No reserialization or filtering of assistant fields occurs. In particular `reasoning`, `reasoning_content`, `reasoning_details` (including encrypted data/signatures), null content, unknown provider metadata and original JSON-string tool arguments are retained. A reasoning-only assistant is not dropped. Additional choices and envelope metadata remain stored/exposed but are not replayed. Claude-only request controls `thinking` and `output_config` are omitted; the host does not manufacture reasoning controls.
- Profile-authorized `{name,description?,input_schema}` definitions become `{type:"function",function:{name,description?,parameters:input_schema}}`. Assistant `tool_calls[]` must contain `type:"function"`, string `id`, `function.name` and JSON-string `function.arguments` decoding to an object. Invalid arguments fail the request, never become an empty object. The normal `tool_call` event carries `call_id=id`, `name`, and decoded `input`; tools remain client-executed and subject to the existing authorization, park-token and round-limit rules. Raw arguments remain untouched in storage and request replay.
- Each protocol `tool_result` becomes a chat message `{role:"tool",tool_call_id:call_id,content:...}`. The journal retains `is_error`; chat has no equivalent flag, so the supplied content is sent unchanged apart from media conversion. Clients should describe errors in their result content. Grouped tool results are emitted first, in journal order, followed by any user text. The final-round request uses `tool_choice:"none"`.
- Nonempty `system` becomes the initial `role:"system"` message. User strings stay strings; text blocks become chat text parts. Image URL/base64 sources become `image_url.url` (base64 uses a `data:<media_type>;base64,...` URL). Text document sources become text parts; URL/base64 documents become `file` parts with `file_data` and a title filename (default `document.pdf`). Tool-result media uses the same conversion. Unsupported source/block shapes fail with `provider_error`, not silent omission; model media support remains provider-dependent.
- First-choice `finish_reason` maps `stop` to `end_turn`, `tool_calls` to `tool_use`, `length` to `max_tokens`, and `content_filter` to `refusal`; other strings pass through. Existing `stopped` handling applies to max-token/refusal endings. Event/journal normalized usage maps `prompt_tokens` to `input_tokens` and `completion_tokens` to `output_tokens` (missing counts default to zero); full native usage, including reasoning/cache details, remains in the exact envelope. Turn usage aggregates the normalized counts.

Retries retain the shared policy: at most two retries for 408/409/429/5xx (including 529), `x-should-retry` advice, numeric `retry-after-ms` before `retry-after`, a 60-second advice ceiling, and exponential 500 ms backoff capped at 8 seconds. A 429 without advice is final unless explicitly overridden. Timeouts are final. Connect failures before sending may retry; ambiguous send failures and truncated responses are final, never automatically resubmitted. Crash recovery of a claimed journal step retains its separately documented bounded policy. Commit-before-event, cancellation precedence and failed/cancelled-turn replay exclusion are unchanged; no journal migration is needed.

**Provider privacy and the Sentinel profile (A14, 2026-12-06).** Every OpenRouter request carries `"provider": {"data_collection": "deny"}`, so OpenRouter routes only to providers that do not store or train on prompts (its default is `allow`). A model with no such provider fails the turn as a provider error rather than falling back. A second built-in profile, `daily-workspace-sentinel`, serves Daily Workspace's Sentinel (the manager's background hole-hunt, ADR 0107): the same providers and models as `daily-workspace`, only its 10 read tools, no write, memory or egress tool, `max_tool_rounds = 6` and `max_output_tokens = 8000`. It has its own token (`lu agent token daily-workspace-sentinel --json`), so the Sentinel never runs with the `daily-workspace` token's write tools.

## Error codes

`unauthorized`, `protocol_unsupported`, `unknown_type`, `bad_request`, `not_found`, `tool_not_allowed`, `profile_invalid`, `seal_key_mismatch`, `context_changed`, `busy` (a turn is already running in that conversation, or, for `submit` and `tool_result`, another connection opened the conversation since this one did; opening it again binds it back), `model_retry_exhausted`, `provider_error`, `tool_limit` (A2), `stopped` (A3), `internal`.

Codes a `turn_failed` event can carry: `model_retry_exhausted`, `provider_error`, `tool_limit`, `stopped` and `internal`.

## Implementation notes (`luuna-agent`, Phase 1)

These fill gaps the contract above leaves open. They add fields or cases; they change no field the contract defines.

- **Error replies.** Every error is `{"type":"error","reply_to":<id>,"code":<code>,"message":<text>}`. `reply_to` is absent only when the line could not be read (not JSON, no string `id`, or longer than 4 MiB); the connection stays open and the next line is read. Messages never carry content or provider response bodies.
- **Order of checks in `hello`.** `protocol` other than 1 → `protocol_unsupported`; the service token or an unknown app token → `unauthorized`; a token whose profile file is missing or does not load → `profile_invalid`; a `seal_key` that is not base64 of 32 bytes → `bad_request`. A second `hello` on one connection → `bad_request`. Any other message before `hello` succeeds → `unauthorized`.
- **Which messages need `open` first.** `submit`, `tool_result`, `cancel` and `history` act on a conversation this connection has opened (it holds the validated system, tools and model); otherwise `not_found`. `delete` needs only the profile, so an app that lost its seal key can still delete. A conversation of another profile is `not_found`, never named.
- **`open` validation.** `system` defaults to `""` and `tools` to `[]`. Each tool must be an object with only `name`, `description` and `input_schema` (A7), a string `name`, an `input_schema` object and, if present, a string `description`; a name offered twice is `bad_request`. `max_tool_rounds` is a non-negative integer, clamped (0 becomes 1). A model the profile does not list is `bad_request`. `thinking`, when present, must be exactly `{"type":"adaptive"}`; `effort` one of `low`, `medium`, `high`, `xhigh`, `max`. `max_output_tokens` is clamped to the profile (0 is `bad_request`).
- **Fingerprint.** SHA-256 of `{model, system, tools}` (the rebuilt definitions) serialized with object keys sorted, so a client that reorders JSON keys between launches does not see `context_changed`. `max_output_tokens`, `max_tool_rounds`, `effort` and `thinking` are not part of it and may change on each `open`.
- **States.** `opened.state` is `idle`, `running` (a turn is running; its driver starts now, after a restart or after the app was away, A9) or `parked` (waiting on `pending_tool_calls`). `cancelled.state` is always `idle`. History turn states are `running`, `parked`, `done`, `failed`, `cancelled` and `cancelled_partial`.
- **`pending_tool_calls` entries** have the `tool_call` event's fields: `turn_id`, `call_id`, `name`, `input`, `park_token`. Each offer mints an additional park token; every token issued for the call is accepted until it has a result (A5). A token never issued for the call is `bad_request`. A result for a call already answered is `duplicate:true` whatever token it carries.
- **Rounds.** `turn_started` is sent before every model call of a turn, with `round` = the 1-based number of that call in the turn; `assistant_message.round` is the same number. `turn_finished.rounds` is the number of model calls the turn made. `usage` is summed over them.
- **Every `tool_use` gets a `tool_result`,** so the transcript is always valid to replay: a call to a tool this conversation does not offer, a call in a response that stopped for another reason (for example `max_tokens`), and a call answered by `cancel` get an error result that is journaled and never sent to the client.
- **Round limit.** After `max_tool_rounds` tool rounds the last request carries the round-limit text block after the tool results and `tool_choice: {"type":"none"}`. If the model still asks for tools, they get error results and the turn fails with `tool_limit` (A2).
- **`pause_turn`** is resumed with another model call. A turn makes at most `2 × max_tool_rounds + 4` model calls.
- **Retries.** Only connect failures and HTTP 408/409/429/5xx (including 529) may retry inside one model step, at most twice; exhausted transient retries fail with `model_retry_exhausted`. `x-should-retry: false` vetoes retries; `true` cannot promote another status or override the final 429 rule. A 429 without usable `retry-after-ms` or `retry-after` advice is final. Advice above the configured `max_retry_after` (60 seconds by default) is final `provider_error`, not a capped sleep, a wait beyond the cap, or `model_retry_exhausted`. Supported advice retains its existing parsing: non-negative finite numeric milliseconds take precedence over non-negative finite numeric seconds; absent advice uses exponential backoff. Every response-body read failure (including a cut-off body or body-read timeout) and every non-connect send failure (including an ambiguous disconnect after sending the request) is final `provider_error`, without another provider request: the answer may already have been billed. Timeouts are always final, even if also classified as connect errors. Other final statuses also fail with `provider_error`. Separately, a step left `claimed` by a crash is tried at most three times in all.
- **Cancel** abandons an in-flight model call (its step is recorded `unknown` and never retried), answers parked calls with error results, and records the turn `cancelled` or, with `keep_partial`, `cancelled_partial` (A4). A cancel from another connection while the model is answering wins: the late result is not committed.
- **Events go to the connection that last opened the conversation.** With no connection bound they are dropped; the journal is the record, and `open` and `history` recover it. A model call already in flight when the app disconnects finishes and is committed (the key it was started with stays in memory until that step ends); the driver then starts no new model call (not for `pause_turn`, not after error-answered calls), and the turn waits, `running` or `parked`, for the next `open` (A9).
- **Drivers.** One driver runs a conversation at a time. A start that arrives while the previous driver is still ending (for example, a client that submits the instant it reads `turn_finished`) is queued behind it, never dropped (A6); a queued driver that finds its turn no longer `running` ends at once.
- **Sealing.** AES-256-GCM (`ring`), row = 12-byte random nonce ‖ ciphertext ‖ tag, AAD = `conversation_id` NUL `kind` NUL `seq`. Kinds are `config` (system, tools, model and limits), `user`, `assistant` (the provider's message bytes), `tool_result` and `note` (the round-limit text). The journal also sets `secure_delete=ON`, and `delete` checkpoints the WAL, so deleted rows do not stay on disk.
- **Tokens file.** `tokens.json` is `{"version":1,"profiles":{"<profile>":{"sha256":"<hex>","minted_at":"<RFC 3339>"}}}`, mode 0600, written atomically and read on every `hello`.
- **Profiles.** Unknown keys make a profile fail to load. Every `read` tool is treated as reading private data for the trifecta check. An override inherits its rule's `untrusted` unless it sets one; an override wins over an exact rule, which wins over `*`. A `*` rule with `untrusted = true` fails to load (A8).
- **Journal files.** The journal is created 0600, and on every open the database and its `-wal` and `-shm` files are set to 0600. `tokens.json` is changed under an exclusive lock on `tokens.json.lock`, so two `lu agent token` runs cannot lose a token. The seal key's base64 text and decoded bytes, and every received line, are zeroed after use.
