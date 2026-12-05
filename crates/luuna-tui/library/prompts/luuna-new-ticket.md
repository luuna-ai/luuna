---
description: Turn a rough request into a well-formed Luuna ticket with acceptance criteria
argument-hint: "<what you want done>"
---
Turn this request into one Luuna ticket: $ARGUMENTS

- Search first: `lu tickets list`, so you do not file a duplicate. If one exists, say which and stop.
- Write a title of at most 70 characters that starts with a verb and has no surrounding whitespace.
- Write the intent in two or three sentences: who needs it and why.
- Write 1 to 6 acceptance criteria, each one observable and testable.
- Name the repository and the files or areas it most likely touches, citing what you read.
- Create it with `lu tickets create --title "..." --intent "..." --criterion "..."` (one `--criterion` per criterion, `--repository` when there are several), then print its id.

If the request holds several independent goals, propose one ticket per goal and ask before creating more than one.
