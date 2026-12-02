# Upstream provenance

Luuna Roots derives from [jayminwest/roots](https://github.com/jayminwest/roots), cloned at commit `9a7906b` from its `main` branch. The complete upstream Git history came into the Luuna repository with Roots' own history when Roots was imported into `roots/`.

The original project and its concepts were created by Jaymin West. Its MIT license and copyright notice remain in `LICENSE`. Luuna-specific changes add suite naming, the `.luuna/roots/` store, Luuna Missions and Atlas paths, and package/CLI branding. This fork should not imply that the upstream author endorses Luuna.

Upstream data formats and conventions are still recognizable. Changes that break existing `.roots/` projects require an explicit migration and compatibility notice before release.

The upstream repository's `.seeds/` tracker and `.mulch/` expertise data were removed from the fork's working tree because they describe upstream work, not Luuna's roadmap. They remain in the preserved Git history.

## Renamed to Intent (ADR 0080)

On 2026-12-01 the fork's two crates moved from `roots/crates/roots-core` and `roots/crates/roots-cli` to `crates/luuna-intent` and `crates/luuna-intent-cli` in the root Cargo workspace, and its commands became `lu intent <verb>`. The `luuna-roots` and `lrt` executables, Roots' own lock file, toolchain pin, release scripts and repository files (`CODEOWNERS`, `CLAUDE.md`, `AGENTS.md`, `CONTRIBUTING.md`, `RUNBOOK.md`, `SECURITY.md`, `CHANGELOG.md`) were removed; they remain in the Git history. The `.luuna/roots/` store format and the `ROOTS_*` and `LUUNA_ROOTS_*` variables are unchanged.
