# Luuna

Luuna is a local-first software engineering workbench for individual developers. One command, `lu`, keeps a project's tickets, expert memory, prompts and intent in the repository itself (`.luuna/`), and drives supervised [Pi](https://github.com/earendil-works/pi) agents through baselines, approved plans, scoped writers, checks and independent review. The developer always controls merging: Luuna's runtime has no automatic merge.

- **`lu` command line and terminal workbench** (`crates/luuna-tui`): one Rust executable for every command and the interactive workbench.
- **Runtime** (`crates/luuna-runtime`): an authenticated, loopback-only service that owns repository import, baselines, immutable plan approval, scoped writers, candidate checks, review and repair, with a durable event record.
- **Desktop app** (`apps/desktop`): a Tauri and React client for the same runtime.

> **Status:** v0.1.0 is tagged, and no binary release has been published yet. Build from source as described below. Mac and Windows support is only claimed where a run on that platform is recorded.

## Quick start

You need Rust 1.90.0 (pinned in `rust-toolchain.toml`), Git, and Node 24 or newer with npm: `lu init` installs Luuna's own copy of Pi with npm and runs it with Node. The repository's own JavaScript checks pin Node 24.19.0 and npm 11.9.0 (`.nvmrc`, `package.json`).

```sh
cargo build --locked -p luuna-tui     # builds the lu / luuna executable
export PATH="$PWD/bin:$PATH"          # bin/lu and bin/luuna launch it
cd /path/to/your/repo
lu init                               # guided setup of the repository's .luuna/ store
```

Agent runs also need a model provider. Keep credentials in your environment or keychain, never in the repository. See [docs/INSTALL.md](docs/INSTALL.md) for the POSIX installer and [docs/CLI-INSTALL.md](docs/CLI-INSTALL.md) for Windows.

## The `lu` command

Every command belongs to one group ([ADR 0076](docs/decisions/0076-one-lu-command-map.md)). Each verb runs in-process on the current repository's `.luuna/` store.

| Group | What it covers |
| --- | --- |
| `lu tickets` | Tickets and plans (the Missions engine) |
| `lu memory` | Expert memory with provenance (the Atlas engine) |
| `lu prompts` | Versioned prompts (the Beacon engine) |
| `lu intent` | Why the project exists and where it is going |
| `lu repos` | Status, commands and sync across a project's repositories, `lu repos tidy` for a clean worktree |
| `lu plan`, `lu run` | Plans, approvals and supervised agent runs |

`lu help` lists every verb. `lu sbx` opens a shell or agent CLI that can reach only the project's repositories, enforced by the operating system ([ADR 0036](docs/decisions/0036-orbit-and-project-sandbox.md)).

## Repository layout

| Path | Contents |
| --- | --- |
| `crates/luuna-tui` | The `lu` executable: command line and terminal workbench |
| `crates/luuna-runtime` | The runtime service |
| `crates/luuna-missions`, `luuna-atlas`, `luuna-beacon` | Native engines for tickets, memory and prompts |
| `crates/luuna-intent`, `luuna-intent-cli` | Intent and the `lu intent` commands |
| `crates/luuna-components` | How the runtime calls those engines |
| `crates/luuna-domain`, `luuna-storage` | Contracts and the SQLite store with its event stream |
| `crates/luuna-engine-pi`, `luuna-executor`, `luuna-process`, `luuna-git`, `luuna-discovery`, `luuna-sandbox` | Pi transport, check execution, process ownership, Git inspection, stack discovery and the sandbox |
| `apps/desktop` | Tauri desktop app |
| `packages/api-client`, `packages/ui` | Typed runtime client and the desktop component library |
| `schemas/`, `fixtures/`, `examples/` | Versioned contracts and the fixtures and examples that test them |
| `scripts/` | Smoke tests, audits and Windows packaging |
| `packaging/` | POSIX installer and Homebrew formula draft |
| `tools/pi` | Pi launch helper and the scope-guard tests |
| `docs/` | Architecture, decisions and guides ([index](docs/README.md)) |
| `.luuna/` | This repository's own tickets, memory, prompts and intent |

## Development

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

npm ci --ignore-scripts
npm test
npm run typecheck
npm run build
```

This repository has no CI ([ADR 0041](docs/decisions/0041-no-repository-ci.md)). Run the checks locally and list the ones you ran, on which platform, in each pull request. Read [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md) before changing the repository. [docs/CURRENT-ARCHITECTURE.md](docs/CURRENT-ARCHITECTURE.md) and the [decision records](docs/decisions/) govern new work.

To work on the desktop app, start the runtime with a private `LUUNA_API_TOKEN` of at least 32 bytes (`cargo run --locked -p luuna-runtime`), then run `npm run dev` for the browser client or `npm run desktop` for the native shell.

## License

Luuna is released under the [MIT license](LICENSE). The Missions, Atlas, Beacon and Intent engines are derived from MIT-licensed upstream projects whose notices are kept in [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) and [crates/luuna-intent/LICENSE](crates/luuna-intent/LICENSE). Report security issues as described in [SECURITY.md](SECURITY.md).
