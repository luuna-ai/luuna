# ADR 0070: Provider credentials come from a chain, and `lu auth` shows where

Date: 2026-11-30. Status: accepted. Builds on [ADR 0050](0050-first-run-terminal-setup.md) and [ADR 0069](0069-minted-service-token.md). Part of the repo-local, zero-setup direction.

## Context

`lu init` asked for an OpenRouter key and saved it in plain text in the private `environment.json`. Nothing showed which key the runtime would use, or where it came from, and nothing used the operating system's keychain. The tools we studied (gh, the cloud CLIs, Docker, the AI coding CLIs) resolve credentials through a fixed chain and keep them in the OS keychain when one exists. Our research also set a firm rule: Luuna never reads another tool's subscription credentials (Claude.ai, Codex). A subscription can be used only by running that tool's own unmodified binary.

## Decision

1. **One chain, in this order:** the process environment, then the OS keychain, then the private settings file. The first that has a value wins, and nothing overrides an exported variable. `lu init` asks for a key only when none of the three has a provider key.
2. **Keychains.** On macOS this is the login Keychain, through `security` (service `luuna`, account = the variable name). On Linux it is the freedesktop Secret Service, through `secret-tool`. Values go to these tools on stdin, never on a command line. Windows, a Linux host without `secret-tool`, a keychain that refuses, or `LUUNA_KEYCHAIN=off` all fall back to the private settings file (owner-only, outside every repository). The settings file records only the names kept in the keychain (`LUUNA_KEYCHAIN_NAMES`).
3. **Only the runtime receives keychain values.** They are read when Luuna starts the local runtime and passed to it alone. The terminal client and component processes do not get them.
4. **`lu auth status | set <NAME> | remove <NAME>`.** `status` lists the service token and every provider key, plus `LUUNA_GITHUB_TOKEN` and `LUUNA_PI_AUTH_FILE`, with each one's source: environment, keychain, private settings file or not set. It never shows a value. `set` reads the value hidden, or from stdin for scripts, and stores it in the keychain when there is one. `remove` forgets it in both places. Only the known names are accepted. The runtime starts with the same precedence `status` reports (environment, then keychain, then file). A key already in the keychain is never shadowed by a file copy: `set` refuses while the keychain cannot be written, and `remove` refuses while it is off or missing, so the secret is never left in the keychain unnamed.
5. **A running runtime keeps the keys it started with.** `set` and `remove` say so instead of restarting it, because a restart would interrupt work in progress.

## Consequences

On macOS and on Linux desktops, provider keys no longer sit in a plain file. `lu auth status` answers "which key is Luuna using?" without showing any value. Existing `environment.json` keys keep working; a key moves to the keychain once it is set again with `lu auth set`.

## Evidence

- Unit tests in `crates/luuna-tui/src/credentials.rs` cover:
  - a stored key goes to the keychain and never to the file;
  - without a usable keychain, the file is the fallback;
  - the environment wins;
  - unknown names and unsafe values are refused;
  - `remove` clears the key everywhere;
  - a key in the keychain is neither shadowed by a file copy nor orphaned when the keychain is off;
  - `status` shows sources only.
- Binary tests in `crates/luuna-tui/tests/setup.rs` cover set, status, environment override and remove, both with the file and with a stand-in `secret-tool`.
- By hand: with a stand-in Secret Service, `lu auth set OPENROUTER_API_KEY` kept the key out of `environment.json`, and `lu doctor` started the runtime, which reported `provider_credentials configured: OPENROUTER_API_KEY`. The runtime process environment held the key.
