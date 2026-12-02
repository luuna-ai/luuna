# ADR 0081: Discovery proposes required checks from package scripts and just/make recipes

Date: 2026-12-01. Status: accepted. The owner reported that discovery proposed too few or the wrong required checks: none on a pnpm monorepo, a Python command for a JS/TS repository, and nothing useful on a notes vault checked by a justfile recipe. This record extends [ADR 0006](0006-repository-import.md) (points 4 and 9) and [ADR 0019](0019-stack-profiles-and-scaffolding.md) (points 1 and 3), and notes [ADR 0022](0022-testing-setup-prerequisite.md).

## Context

1. **A pnpm monorepo got no required check.** The repository has `package.json` scripts `typecheck`, `build` and `check:product-content`, a `pnpm-workspace.yaml` and a `pyproject.toml`, and no `scripts.test`. Runtime discovery (`crates/luuna-discovery`) made only `scripts.test` required, so it proposed 0 required checks. `pnpm run typecheck` and `pnpm run build` were optional, and `check:product-content` was not proposed, because `check` and `check:*` were never read.
2. **The init guide suggested `python3 -m unittest -v` for it.** The `lu init` guide's test-command step takes its suggestions from `crates/luuna-tui/src/detect.rs`. That code read only `scripts.test`, and it added the standard-library Python fallback whenever a `pyproject.toml` had no pytest configuration, even when the repository was primarily JS/TS.
3. **A notes vault whose only check is `just vault-check` got nothing useful.** Runtime discovery never read a `justfile` or `Makefile`, so the vault got the profile `unrecognized` and the `stack` and `checks` questions. The guide recognised only a recipe named exactly `test`.

## Decision

Discovery stays read-only, as ADR 0006 point 4 requires. It reads bounded (1 MiB), top-level, regular files, refuses symlinks, and never runs what it reads. The developer confirms every recipe, and the executor runs a confirmed recipe under the existing policy.

1. **package.json scripts.** Runtime discovery proposes scripts in this order: `test`, `typecheck`, `check`, `check:*`, `lint`, `build`.
   - A script is usable when its body is not empty and is not npm's placeholder test.
   - A `check:*` name is used only when it has a non-empty suffix, is at most 56 bytes, and contains only ASCII alphanumerics, `:`, `-`, `_` and `.`. Such names are sorted, and at most 8 are proposed.
   - The id of a `check:*` recipe is `<manager>-<name>` with `:` replaced by `-` (for example `pnpm-check-product-content`). Its arguments are `run <name>` and its capabilities `node`, the manager and `check`.
   - Two names can share that id, such as `check:a-b` and `check:a:b`. In name order, a later one takes the first free suffix `-2`, `-3` and so on, so no qualifying script is dropped. The suffix is one digit, so the id stays within 64 bytes.
   - The `test`, `typecheck`, `lint` and `build` recipes keep their earlier ids, arguments, 900-second timeout and capabilities.
   - A usable `scripts.test` stays the only required node recipe, with confidence `observed`. Without one, the first present of `typecheck`, `check`, the first `check:*`, `lint` and `build` becomes required with confidence `inferred`. The `node-tests` question names it and says that it proves that step, not that tests run. The other scripts stay optional and `observed`.
2. **The script runner.** A declared `packageManager` still wins, then the lockfile (bun, pnpm, yarn, npm), with the existing conflict and ambiguity questions. New: with neither, an existing `pnpm-workspace.yaml` selects `pnpm`, and the `node-lockfile` question says so. The file is always recorded as evidence `<id>:pnpm-workspace.yaml`.
3. **Task-runner recipes.** Runtime discovery (`task_runners.rs`) reads only the file the runner itself would read. It does not follow `include`, `import` or `mod`.
   - For make, that is the first of `GNUmakefile`, `makefile` and `Makefile` that the directory lists, whatever that entry is. Discovery matches the exact names the directory lists, so a case-insensitive file system cannot match the wrong file.
   - For just, it is the one entry named `justfile` or `.justfile` in any letter case, when that entry is `justfile`, `Justfile` or `.justfile`. just refuses a directory with several, so several give no file.
   - When that file is a symlink, is not a regular file or is over the limit, no recipe is proposed for its runner. A file behind it would be evidence for a command that never reads it.
   - Qualifying names, in rank order: `test`, `check`, `verify`, a name ending in `-check` or starting with `check-`, and `lint`. A name is 1-48 bytes of ASCII alphanumerics, `-`, `_` and `.`, starting with an alphanumeric. This leaves out just's private `_x` recipes and make's special `.X` targets.
   - A just header is a line that is not indented, a comment or an attribute, whose first `:` after the name is not followed by `=`. This leaves out `alias`, `set`, `export` and other assignments.
   - A make target is a word before the first `:` of a line that is not indented or a comment. The line must not be an assignment (`:=`, `::=`, `:::=`, or a `=` before the colon), a pattern rule (`%`), a computed target (`$`, `(`) or a target-specific variable (`=` before the first `;`).
   - Per file, names are deduplicated, sorted by rank and then line, and at most 8 are proposed. Each becomes `make <name>` or `just <name>` with id `make-<name>` or `just-<name>`, a 1800-second timeout, capabilities `[make|just, test|lint|check]`, confidence `observed`, and evidence `<id>:<file>#<name>`. That evidence form keeps the uncommitted-evidence rule of ADR 0006 point 9 working.
   - A file that contributes a recipe adds the profile `make` or `just`. A notes vault no longer gets `unrecognized` or the `stack` question.
   - When no stack recipe is required, the recipe with the lowest rank becomes required (make before just, then the earlier line). It stays `observed` when its name is `test` and becomes `inferred` otherwise, and a `task-recipe` question names it.
