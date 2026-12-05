---
description: Security review of a change or area, with concrete findings only
argument-hint: "[area or base ref]"
---
Do a security review of: ${@:-the current change}

Check for, and report only concrete findings with file and line:
- secrets in code, logs, test fixtures or error messages;
- command, path, SQL or template injection from any input an outsider controls;
- missing authentication or authorization on a route or command;
- unbounded input sizes, timeouts or recursion;
- unsafe file handling: links followed, permissions too wide, temporary files in shared places;
- dependencies added without a pinned version.

For each finding: severity, how it could be exploited, and the fix. Say plainly when you found nothing. Do not edit files.
