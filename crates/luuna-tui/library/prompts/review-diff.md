---
description: Independent review of the current change against its intent
argument-hint: "[base ref or focus]"
---
Review the current change as an independent reviewer. Focus: ${@:-the whole diff against the default branch}

1. Read the diff (`git diff`, `git diff --staged`, or against the given base) and the ticket or description it claims to satisfy.
2. For each finding give the file and line, what is wrong, why it matters, and a concrete fix. Rank them: blocking, should fix, nit.
3. Look specifically for: behaviour changed without a test, error paths that swallow failures, secrets or personal data, unbounded input, races, and docs or ADRs the change makes stale.
4. Run the project's checks if they are cheap, and report the exact commands and results.

End with a verdict: approve, approve with fixes, or request changes. Do not edit files.
