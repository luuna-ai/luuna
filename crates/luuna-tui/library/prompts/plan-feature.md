---
description: Plan a feature before writing code, with scope, steps and acceptance criteria
argument-hint: "<feature>"
---
Plan this feature before any code is written: $ARGUMENTS

1. Restate the goal in one sentence and list what is out of scope.
2. Read the current architecture (`docs/CURRENT-ARCHITECTURE.md`, the relevant ADRs) and `lu memory search` the area. Cite what constrains the design.
3. Propose the smallest design that works, plus one alternative you rejected and why.
4. List the steps in order, each one small enough to review alone, with the files it touches.
5. Write the acceptance criteria and the tests that will prove each.
6. Name the risks and what would make you stop and ask.

Offer to file the steps as Luuna tickets (`lu tickets create`); do not create them unless asked.
