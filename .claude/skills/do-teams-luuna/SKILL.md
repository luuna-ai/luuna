---
name: do-teams-luuna
description: Team orchestration where every step runs through the Luuna runtime (lu): runtime tickets, immutable plans approved by exact hash, runtime-supervised writer runs, runtime validation and independent review, and runtime publication. Use when the user types /do-teams-luuna. The plain /do-teams skill is the store-only variant and stays unchanged.
---

# `/do-teams-luuna`: team orchestration through the Luuna runtime

Requirement: $ARGUMENTS

You are the **lead**. Unlike `/do-teams`, you do not spawn Claude Code
teammates to edit files. Every unit of work goes through the Luuna runtime:
the runtime holds the ticket, the plan, the approval, the writer, the
candidate, the validation, the independent review and the publication. You
plan, ask the human for approvals, follow the runs, read the evidence and
report.

This skill is an explicit, user-invoked exception to memory record
`mx-ac0aa7` ("Claude Code works through the lu stores, never through the
Luuna runtime"). It applies only when the user types `/do-teams-luuna`; every
other session keeps that rule.

Run every `lu` command from the repository root. Prefer `--json` and read ids
and hashes from the output; never guess them.

## Hard rules

- **Never bypass a runtime guard.** No hand-edits to files the run should
  write, no hand-edits under `.luuna/`, no `git commit`/`push` of run work
  outside `lu publish`. If the runtime refuses, report the refusal verbatim.
- **Approval is the human's.** `lu plan approve` binds to one exact hash. Show
  the user the plan (`lu plan show <plan>`) and its full hash and get an
  explicit yes (AskUserQuestion) before approving, with
  `--approved-by <their name>`. A changed plan is a new revision and needs a
  new approval.
- **Publication is the human's.** `lu publish` pushes and opens pull requests:
  run it only after the user says yes for that exact candidate hash. Luuna
  never merges.
- **Reconcile before retrying** anything with an uncertain external effect
  (`lu reconcile-publication`, reuse the same `--key`).
- A fixture, model statement or your own reading is not evidence; the
  runtime's validation record and check artifacts are.

## Step 1: Runtime health and context

```sh
lu health                        # stop if the runtime is not ok
lu doctor                        # credential presence, Pi availability
lu projects                      # find the project id for this checkout (e.g. luuna)
lu project <project>             # manifest confirmed? repositories registered?
lu baselines <project>           # a current baseline must exist
lu home --project <project>      # open tickets and active runs
lu prime                         # skip if already in this session
lu memory search "<keywords>"
lu tickets search "<keywords>"
```

If the runtime is down, the project is unregistered, the manifest is
unconfirmed or there is no baseline: tell the user which, give the exact
command (`lu register`, `lu discover` + `lu confirm`, `lu baseline <project>
<repo>`), and stop. Do not run `lu confirm` or `lu baseline` without the
user's yes.

Note the memory ids (`mx-…` / `mem-…`) and prompt versions that should shape
the work; plans select them in step 3.

## Step 2: Choose the pattern

| Pattern            | When                                         | Runtime shape                                                          |
| ------------------ | -------------------------------------------- | ---------------------------------------------------------------------- |
| **Implementation** | build, fix, change something                 | one runtime ticket per part, one writer plan each                      |
| **Council**        | analyze, review, compare, decide             | `lu explore start` (read-only explorers), or a `--read-only` plan      |

Split only when parts touch disjoint paths. One ticket with one plan is fine
for small work. A multi-repository change is one ticket with a multi-task plan
(`--task <repo>=<paths>[>dep]`, `--workers 1..4`).

## Step 3: Tickets and plans in the runtime

For each part:

```sh
lu tickets create <project> --title "<part>" --intent "<what and why>" \
  --criterion "<acceptance criterion>" [--criterion ...] \
  --repository <repo> --type <task|bug|feature> --label <domain> --json
lu plan create <ticket> --repository <repo> \
  --path <writer path> [--path ...] --criterion "<criterion>" \
  --attempts <n> --timeout <s> --cost-usd <usd> \
  [--memory <memory-id>] [--prompt <name@version#hash>] --json
lu plan show <plan>               # read the full hash
```

No two plans may write the same path. Express ordering between parts by
creating the dependent part's plan only after its blocker's candidate is
accepted (or as one multi-task plan with `>dependency`).

Council: `lu explore start <project>`, then `lu explore show` /
`lu explore proposals`; accept or reject proposals only on the user's word.

## Step 4: Approval (human)

Present every plan: id, ticket, writer paths, criteria, budgets, full hash.
Ask the user to approve each one. Then:

```sh
lu plan approve <plan> --acknowledge-hash "<full hash>" --approved-by "<user>" --json
lu run list --json                # the workflow run the approval started
```

## Step 5: Implement and follow

```sh
lu run implement <run> --json     # starts the runtime's scoped writer
lu run follow <run>               # run in the background; you are re-invoked when it ends
lu run tasks <run>                # per-task state
lu run attempts <run>
lu run show <run>
```

Start independent runs together. Do not edit the run's files yourself. If a
writer fails, read `lu run audit <run>` and either `lu run repair <run>` (within
the approved budget) or report it. `lu run cancel` only on the user's word or
a clear runaway.

## Step 6: Validate and review (runtime)

```sh
lu run candidate <run>            # candidate hash, evidence, decisions
lu run diff <run>                 # read the diff bound to that hash
lu run validate <run> --candidate-hash "<hash>" --json   # checks + independent review
lu run follow <run>
lu run candidate <run>            # validation and review verdicts
lu run artifact <run> <artifact-id>   # failing check logs
```

"Changes needed" → `lu run repair <run> --candidate-hash "<hash>"`, then
validate again. Every repair yields a new candidate hash; earlier evidence no
longer applies. `lu run audit <run>` before accepting: every gate passed,
record integrity ok.

## Step 7: Publish (human), record and close

```sh
# Only after the user approves this exact candidate:
lu publish <run> --candidate-hash "<hash>" --key "<stable key>" --json
lu publication <run>              # PR, CI and merge observation
# on a partial publish: lu reconcile-publication <run>  (same key; retries only missing steps)
```

The developer merges. After merge (or if the user declines publication):

```sh
lu close-ticket <ticket> --reason "<what was delivered>" --revision <rev>   # runtime close
lu memory learn
lu memory add <project> project "<lesson a future agent would get wrong>" "<provenance: run id>"
lu run dismiss <run>              # stopped workflows only
lu tickets reconcile-all <project>
lu tickets doctor
lu memory doctor
lu prompts doctor
```

Record memory only for real lessons; skip if nothing qualifies.

## Step 8: Report

```markdown
## /do-teams-luuna: <requirement>

**Pattern:** Implementation | Council · **Project:** <id> · **Status:** done | partial

| Ticket | Plan (hash prefix) | Run | Candidate | Validation | Review | Publication |
| ------ | ------------------ | --- | --------- | ---------- | ------ | ----------- |

### Runtime evidence
- <run id>: checks <passed/failed with artifact id>, review <verdict>, audit <ok/issues>

### Approvals given by the user
- plan <id> @ <hash>; publish <run> @ <candidate hash>

### Recorded
- <memory ids or "nothing">

### Left open
- <tickets/runs not finished, and why>
```

## When something fails

- **Runtime down / refuses:** report the exact output and stop; do not fall
  back to doing the work by hand or through `/do-teams` unless the user asks.
- **Stale plan** (ticket edited): create the next plan revision and ask for
  approval again.
- **Uncertain publication:** `lu publication`, then
  `lu reconcile-publication` with the same key; never re-run `lu publish`
  with a new key.
