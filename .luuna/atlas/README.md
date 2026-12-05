# .luuna/atlas/

This directory is managed by [luuna-atlas](https://github.com/luuna-ai/luuna-atlas) — a structured expertise layer for coding agents.

## Key Commands

- `lu memory init`      — Initialize a .luuna/atlas directory
- `lu memory add-domain`       — Add a new domain
- `lu memory record`    — Record an expertise record
- `lu memory edit`      — Edit an existing record
- `lu memory query`     — Query expertise records
- `lu memory prime [domain]` — Output a record index for priming (optionally scoped to one domain)
- `lu memory show <id>`  — Show a full record
- `lu memory search`   — Search records across domains
- `lu memory status`    — Show domain statistics
- `lu memory validate`  — Validate all records against the schema
- `lu memory prune`     — Remove expired records

## Structure

- `config.yaml` — Configuration file
- `expertise/`        — JSONL files, one per domain

## Configuration

Optional knobs in `config.yaml`:

```yaml
prime:
  default_mode: manifest   # or "full" (the default): a budget-capped record
                           # index, failures first. "manifest" lists per-domain
                           # counts instead. Scoping flags (`--files`,
                           # `<domain>`) always emit records.

search:
  boost_factor: 0.1        # multiplier on BM25 scores for confirmed records.
                           # 0 disables (pure BM25). Override with
                           # `lu memory search --no-boost`.
```
