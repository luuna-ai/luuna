---
description: Write a clear commit message for the staged change
---
Write a commit message for the staged change (`git diff --staged`). ${@}

- Subject: imperative, at most 72 characters, says what the change does for a user of the code.
- Body: why the change was needed, what it changes, and anything a reviewer must know (migrations, flags, follow-ups). Wrap at 72.
- Reference the Luuna ticket or ADR when there is one.
- Do not list files; the diff already does.

Print the message only. Do not commit.
