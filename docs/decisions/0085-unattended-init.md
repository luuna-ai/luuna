# ADR 0085: `lu init --yes` sets up a project without questions or a terminal

Date: 2026-12-01. Status: accepted (owner's request in the project thread: agents and scripts must be able to set up a repository). Amends [ADR 0050](0050-first-run-terminal-setup.md) ("the setup applies to an interactive terminal") and the rule of [ADR 0029](0029-rust-terminal-workbench.md) and [ADR 0037](0037-single-rust-terminal-client.md) that the setup guide needs a terminal. The runtime's authority, the catalog and every product rule are unchanged. Amended by [ADR 0088](0088-lu-explore.md) (2026-12-01): an opt-in Explore step after Manifest, so the step headings read Step n of 9, the answer flag --explore, and an exploration field added to the --json object. Decisions 3 and 6 otherwise stand: init --yes accepts no exploration proposal, opens no ticket and records no memory, and ticket stays null.

## Context

`lu init` worked only in a full-screen terminal. The command line refused it without one ("init is a guided setup and needs a terminal"), the private setup before it (service token, data folder, Luuna's own Pi install and update, provider key) ran only when both standard input and output were terminals, and every decision in the guide (`crates/luuna-tui/src/prime.rs`) was a question the workbench answered. An agent or a script could not set up a repository except by running the guide's steps as separate commands, which skip the private setup and the agent onboarding. The guide's Agents step also never offered Codex, although Atlas has a Codex integration (`lu memory setup codex`).

Options considered:

- **A separate non-interactive command.** Rejected: two flows would drift. The guide's flow stays the one source of steps.
- **Answer from a file.** Rejected for now: the questions are few and flags are what agents and scripts already pass.
- **The guide with an answer source.** Chosen: the same flow, where each decision point either asks or takes its answer from flags.

## Decision

1. **The switch.** `lu init --yes` runs the guide without questions. Each decision point takes its answer from the flags below and logs the same "✔ question · answer" line the interactive guide logs. The interactive guide, its questions, their order, labels and defaults are unchanged, apart from points 7 and 8.

2. **Flags.** `--path` and `--project` keep their meaning in both modes. The answer flags:

   | Flag | Meaning | Without it (the safe default) |
   | --- | --- | --- |
   | `--name <text>` | project name of a new registration | the folder name |
   | `--repository-id <id>` | repository id of a new registration | the folder name as an id |
   | `--check '<command>'` (repeatable) | add a required check to the discovered manifest; words split on whitespace, as the interactive "Add a required check" splits them; a command that is already a required check is not added twice | none added |
   | `--confirm-manifest` | confirm the discovered manifest | left unconfirmed |
   | `--baseline run\|skip` | run the baseline | skipped |
   | `--suite enable\|skip` | enable Missions, Atlas and Beacon | skipped |
   | `--agents claude,codex\|claude\|codex\|none` | onboard agents: repo-local stores and instruction sections, plus Claude Code's hooks for `claude` and the Codex integration for `codex` | none; the Agents step is skipped |
   | `--ticket skip` | the only accepted value | skipped |

   The task brief named the project name flag `--project <name>`; it is `--name`, because `--project` already means "continue this registered project" in `init` and in every other command. `--name` and `--repository-id` with `--project`, `--check` without `--confirm-manifest`, an unknown value, an empty name or command, an invalid id and a positional argument are usage errors (exit 2). An answer flag without `--yes` is a usage error too, so a typo never opens a guide that silently ignores it.

3. **What runs unasked.** Without answer flags `init --yes` registers the checkout (the `--path` folder, else the current Git checkout; it never browses for one) and runs the read-only discovery. Nothing that runs checks or writes outside `.luuna/` happens unless a flag asks for it: no manifest is confirmed, no baseline runs, the suite stays off, no instructions file or hook is written, and no ticket or memory is created. It never stashes: a checkout with changes outside `.luuna/` skips its baseline with a problem naming `lu repos tidy --stash` and `lu baseline <project> <repository>`. It never retries and never opens a ticket or records a memory (use `create-ticket` and `lu memory`).

4. **Reruns converge.** A checkout that is already registered is continued (a `--name` or `--repository-id` given then is reported as not applied). A manifest that is already confirmed is kept, and `--check` or `--confirm-manifest` given then is reported as not applied, without making the run fail. Onboarding sections are marked, so writing them again updates them in place.

5. **Refusals and exit codes.** The runtime still decides every step. A refused step that can be skipped (discovery, confirmation, baseline, component status and activation) is skipped and recorded as a problem; one that cannot (inspecting the `--project`, registration) stops the run, as does a missing folder. Exit codes: 0 when every requested step was carried out (a baseline that ran and recorded failing evidence was carried out: its status is in the output); 1 when any problem was recorded, the run stopped or the runtime did not answer; 2 for usage; 130 when interrupted. Nothing is undone in any case.

6. **Output.** Plain text on standard output: the step headings (`Step n of 8: <name>`), the guide's lines without color or style markers (terminal control sequences in runtime text are removed), previews indented, and the closing summary with its next commands. With `--json` the same text goes to standard error and standard output carries exactly one object: `{"guide":"init","code":…,"project":…,"ticket":null,"steps":[{"step":"Runtime","state":"done"},…],"done":[…],"problems":[…]}`.

7. **Private setup.** `lu init --yes` runs the private setup without a terminal. `lu init --help` never runs it, in either mode, as ADR 0069 requires of help (an interactive `lu init --help` used to). The flags of `--yes` are checked first, so a usage error installs and saves nothing. Token, data folder and Luuna's own Pi install or update work as before. Only the hidden provider-key prompt is skipped: when no provider key is set in the environment, the keychain or Luuna's settings, setup says so and names `lu auth set OPENROUTER_API_KEY`, and continues. The runtime's diagnostics treat a missing provider key as a warning, and model runs fail until one is set.

8. **Codex in both modes.** The interactive Agents checklist gains a last option, "Set up Codex" (unchecked), whenever Atlas is available; it runs `lu memory setup codex` in the checkout, which adds the Luuna section to AGENTS.md and a `lu prime` session hook to `.codex/config.toml` ([ADR 0086](0086-one-agent-context-and-section.md)). It is last so the earlier options keep their places. Under `--agents codex` without `claude`, a checkout that has none of CLAUDE.md, .claude/CLAUDE.md or AGENTS.md first gets an empty AGENTS.md, so the Luuna section that Missions, Atlas and Beacon write (to the files rule R86 picks, CLAUDE.md when none exists and no `.codex` or `.pi` folder does) lands where Codex reads it. Only Atlas has a Codex integration; Missions and Beacon have none to install.

9. **Luuna's own files never block the guide's baseline.** The guide's check for uncommitted changes before a baseline leaves out `.luuna/` (`git status -- . ':(exclude,top).luuna'`), as the runtime counts them since ADR 0079. This also changes the interactive guide: a checkout whose only changes are in `.luuna/` is no longer offered a stash.

## Consequences and limits

An agent can set up a repository in one command, for example `lu init --yes --confirm-manifest --baseline run --suite enable --agents codex`, and rerun it safely. Known limits: unattended mode registers one repository (a project of several is registered with `register --repository`, then continued with `init --yes --project`); `--check` adds checks only to a project with one repository and does not support shell quoting inside the command; manifest edits beyond added required checks need `discover` and `confirm` with a file; `--agents` onboards every repository of the project, where the interactive checklist preselects the first; `--agents codex` alone may create an AGENTS.md the developer did not name; and without a provider key setup succeeds but model runs fail until one is set.

## Evidence

`crates/luuna-tui/tests/init_unattended.rs`, against a mock runtime and synthetic fixtures only:

- `answers_parse_and_refuse_bad_flags`: defaults, a full set of answers, and each usage error named above; `--yes=false` is not unattended, and unparsable arguments (an unknown option, a flag without its value) are a usage error with or without `--yes`.
- `unattended_defaults_register_and_discover_and_change_nothing_else`: only registration and discovery change anything; no component runs; no question is asked.
- `unattended_answers_run_each_requested_step`: the registration name, the confirmed manifest with the added check beside the discovered one (and a duplicate not added), one baseline, the suite, and the exact component runs including `atlas setup codex`; no memory or ticket.
- `a_refused_skippable_step_is_skipped_and_exits_one` and `a_refused_registration_stops_with_code_one`: no retry, later steps still run after a skippable refusal, a registration refusal or a missing folder stops the run with code 1.
- `codex_alone_writes_agents_md_and_the_codex_hook`: with the real component runner, AGENTS.md holds the one Luuna section and none of the old per-component sections, and `.codex/config.toml` the `lu prime` hook (ADR 0086); no CLAUDE.md or `.claude/`.
- `the_interactive_agents_step_offers_codex_last`: the fifth checklist option, unchecked, runs only `atlas setup codex`.
- Binary tests with an isolated home, settings folder and keychain, no terminal and a mock runtime: `init --yes` runs the private setup, skips only the provider-key prompt with its message and prints plain text; `--json` prints one object; usage errors exit 2 before any setup; `a_parse_error_under_yes_in_a_terminal_exits_two_before_any_setup` runs `init --yes --check` and `init --yes --unknown` in a real PTY, where they exit 2 without saving settings, asking for a provider key or reaching the runtime (before this fix a parse failure looked interactive, so the private setup ran first).

The frozen interactive tests (`guide_flow.rs`, `guide.rs`, `guide_pty.rs`, `cli.rs`, `setup.rs`) are unchanged. Not established here: a real Pi install or update without a terminal, a real provider, and the interactive terminal audit.
