# ADR 0092: Store records survive Git union merges

Date: 2026-12-05. Status: accepted. The owner asked for the store findings of a code review to be fixed (findings 8, 13 and 14). This record amends [ADR 0067](0067-repository-store-by-default.md) and [ADR 0080](0080-intent-is-part-of-lu.md), and records deliberate differences from the Go and TypeScript tools that Missions, Atlas and Intent were ported from.

## Context

The store files under `.luuna/` are committed and merged with `merge=union` (ADR 0067), so when two branches change the same record, the merged file keeps both lines. Three stores handled that badly:

- **Missions.** Two branches that each claim a ticket in plan P both rewrite P's line. After the merge, `plans.jsonl` holds P twice and every plan rewrite (closing P's last ticket, for example) refuses with "repeats the id". `lu tickets doctor --fix` repaired issues and templates but not plans, so the only way out was a hand edit, which the project forbids. Its dedupe of issues also kept the last line in the file, so a stale "open" copy could reopen a closed ticket.
- **Intent.** Rewrites of the graph and table files read tolerantly and wrote back only the rows and fields they understood. After merging a branch where a newer Luuna added a field or a status, an older `lu intent accept` silently deleted them.
- **Atlas.** Lookups by id took the first line. `lu memory delete mx-abc` removed one copy and reported success; the other kept appearing in `prime`. Doctor compared content, not ids, so it did not notice.

## Decision

1. **Missions doctor keeps the newest copy.** The `duplicate-ids` check now covers `plans.jsonl` as well as issues and templates. `--fix` keeps, for each id, the line with the newest `updatedAt` (compared as instants when both parse as RFC 3339, otherwise as text; a tie keeps the later line, as before). Plan lines are kept byte for byte and lines without a readable id are left in place; issues and templates are re-encoded as before. The plan guard's refusal now ends with "Run `lu tickets doctor --fix` to keep the newest copy." This replaces Go's last-line-wins dedupe (UPSTREAM DL303 notes the original).
2. **Intent refuses lossy rewrites and keeps unknown fields.** `update_table` and `update_graph` read through `store::read_jsonl_for_rewrite`, which refuses, naming the first line, when a non-blank line is not a JSON object this build can read ("Refusing to rewrite …: line N is not a record this version of lu can read (…). Nothing was written. Update lu, or repair that line."). Node, edge, heading, proposal and question records keep fields they do not know in a `#[serde(flatten)] extra` map, as `EventRecord` already did, and write them back after the known fields. Display reads stay tolerant.
3. **Atlas acts on every copy.** `records::resolve_record_indices` returns every line holding the resolved id (a prefix that matches only copies of one id is not ambiguous). `delete`, `archive` and `compact` act on all of them. `edit`, `outcome`, `move` and the API's update path resolve through `resolve_record_id`, which now refuses while the id appears more than once and says to run `lu memory doctor` or `lu memory delete <id>`. `restore` keeps its first-match behaviour, because an archive may hold one id more than once. Doctor gains a `duplicate-ids` check (warn, not fixable) that compares ids per domain and names the lines. These are deliberate departures from the Go tool, which the Atlas port otherwise follows exactly.

## Consequences

A merge of parallel ticket work is repaired with one `lu tickets doctor --fix`. An older `lu` can no longer delete what a newer one wrote to Intent; it stops and asks for an update instead. A memory record deleted after a merge is really gone, and a repeated id is visible in `lu memory doctor` before anyone edits the wrong copy.

Known limits: Missions keeps the newest whole line, so if two branches changed different fields of one plan, the older branch's change is dropped (as Go's dedupe also did). A record whose `updatedAt` is missing loses to any stamped copy. Intent still dedupes repeated ids last-wins on rewrite, as its reads always have. The Atlas Go-parity suites (ignored without the pinned Go reference) will show the new doctor check and the edit refusal as differences.

## Evidence

- `crates/luuna-missions/src/command/project/doctor_fix.rs`: `fix_keeps_the_newest_issue_so_a_stale_open_copy_cannot_reopen_it`, `fix_deduplicates_plans_by_newest_update_and_keeps_bytes`, `newest_stamp_wins_and_ties_keep_the_later_line`; the existing `fix_deduplicates_templates_as_go_does` and the refusal tests pass unchanged.
- `crates/luuna-intent/src/store.rs`: `rewrite_refuses_a_line_this_build_cannot_read_and_writes_nothing` (an unknown status, a non-JSON line and a non-object line; file bytes unchanged), `rewrite_keeps_fields_a_newer_build_added` (table rewrite and node/edge round trip).
- `crates/luuna-atlas/tests/merged_ids.rs`: `delete_removes_every_copy_of_a_merged_record`, `archive_moves_every_copy_of_a_merged_record`, `edit_refuses_a_repeated_id_and_changes_nothing`, `doctor_reports_a_repeated_id`. All four fail on the previous code.
