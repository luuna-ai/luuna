# ADR 0071: Committed repository settings, applied only with the developer's trust

Date: 2026-11-30. Status: accepted. Part of the repo-local, zero-setup direction (ADRs 0067 to 0070). Prepares the sandbox-by-default change.

## Context

Luuna's data already lives in the repository it works on (`.luuna/`, ADR 0067). A team also wants to commit how Luuna behaves in that repository, starting with the agents' sandbox. Tools that read committed settings (direnv, VS Code workspace trust, mise, Claude Code and Codex project settings) all face the same problem: anyone who can push can change the file, so a file that loosens a protection must not take effect just because it was cloned or pulled. The pattern they converge on is explicit, per-file trust that a change to the file revokes.

## Decision

1. **One small committed file.** `.luuna/config.toml` in a project repository's checkout, `version = 1`, with a `[sandbox]` table: `agents = "on" | "off"` (default `on`) and `network = "open" | "none"` (default `open`). Unknown fields, other versions, files over 64 KiB, a symlinked file or a symlinked `.luuna` folder make the file ignored. Problems are named without echoing the file's content, so a misplaced secret is never shown back.
2. **Safer settings apply at once; looser ones wait for trust.** `network = "none"` applies from any usable file. `agents = "off"` applies only when this developer trusted that exact file, recorded by SHA-256 in `<data_dir>/projects/<id>/trust.json` (the private data folder, never the repository). Any edit to the file changes the hash, so the setting waits for trust again.
3. **Across repositories the strictest wins.** The project's agents run unsandboxed only when every repository with usable settings asks for it in a trusted file. The network is cut when any of them asks.
4. **Shown and trusted through the shared contract.** `GET /api/v1/projects/{id}/repo-config` lists each repository's file, hash, problem, settings, trust and the settings waiting for trust, plus what applies now. `POST /api/v1/projects/{id}/repo-config/trust` takes `{repository, hash}` and refuses with 409 when the file is missing, unusable or no longer has that hash, so a developer trusts only what they reviewed. Both are in the capability catalog, the API client, the desktop's "Repository settings" panel and the terminal (`repo-config`, `trust-repo-config --repository … --hash …`). Trust is recorded as a `project.repo_config.trusted` event.

## Consequences

This change reads, shows and trusts the settings; the next change (sandbox every agent by default) makes the runtime apply `effective` when it starts writers and checks. Nothing about the current behaviour loosens. Further settings join the same file only with the same rule: a setting that weakens a protection waits for trust.

## Evidence

`crates/luuna-runtime/src/repo_config.rs` unit tests: known settings parse; unknown fields are refused without echoing values; turning the sandbox off waits for trust; cutting the network applies without trust. `crates/luuna-runtime/tests/store_repository_git.rs`: a sandbox-off file waits for trust, applies once trusted and waits again after an edit, and a stale hash is refused with 409; invalid and symlinked files are ignored and never trusted. `node scripts/check-contracts.mjs` passes with the new routes.
