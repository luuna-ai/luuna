# Planning a larger repair allowance

Writer attempts and candidate repairs are separate limits. `--attempts` alone
continues to change only the total writer-attempt budget. To request six total
writer attempts with room for five repairs, create the next plan revision with:

```text
lu plan create <ticket> --repository app --path Sources --attempts 6 --max-task-repairs 5
```

The equivalent create-plan API request includes:

```json
{
  "task": {
    "repository_id": "app",
    "paths": ["Sources"],
    "operations": ["read", "write"]
  },
  "budgets": { "max_attempts": 6 },
  "max_task_repairs": 5
}
```

`max_task_repairs` is an optional unsigned 32-bit integer. Absent, the exact
manifest bound by the plan supplies its existing `policy.max_task_repairs`
allowance. Present (including zero), it explicitly replaces that default **for
this plan only**. It is included in the immutable plan, its hash and request
idempotency identity. Review the complete plan and approve its exact revision
and hash before running it. Changing the allowance requires a new revision and
normal approval; existing workflows do not acquire extra repairs retroactively.
The desktop's next-plan settings expose the same optional allowance.

Standing approval policy is not changed: policy approval checks the effective
allowance against the owner's `max_repairs`. A proposal above that limit is
refused by policy approval, not silently clamped or automatically authorized.
Only the normal explicit human approval path may approve such a plan. Neither
a writer nor a scouting proposal may adopt a proposed Intent policy as standing
policy or change standing approval limits through this setting.

All manual, automatic, hands-off and CI-failure repairs share this allowance.
Usage reports show the effective allowance. Attempts, elapsed time, cost, host,
scope, current manifest/ticket bindings and approval gates remain independent:
six attempts permit at most five repair writers after a first writer, and a
no-change retry also spends an attempt. Increasing repairs alone guarantees no
additional execution. Exhaustion remains a budget failure with `max_task_repairs
exhausted; re-plan required`; create and approve the next revision with suitable
budgets rather than retrying a spent workflow.

## Swift formatting

The writer preflight lists the repository's required cheap Swift format and
SwiftLint recipes, with their manifest working directories, alongside applicable
Rust and Node checks. The writer must actually run checks and fix failures before
finishing; the bounded prompt is not evidence of execution.

The existing runtime formatter path runs the write-mode Swift formatter and
SwiftLint fixes under executor supervision in the Luuna-owned candidate worktree,
before scope judgment and the immutable candidate commit. It reverts
formatter-only edits outside the writer's touched paths. Formatting is part of
the current attempt, not a repair attempt. Validation still runs the strict
manifest checks against the recorded candidate. SwiftLint `file_length` and
`type_body_length` failures need writer code changes when autocorrection cannot
resolve them; formatter success or writer claims never substitute for validation.
