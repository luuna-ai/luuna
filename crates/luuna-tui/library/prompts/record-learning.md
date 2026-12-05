---
description: Capture what this session learned as Luuna expertise records
---
Capture what this session learned so the next agent does not relearn it. ${@}

- Record only what a future agent would get wrong without it. Skip what the code, the README or an ADR already says.
- Prefer a `failure` record: symptom, root cause, preventive check.
- Pick the domain from `lu memory status`; anchor the record to the files it concerns with `--files`.
- Use `lu memory record <domain> --type <convention|pattern|failure|decision|reference|guide> --description "..."`.

Show each record before writing it.