4. **The Python fallback.** When a package.json script already supplies the required check, the `<python> -m unittest -v` fallback is proposed as optional, and the `python-tests` question says so. pytest, configured or declared, is unchanged. A `package.json` without scripts keeps `unittest` required.
5. **The host probe.** `just --version` and `make --version` join the version probes of ADR 0019 point 1, and the capabilities `just` and `make` resolve to those tools. A missing one raises a `missing-tool` question with an install hint.
6. **The init guide.** `detect.rs` follows the same rules. Its suggestion order is `test`, `typecheck`, `check`, `check:*`, `lint`, `build` (as `<manager> test` or `<manager> run <name>`), then the other ecosystems, then the Makefile targets and the justfile recipes. The manager comes from `packageManager`, the lockfile, `pnpm-workspace.yaml`, then npm. The unittest fallback is offered only when package.json offered nothing. `crates/luuna-tui/src/prime.rs` is unchanged, because it already asks `detect::test_commands`.

## Consequences

- **A promoted non-test recipe proves that recipe, not a testing setup.** The executor passes an exit-0 recipe whose output names no recognised test runner. ADR 0022's testing-prerequisite offer therefore does not appear for a repository whose required check is, say, `pnpm run typecheck` or `just vault-check`. The recipe is `inferred`, and its question says that it proves that step, not that tests run, and that Luuna does not create a testing-prerequisite task. The developer confirms it or adds a test command. docs/08-validation.md is unchanged: a script name alone still does not show that tests run.
- **The executor refuses a missing `just` or `make`.** The executor's own capability table does not list them, so it treats the capabilities as tags. It still cannot resolve an absent executable, so a confirmed recipe on a host without the tool is recorded blocked, never passed. Discovery's annotation predicts this.
- **The rules exist twice.** `luuna-tui` does not depend on `luuna-discovery`, and adding the dependency would change `Cargo.lock`. The init guide therefore keeps a copy of the script and recipe rules. Mirrored fixtures in both test sets pin them.
- **Imports and includes are not followed.** A recipe defined only in an imported justfile or included Makefile is not proposed. Line-based parsing is a heuristic. Only qualifying names are proposed, and the developer confirms each one.
- **Profiles `just` and `make` now appear** for repositories with qualifying recipes. Nothing enumerates profiles.
- **A mixed JS and Python repository no longer has a required `unittest`** when its scripts supply a required check. The developer can make it required.
- **On macOS without the command line tools, `make --version` may prompt to install them**, as `git --version` already does.

## Evidence

- `crates/luuna-discovery/tests/recipes.rs`:
  - `pnpm_monorepo_without_a_test_script_requires_its_typecheck`
  - `a_test_script_stays_the_only_required_node_check`
  - `without_a_test_script_the_first_of_typecheck_check_lint_build_is_required`
  - `unsafe_or_excess_check_script_names_are_not_proposed`
  - `the_script_runner_follows_the_declared_manager_or_lockfile`
  - `a_notes_vault_with_only_a_just_recipe_requires_it`
  - `makefile_targets_named_like_checks_are_proposed_and_test_is_required`
  - `task_recipes_stay_optional_when_a_stack_check_is_required`
  - `a_required_node_script_makes_the_unittest_fallback_optional`
  - `task_recipe_annotation_follows_the_host_probe`
  - `linked_task_runner_files_are_not_read`
  - `check_scripts_whose_ids_would_collide_are_all_proposed`
  - `recipes_come_only_from_the_file_the_runner_reads`
  - `a_linked_runner_file_hides_the_files_behind_it`

  Script and recipe bodies touch a marker file, and the marker never appears.
- `crates/luuna-discovery/src/task_runners.rs` unit tests: `just_headers_are_recipes_and_assignments_are_not`, `make_targets_skip_assignments_patterns_and_special_targets`, `only_check_like_names_are_ranked` and `the_file_is_the_one_the_runner_reads`.
- `crates/luuna-tui/src/detect.rs` unit tests: `a_pnpm_monorepo_offers_its_scripts_and_no_python_fallback`, `every_check_script_follows_the_lockfile_manager`, `just_and_make_recipes_named_like_checks_are_offered`, `configured_pytest_is_still_offered_beside_node_scripts` and `only_the_file_the_runner_reads_is_offered`.
- The existing discovery, scaffold, project, multi-repository and guide tests pass unchanged.
