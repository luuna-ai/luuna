# ADR 0090: Close sandbox and secret leaks

Date: 2026-12-05. Status: accepted. The owner asked for the "must fix" findings of the 5 December repository review to be addressed; this record covers findings 2 to 5 and 12. It amends [ADR 0072](0072-sandbox-every-agent-by-default.md) (what an open network grants on macOS), [ADR 0070](0070-credential-chain.md) (where saved credentials go) and [ADR 0036](0036-orbit-and-project-sandbox.md) (what `lu sbx` withholds), and narrows the best-effort redaction of [ADR 0009](0009-candidate-validation-review.md) to one detector.

## Context

- **Prompt emit.** A prompt's name, `emitAs` and `emitDir`, a config target's `dir` and the legacy `emitDir`/`emitDirByTag` come from `.luuna/beacon/`, which is repo content and arrives with clones and merges. `lu prompts emit` joined them under the project root without a containment check, so `../../.zshrc` or a committed symlink wrote outside the project (recorded as GD27-GD32 and copied from the Go tool).
- **Seatbelt.** With the network open, the macOS profile added `(allow network*)`, which also allows connecting to Unix-domain sockets. A sandboxed agent could reach `/var/run/docker.sock`, start a container that mounts the home folder and read `~/.ssh`. bubblewrap was not affected.
- **Credentials in lu's environment.** `lu` relaunches itself with its saved private settings. When keys are kept in the settings file (no keychain, or `LUUNA_KEYCHAIN=off`), every provider key and `LUUNA_GITHUB_TOKEN` reached `lu`'s environment, where nothing reads them, and from there `lu sbx` (which held back only `LUUNA_API_TOKEN` and `LUUNA_URL`), editors, npm and hooks.
- **Three secret detectors.** The pre-push policy (`policy::line_finding`), the repair prompt filter (`luuna_executor::line_carries_token`) and Pi's diagnostic redaction (`redact_diagnostics`) disagreed. `"client_secret": "s3cr3tvalue1234"` and a JWT passed the repair filter and `{"apiKey": "abcd1234efgh5678"}` passed Pi's, so they reached the model provider. The check excerpt stored in `check.finished` (and the live `check.output` chunks) was not redacted at all.

## Decision

1. **Emit stays inside the project (Beacon RD100).** A target built from the store must lie below the project root (or the `--out-dir` folder) through plain names and pass through no existing symbolic link below it; otherwise emit refuses the whole call, in every mode, `--check` and `--dry-run` included. `--out` is the user's own path and is not limited.
2. **An open Seatbelt network is IP only.** The profile grants `system-socket`, outbound and inbound IP, binding a local IP port, and the resolver's socket (`/private/var/run/mDNSResponder`). No other Unix-domain socket is reachable, so "nothing else on the host is reachable" (ADR 0072) holds with the network open.
3. **Credentials reach only the runtime.** `lu`'s relaunch leaves out `credentials::NAMES`; the runtime receives them when `lu` starts it, as keychain values already did. `lu sbx` also withholds `LUUNA_GITHUB_TOKEN` when the developer exported it; provider keys they exported themselves still pass, for an agent run by hand.
4. **One detector.** `crates/luuna-secrets` holds the push check's rule (`line_finding`), strengthened with the shapes the other two found (an `Authorization` header or a bare `Bearer` value, npm-style `_authToken=`, `sk-`, `hf_`, `pypi-` and `xapp-` tokens, a 12-character minimum for secret-named values) and `redact`, which removes configured values, URL userinfo and private-key blocks, then replaces every line `line_finding` flags. The push check, explore's filters, the repair prompt, Pi's diagnostic tail and the executor use it; the two weaker detectors are deleted.
5. **Check output is redacted once, in the executor.** The stored excerpt and each live output chunk go through `redact`, with the values the executor's own environment holds under credential names as known values. When earlier output was cut off, the excerpt's partial first line is dropped, so a credential cut by the 4 KB window cannot survive in part. The repair path still redacts the whole artifact before cutting its tail.

## Consequences

The push check is somewhat stricter: an `Authorization` header with a literal value, a registry `_authToken=` literal and secret-named values of 12 to 15 characters now refuse a push, where before they passed. A repair prompt or Pi error loses a whole line that carries a credential rather than only the word. Live `check.output` chunks are redacted chunk by chunk, so a credential split across two 64 KiB reads is not caught; the stored excerpt and the repair evidence are not affected by that limit. The Go parity test for GD27-GD32 is replaced by library tests, since the port now refuses what Go writes.

## Evidence

- `crates/luuna-beacon/tests/authoring_api.rs`: `rd100_*` tests refuse each escaping field, config target, linked folder and linked file in every mode, leave the whole temporary folder unchanged, and still write ordinary targets and `--out`.
- `crates/luuna-sandbox/src/seatbelt.rs`: every network rule of an open profile is bounded to IP or the resolver; a macOS-only test listens on a Unix socket in the repository and checks `nc` reaches it outside the sandbox but not inside. Not run on a Mac host when this record was written.
- `crates/luuna-tui/src/setup.rs` and `sandbox.rs`: the relaunch carries no credential name, and the launcher's environment has no GitHub token.
- `crates/luuna-secrets`: the review's examples are found and redacted, every shape the old output filter found is still found, and ordinary code, placeholders and environment references are not; `crates/luuna-executor`: an excerpt is redacted and loses a line cut by the tail.
