# Intent

**Why a project exists and where you want it to go, in your own words.** Intent is the part of Luuna a person owns. Tickets track work, memory stores verified expertise, prompts store reusable instructions, and the runtime controls approved execution. An intent record never gives an agent authority to change a person's goals: agents may ask questions, attach notes and propose structure, and only a person accepts.

Intent is a Luuna-maintained, MIT-licensed adaptation of [jayminwest/roots](https://github.com/jayminwest/roots), imported with its history as Luuna Roots and renamed by [ADR 0080](../../docs/decisions/0080-intent-is-part-of-lu.md). The original license and attribution are kept; see [UPSTREAM.md](UPSTREAM.md) and [LICENSE](LICENSE).

## Crates

- `crates/luuna-intent` (this crate): domain rules, identities, the JSONL store, the human/agent guard and Claude Code hook settings. The runtime's `/api/v1/projects/{id}/intent` routes and the desktop Intent panel use it.
- `crates/luuna-intent-cli`: the `lu intent` commands, their help, and the interactive think, flow and tend sessions. `lu` runs them in process; there is no separate executable.

## Using it

```sh
lu intent init                       # .luuna/roots/ in this checkout
lu intent plant "The project works offline without losing user work"
lu intent queue                      # what needs you
lu intent think <idea-id>            # answer the open questions
lu intent tend                       # review what agents proposed
lu intent view
lu intent setup claude               # agents get `lu intent prime` at session start
```

`lu intent --help` lists every verb and `lu intent <verb> --help` shows one. `show`, `proposals`, `questions`, `sprouts`, `accept`, `reject` and `reject-sprout` go through the runtime, which is what the desktop panel uses; the rest run on the current folder's `.luuna/roots/` store and need no runtime. `lu init` creates the store and offers the hooks along with the tickets, memory and prompts stores.

Human prose lives under `.luuna/roots/human/`. The graph, questions, proposals, headings and events are JSONL beside it, merged with `merge=union`. `plant`, `think`, `flow`, `adopt` and `tend` need a terminal and an identified person (`LUUNA_ROOTS_USER` or Git's `user.name`); agent verbs use `--as agent:<name>` or `LUUNA_ROOTS_AGENT`. The store keeps the name `.luuna/roots/` and these variable names, so existing projects need no migration.

Intent reads linked tickets and memory records but never writes them. Link an idea from a ticket by its `r-` id in the ticket's `intent` field. These links are advisory context; an approved Luuna plan still binds its inputs and passes the runtime's checks and review.

For the complete command, storage and interactive-session map, read [ARCHITECTURE.md](ARCHITECTURE.md). The original design records are in `notes/specs/`.

## Boundaries

- The `.luuna/roots/human/` guard protects Claude Code's Edit and Write tools when `lu intent setup claude` is installed. It is a host hook, not a sandbox; Luuna's runtime remains the authority for managed sessions.
- `lu intent init` creates only the intent store. Tickets, memory and prompts have their own `init`.
- An upstream `.roots/` store is not moved by `init`.

## Checks

From the repository root:

```sh
cargo fmt --all -- --check
cargo clippy -p luuna-intent -p luuna-intent-cli --all-targets -- -D warnings
cargo test -p luuna-intent -p luuna-intent-cli
```

The `compat` and `behavior_fixtures` tests compare against fixtures captured on Windows and run only there; elsewhere they compile to zero tests.
