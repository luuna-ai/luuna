---
description: Triage application logs into proposed Luuna tickets
argument-hint: "<log file or command that prints logs>"
---
Triage these logs into tickets: $ARGUMENTS

1. Read the logs (or run the command and capture its output). Never copy a secret, token or personal data into a ticket.
2. Group lines by distinct problem: errors, warnings that predict errors, and slow or repeated operations.
3. For each group give the evidence (two or three representative lines with timestamps), the likely cause with the file it points to, and the severity.
4. Check `lu tickets list` for existing tickets that already cover a group.
5. Propose one ticket per new problem with a title, intent and acceptance criteria.

Ask before creating them; then create each with `lu tickets create --title ... --intent ... --criterion ...`.
