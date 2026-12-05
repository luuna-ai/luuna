---
description: Reproduce a failure, find the root cause, fix it and prove it
argument-hint: "<failing test, error or symptom>"
---
Debug this failure: $ARGUMENTS

1. Reproduce it with the smallest command you can. Paste the exact command and the relevant output.
2. Form one hypothesis at a time and test it by reading code or adding a temporary log. Do not change behaviour while you investigate.
3. State the root cause in one sentence, with the file and line.
4. Fix the cause, not the symptom. Add or update a test that fails without the fix.
5. Re-run only the failing tests while you iterate, then the affected suite once.
6. Record the failure for future agents: `lu memory record <domain> --type failure --description "symptom; root cause; preventive check"`.

Never skip, disable or loosen a test to get green.
