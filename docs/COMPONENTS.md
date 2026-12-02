# Luuna components

Missions (tickets and plans), Atlas (expert memory) and Beacon (prompts) are native Rust libraries in this repository. They are the engine behind `lu tickets`, `lu memory` and `lu prompts`: the runtime calls them in process through `crates/luuna-components`, and the terminal client calls them in process for the component verbs ([ADR 0076](decisions/0076-one-lu-command-map.md), [ADR 0077](decisions/0077-store-commits-and-full-lu-reach.md)). Nothing outside this repository is needed to run them: no Bun, Go or sibling checkout.

| Component | `lu` group | Crate | Origin | Data |
| --- | --- | --- | --- | --- |
| Missions | `lu tickets` | [`crates/luuna-missions`](../crates/luuna-missions) | Seeds 0.6.0 (MIT) | `.luuna/missions/` |
| Atlas | `lu memory` | [`crates/luuna-atlas`](../crates/luuna-atlas) | Mulch 0.11.0 (MIT), port of luuna-atlas (its generated text names `lu` verbs, ADR 0078) | `.luuna/atlas/` |
| Beacon | `lu prompts` | [`crates/luuna-beacon`](../crates/luuna-beacon) | Canopy 0.2.6 (MIT) | `.luuna/beacon/` |

## The old names

`lu missions|atlas|beacon`, the short aliases and the program names `luuna-missions`, `luuna-atlas`, `luuna-beacon` and `lbc` were removed in [ADR 0078](decisions/0078-retire-old-component-names.md); each prints the group that replaced it. Every component job has a verb, including the agent hooks (`lu tickets guard`, `lu tickets prime --compact`, `lu memory hook`, `lu memory prime`). Hooks and CLAUDE.md or AGENTS.md sections written before that change are replaced by running `lu tickets setup claude`, `lu memory setup claude` and `lu tickets|memory|prompts onboard` again. Since [ADR 0086](decisions/0086-one-agent-context-and-section.md) both setups install the one `lu prime` session-start hook beside `lu tickets guard` and `lu memory hook`, replacing `lu tickets prime --compact` and `lu memory prime`, and the three `onboard` verbs write one Luuna section.

## Parity references

The archived `luuna-ai/luuna-missions`, `luuna-atlas` and `luuna-beacon` repositories are used only by the ignored parity tests, which compare a port with its original (`LUUNA_ATLAS_REFERENCE`, `LUUNA_BEACON_REFERENCE`, `LUUNA_MISSIONS_REFERENCE`; see each crate's `tests/`). A local clone is needed only to run those tests. Upstream license notices and provenance stay with each crate and in [THIRD-PARTY-NOTICES.md](../THIRD-PARTY-NOTICES.md). The submodules and the Bun layout that used to live under `components/` were removed in [ADR 0066](decisions/0066-components-only-native.md).

## Developer helpers

`npm run components:setup` builds the terminal binary and checks each group answers `--help`. `npm run components:run -- missions -- ready` runs `lu tickets ready` from your current directory. `npm run test:components` runs real isolated ticket, knowledge and prompt operations. These helpers grant no Luuna approval.
