---
name: do-teams
description: Run one requirement as a Claude Code agent team on the Luuna (lu) stack. The lead plans it as lu tickets, spawns lu-build, lu-scout and lu-review teammates that each own separate files, then verifies, records what was learned and closes out. Use for work that splits into independent parts across domains, for parallel check runs, or for a multi-perspective review, in a repository that init-do-team has set up.
argument-hint: <requirement or ticket id>
disable-model-invocation: true
allowed-tools: Bash(lu *)
---

# `/do-teams`: team orchestration on the Luuna stack

Requirement: $ARGUMENTS

You are the **team lead**. Teammates do the work; you plan it, hand it out,
check it and report. `lu` is the durable record: a team does not survive
`/resume`, so anything worth keeping must be in a ticket or a memory record
before the session ends. Run every `lu` command from the repository root.

Work through the eight steps in order. Steps 3 and 7 contain commands that are
easy to skip and that leave the stores inconsistent when skipped; step 7 is a
checklist for that reason.

## Step 1: Load the profile and the context

```sh
lu prompts resolve team-profile           # the repository profile
lu prime                                  # skip if its output is already in this session
lu memory search "<keywords from the requirement>"
lu tickets search "<keywords>"            # is this already a ticket?
lu memory prime --files <paths the work will touch>
```

The profile has eight sections this workflow refers to by name: Instructions
file, Domains, Shared files, Lead-only commands, Checks, Commit policy,
Teammate rules, Examples. If it is missing, or `lu-build`, `lu-scout` and
`lu-review` are not agent types you can spawn, the repository is not set up:
tell the user to run `init-do-team` through the `library` skill and stop.

Note the ids of the memory records that shape the plan; step 7 confirms them.

Before going further:

- If the requirement is too small to split into two parts with separate
  files, say so and do it directly.
- If you cannot tell which pattern or which files it means, ask the user
  before creating tickets.
- Whenever you edit a file yourself, in any step, run
  `lu memory prime --files <that file>` first, as a teammate would.

## Step 2: Choose the pattern

| Pattern            | When                                                       | Teammates                            | Tickets                         |
| ------------------ | ---------------------------------------------------------- | ------------------------------------ | ------------------------------- |
| **Implementation** | The requirement builds, fixes, changes or runs something   | `lu-build`, then `lu-review`         | One seed, one child per builder |
| **Council**        | The requirement asks to analyze, review, compare or decide | `lu-scout` (read-only), one per area | Seed only                       |

`lu-build` changes the files it owns; `lu-scout` investigates; `lu-review`
judges a finished part. The last two have no edit tools and are told to change
nothing. When the profile lists an agent for a domain (for example
`api-build`), use it for work in that domain.

If you do not know an area well enough to split the work, spawn one `lu-scout`
per unfamiliar area with a **Map** task first. Worth it in a large repository,
wasteful in a small one.

## Step 3: Plan it as tickets

Use the existing ticket if `$ARGUMENTS` names one or step 1 found one.
Otherwise:

```sh
lu tickets new-issue --title "<requirement>" --type <task|bug|feature> --json
lu tickets claim <seed> --as lead
```

A Council stops here: no children. For an Implementation, break the seed into
one step per builder:

```sh
lu tickets breakdown prompt <seed> --json      # the sections to fill, with prior art from memory
lu tickets breakdown submit <seed> --plan -    # plan JSON on stdin; creates the children
lu tickets doctor --fix                        # submit leaves one-sided dependency links; this repairs them
lu tickets breakdown show <seed>               # the child ids
lu tickets breakdown review <seed> --by lead   # when submit printed "Review suggested", after you reread the plan
```

In the plan, give each step `"labels": ["<domain>"]`, and `"blocks": [n]` when
step `n` must wait for it. Each step needs a clear deliverable, and **no two
steps touch the same file**: the profile's Shared files section names the
files most changes touch, so give each to exactly one step or keep it. Three
to five teammates is the useful range.

A child starts with only a title and the spawn prompt is lost when the team
ends, so write the assignment into each ticket:

```sh
lu tickets update <child> --assignee <teammate-name> \
  --description "TASK: <one narrow deliverable and its check>
OWNS: <files or folders>
DEPENDS ON: <ticket id and what it produces, or nothing>"
```

The teammate must claim under the name you assigned, or the claim fails.

## Step 4: Spawn the teammates

Record the baseline first, so you can later tell the team's changes from what
was already uncommitted: `git status --short`.

Spawn every teammate whose ticket `lu tickets ready` lists, in one message so
they run in parallel; spawn a dependent one when its blocker closes. Name each
after its part or domain. A generic agent working in a domain that has no agent
of its own also gets that domain's rules (`lu prompts resolve domain-<name>`).
Give each this prompt:

