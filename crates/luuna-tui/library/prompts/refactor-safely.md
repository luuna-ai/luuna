---
description: Behaviour-preserving refactor in small verified steps
argument-hint: "<what to refactor and why>"
---
Refactor: $ARGUMENTS

- Before changing anything, make sure tests cover the behaviour you are about to move. Add characterization tests if they do not.
- Change structure only. No new features, no behaviour changes, no drive-by fixes (list those separately instead).
- Work in small steps and run the affected tests after each one.
- Keep public names and formats stable unless the request says otherwise.

Report each step, the tests that ran after it, and anything you noticed but deliberately left alone.
