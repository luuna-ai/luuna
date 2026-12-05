---
description: Add focused tests for a change or an untested area
argument-hint: "<file, function or behaviour>"
---
Add tests for: $ARGUMENTS

- Read the existing tests near it and follow their framework, naming and fixtures.
- Cover the main behaviour, the edges (empty, maximum, invalid input) and every error path.
- One behaviour per test, with a name that says what it proves.
- No network, clocks or real credentials: use the project's fakes or temporary directories.
- Run the new tests and show the result. Then show one of them failing when the behaviour is broken on purpose, and restore it.