```
TICKET: <child id>   (Council: the seed id, for reference only)
TASK: <one narrow deliverable and how you will check it>
YOU OWN: <files or folders this teammate may modify; Council: none>
EXPERTISE: lu memory prime --files <those paths>; start with <mx-ids from step 1>
DEPENDS ON: <what another teammate is producing, or "nothing">
SKILLS: <catalog entries to run through the library skill first, or omit the line>
```

Teammates get only this prompt, not your conversation. They load the
profile's instructions file themselves, so don't repeat it.

## Step 5: Coordinate

- Teammates message you when they finish or get stuck. Reply to one by name;
  there is no broadcast.
- `lu tickets query --status in_progress` and `lu tickets blocked` show the
  state of the work. A closed ticket is a finished part. `lu tickets` is the
  only task list; do not use the built-in task tools.
- If a teammate goes idle with its ticket in progress, ask for its report. If
  it failed, reassign the ticket
  (`lu tickets update <child> --status open --assignee <name>`) or finish that
  part yourself and say so.
- Only you run commands that affect the whole checkout: `git commit`, the
  `lu ... sync` commands, and the profile's Lead-only commands, each once.

## Step 6: Verify

Wait for every builder. Then:

1. Compare `git status --short` with the baseline. Every changed path must be
   in exactly one builder's YOU OWN and its reported FILES. A change outside
   them is a finding; so is a reported file that did not change.
2. Read the diff of those paths.
3. Run the profile's Lead-only commands that apply, then its Checks for the
   domains that changed, and report what each check does not prove.

For three or more parts, or anything risky, spawn one `lu-review` per finished
part (TICKET, the files its builder owned, EXPERTISE) before accepting it.
"Changes needed" goes back to that builder: reopen with
`lu tickets update <child> --status open` and send the findings. Reopening
does not re-block dependent tickets, so hold their teammates yourself.

## Step 7: Record and close (run every line, in this order)

Teammates do not write memory; they report candidate learnings and you decide.

```sh
# 1. What changed, before recording anything.
lu memory learn

# 2. Record what a future agent would get wrong. Always name the anchors.
lu memory record <domain> --type failure \
  --description "<symptom and root cause>" --resolution "<preventive check>" \
  --dir-anchor <dir> --files <path,path> --evidence-missions <seed>

# 3. Confirm the records from step 1 that helped.
lu memory outcome <domain> <mx-id> --status success

# 4. Close the seed. Leave unfinished children open, with the reason in their description.
lu tickets close <seed> --reason "<what was delivered>"

# 5. Health. Fix what these report before syncing.
lu memory stale
lu memory doctor
lu tickets doctor            # --fix repairs dependency links
lu prompts doctor
lu tickets query --status in_progress    # should list nothing from this run
```

- **Anchors are not optional.** Without `--dir-anchor` or `--files`,
  `lu memory record` anchors the record to whatever files are changed in the
  working tree, including unrelated and deleted ones, and `lu memory stale`
  flags it at once. Name the paths the lesson is about. If you recorded one
  wrongly, delete it and record it again.
- Skip the record if nothing qualifies. A Council recommendation the user
  accepts is `--type decision --title "..." --rationale "..."`. Follow-up work
  is `lu tickets new-issue --title "..." --from <seed>`.
- `lu tickets sync`, `lu memory sync` and `lu prompts sync` **commit** their
  stores to the current branch. Run them, and commit the work itself, only as
  the profile's Commit policy allows, and only for stores that changed.
  Otherwise leave everything uncommitted and list it in the report.

Then ask each teammate to shut down.

## Step 8: Report

```markdown
## /do-teams: <requirement>

**Pattern:** Implementation | Council · **Seed:** <id> · **Status:** done | partial

| Teammate | Agent type | Ticket     | Result     |
| -------- | ---------- | ---------- | ---------- |
| <name>   | <type>     | <child id> | <one line> |

### Files changed
- <path>: <change>

### Checks
- <command>: <passed | failed, with the failing output>

### Recorded
- <mx-ids or "nothing">; follow-up tickets: <ids or "none">; store health: <clean | what remains>

### Not committed
- <what is uncommitted and why, or "nothing">
```

For a Council, replace the files and checks with where the scouts agree, where
they disagree, and your recommendation.

## When something fails

- **`lu` fails or a store is missing:** run `lu tickets doctor` and
  `lu memory doctor`, report the output, and stop before spawning. Never
  hand-edit `.luuna/`.
- **A teammate fails:** report which one and why, keep the other results, and
  leave its ticket open.
- **Two teammates changed one file:** stop both, read the diff, keep one
  owner, and have that owner redo the other's change.
- **The profile is wrong:** say what you found and finish by the facts. Fix it
  afterwards with `init-do-team` (`doteam.py profile`), never by editing files
  under `.claude/agents/`.
