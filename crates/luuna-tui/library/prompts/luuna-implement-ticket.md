---
description: Implement a Luuna ticket through the supervised plan, run and review flow
argument-hint: "<ticket>"
---
Implement Luuna ticket $ARGUMENTS.

1. Run `lu prime`, then `lu tickets show $ARGUMENTS` (or `lu tickets show-issue` for a Missions id) and read its intent and every acceptance criterion.
2. Run `lu memory prime --files <path>` for each file you expect to touch and `lu memory search "<topic>"` before deciding how to build it.
3. If the ticket is large or ambiguous, break it down first with `lu tickets breakdown prompt $ARGUMENTS` and stop to show the breakdown.
4. Draft the plan with `lu plan create $ARGUMENTS` (add `--criterion`, `--path` or `--check` where the ticket needs them). Show the developer the plan and its hash. Approval is the developer's decision: never run `lu plan approve` yourself and never pass `--acknowledge-hash`.
5. After the developer approves, continue with the run commands (`lu run --help`), follow the run with `lu run follow <run>`, and report the checks and the review verdict exactly as the runtime records them.
6. Record anything a future agent would get wrong with `lu memory record <domain> --type failure ...`.

Report what changed, which acceptance criteria are met with their evidence, and what is still open.
