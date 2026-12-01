# ADR 0078: Retire the old component command names

Date: 2026-12-01. Status: accepted (owner's request in the project thread). Amends [ADR 0076](0076-one-lu-command-map.md) decision 6 and the component names of [ADR 0053](0053-native-component-runtime.md).

## Context

After [ADR 0077](0077-store-commits-and-full-lu-reach.md) every Missions, Atlas and Beacon job is reachable as `lu tickets`, `lu memory` or `lu prompts`. The owner asked whether the old component commands can now be deleted. ADR 0076 kept them hidden: `lu missions|atlas|beacon …`, the program names `luuna-missions`, `luuna-atlas`, `luuna-beacon`, and the short aliases `lms`, `lm`, `seeds`, `lat`, `la`, `mulch`, `lbc`, `lb`, `canopy`, all as links to the one executable.

Some of these names are written into files that outlive any release, and agents read them:

- `lu tickets setup claude` installs Claude Code hooks that run `luuna-missions guard` and `luuna-missions prime --compact`. `lu memory setup claude` installs `luuna-atlas hook` and `luuna-atlas prime`. These are already in developers' `.claude/settings.json` files.
- The onboarding sections the components write into CLAUDE.md and AGENTS.md, their prime output and their hook refusals tell agents to run `luuna-missions …` and `luuna-atlas …`. Beacon's tell them to run `lbc …`.
- Atlas must remain an exact port of luuna-atlas, so its text cannot be reworded.

Nothing generated names `lu missions|atlas|beacon` or the other short aliases.

## Decision

1. **Removed.** `lu missions|atlas|beacon …` (also `luuna …`) and the aliases `lms`, `lm`, `seeds`, `lat`, `la`, `mulch`, `lb` and `canopy`, as program names and as first words. Each now prints which group replaced it (`` `atlas` was removed: its commands are now `lu memory <verb>` ``) and exits 2, running nothing. Homebrew no longer installs the short links, and the Windows installer no longer writes `lat.cmd` or `lms.cmd` and removes them when it runs again.
2. **Kept, hidden.** `luuna-missions`, `luuna-atlas`, `luuna-beacon` and `lbc`, as installed links and as the first word after the executable (`lu luuna-missions …`, which the Windows `.cmd` launchers use because they cannot link). They run the component unchanged, before any runtime setting is loaded, as before. They are the only way to reach the component commands that have no verb: Missions `create` and `list` with all their flags, `upgrade`, `completions`, `migrate-from-beads`, and the hook handlers `guard` and `hook`.
3. **The crates stay.** `crates/luuna-missions`, `luuna-atlas`, `luuna-beacon` and `luuna-components` are what `lu tickets`, `lu memory`, `lu prompts` and the runtime run. Removing a name removes no code path.

Removing the four remaining names would need the components' generated text and hooks rewritten to `lu …` verbs, which changes Atlas's output (breaking its exact port), plus a migration for hooks and CLAUDE.md sections already installed. The owner chose not to do that now.

## Consequences

`lu --help` already showed none of these names; now the old group words fail with a pointer instead of silently working. Anything a developer scripted with `lu atlas …` or `lat …` must move to `lu memory …` (or `luuna-atlas …`).

## Evidence

- `crates/luuna-tui/tests/native_components.rs`: `luuna-missions|atlas|beacon init` work outside a checkout without private settings. An installed `luuna-atlas` link keeps piped input. Each removed name prints its replacement group, exits 2 and creates nothing.
- `crates/luuna-tui/tests/command_map.rs`: the kept names answer `--help` and are not advertised. The old-name comparisons now use `luuna-missions`, `luuna-atlas` and `luuna-beacon`.
- `packaging/homebrew-luuna/scripts/test-packaging.mjs`: the formula installs and the doctor checks `lu`, `luuna`, `luuna-runtime`, `luuna-missions`, `luuna-atlas`, `luuna-beacon` and `lbc`, and installs none of the removed aliases.
- `npm run components:verify` and `npm run test:components` run the components through the kept names.
