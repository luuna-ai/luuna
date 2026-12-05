---
description: Explain how an area of the codebase works, with a map of its files
argument-hint: "<area, file or question>"
---
Explain: $ARGUMENTS

- Start from the entry point and follow the real call path; cite each file and function you rely on.
- Give a short map: the main types, who calls whom, where state lives, where errors go.
- Point out anything surprising, duplicated or easy to break.
- Finish with the three files a newcomer should read first.

Read only; change nothing. If a recorded expertise entry (`lu memory search`) disagrees with the code, say so.
