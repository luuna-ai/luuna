# Luuna components

Missions (tickets and plans), Atlas (expert memory) and Beacon (prompts) are native Rust libraries in this repository. They are the engine behind `lu tickets`, `lu memory` and `lu prompts`: the runtime calls them in process through `crates/luuna-components`, and the terminal client calls them in process for the component verbs ([ADR 0076](decisions/0076-one-lu-command-map.md), [ADR 0077](decisions/0077-store-commits-and-full-lu-reach.md)). Nothing outside this repository is needed to run them: no Bun, Go or sibling checkout.

| Component | `lu` group | Crate | Origin | Data |
| --- | --- | --- | --- | --- |
| Missions | `lu tickets` | [`crates/luuna-missions`](../crates/luuna-missions) | Seeds 0.6.0 (MIT) | `.luuna/missions/` |
| Atlas | `lu memory` | [`crates/luuna-atlas`](../crates/luuna-atlas) | Mulch 0.11.0 (MIT), port of luuna-atlas (its generated text names `lu` verbs, ADR 0078) | `.luuna/atlas/` |
| Beacon | `lu prompts` | [`crates/luuna-beacon`](../crates/luuna-beacon) | Canopy 0.2.6 (MIT) | `.luuna/beacon/` |
| Intent | `lu intent` | [`crates/luuna-intent`](../crates/luuna-intent), [`crates/luuna-intent-cli`](../crates/luuna-intent-cli) | Roots at 9a7906b (MIT), imported with history ([ADR 0080](decisions/0080-intent-is-part-of-lu.md)) | `.luuna/roots/` |

Intent is why the project exists and where the developer wants it to go. The runtime reads it and decides proposals through `/api/v1/projects/{id}/intent` (the desktop Intent panel and `lu intent show|proposals|questions|sprouts|accept|reject|reject-sprout`); every other `lu intent` verb runs the Intent commands in process on the current folder's `.luuna/roots/`, including the interactive `plant`, `think`, `flow` and `tend`. `lu init` creates its store and installs its hooks with the others.

## The old names

`lu missions|atlas|beacon`, the short aliases and the program names `luuna-missions`, `luuna-atlas`, `luuna-beacon` and `lbc` were removed in [ADR 0078](decisions/0078-retire-old-component-names.md); each prints the group that replaced it. The Roots programs `luuna-roots` and `lrt` were removed in [ADR 0080](decisions/0080-intent-is-part-of-lu.md); their hooks are replaced by running `lu intent setup claude` again. Every component job has a verb, including the agent hooks (`lu tickets guard`, `lu tickets prime --compact`, `lu memory hook`, `lu memory prime`). Hooks and CLAUDE.md or AGENTS.md sections written before that change are replaced by running `lu tickets setup claude`, `lu memory setup claude` and `lu tickets|memory|prompts onboard` again. Since [ADR 0086](decisions/0086-one-agent-context-and-section.md) both setups install the one `lu prime` session-start hook beside `lu tickets guard` and `lu memory hook`, replacing `lu tickets prime --compact` and `lu memory prime`, and the three `onboard` verbs write one Luuna section.

## Parity references

The archived `luuna-ai/luuna-missions`, `luuna-atlas` and `luuna-beacon` repositories are used only by the ignored parity tests, which compare a port with its original (`LUUNA_ATLAS_REFERENCE`, `LUUNA_BEACON_REFERENCE`, `LUUNA_MISSIONS_REFERENCE`; see each crate's `tests/`). A local clone is needed only to run those tests. Upstream license notices and provenance stay with each crate and in [THIRD-PARTY-NOTICES.md](../THIRD-PARTY-NOTICES.md). The submodules and the Bun layout that used to live under `components/` were removed in [ADR 0066](decisions/0066-components-only-native.md).

## Developer helpers

`npm run components:setup` builds the terminal binary and checks each group answers `--help`. `npm run components:run -- missions -- ready` runs `lu tickets ready` from your current directory. `npm run test:components` runs real isolated ticket, knowledge and prompt operations. These helpers grant no Luuna approval.
