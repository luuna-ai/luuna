import { expect, test, vi } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import type { LuunaClient, RunAudit } from "@luuna/api-client";
import { RunAuditPanel, barGeometry, duration } from "./RunAudit";

const audit: RunAudit = {
  schema_version: "luuna-run-audit/1",
  run: { id: "run-1", project_id: "p", kind: "workflow", state: "failed", revision: 1, created_at: "2026-12-05T10:00:00Z", updated_at: "2026-12-05T10:01:40Z" },
  duration_ms: 100_000,
  event_count: 4,
  integrity: { ok: true, first_sequence: 1, last_sequence: 4, gaps: [], duplicates: 0, out_of_order: 0, foreign_events: 0, unparsable_timestamps: 0, clock_regressions: 0 },
  summary: { phases: 2, gates: 1, failed_gates: 1, errors: 1, warnings: 0, agents: 0 },
  phases: [
    { name: "baseline", outcome: "passed", started_at: "", ended_at: "", offset_ms: 0, duration_ms: 50_000, first_sequence: 1, last_sequence: 2, events: 2 },
    { name: "validation", outcome: "failed", started_at: "", ended_at: "", offset_ms: 50_000, duration_ms: 50_000, first_sequence: 3, last_sequence: 4, events: 2 },
  ],
  phases_truncated: false,
  gates: [{ gate: "validation", status: "failed", event: "candidate.validation_finished", sequence: 4, at: "", summary: "reason: tests" }],
  agents: [],
  issues: [{ severity: "error", event: "candidate.validation_finished", phase: "validation", sequence: 4, at: "", summary: "reason: tests" }],
  issues_truncated: false,
  event_types: {},
  flow: "flowchart LR\n",
  gantt: "gantt\n",
};

test("the panel carries its capability marker and requests nothing until asked", () => {
  const runAudit = vi.fn().mockResolvedValue(audit);
  const html = renderToStaticMarkup(<RunAuditPanel client={{ runAudit } as unknown as LuunaClient} runId="run-1" />);
  expect(html).toContain('data-capability="runs.audit"');
  expect(html).toContain("Audit this run");
  expect(runAudit).not.toHaveBeenCalled();
  expect(audit.phases).toHaveLength(2);
});

test("bars sit on the run's clock", () => {
  expect(barGeometry(50_000, 50_000, 100_000)).toEqual({ left: 50, width: 50 });
  expect(barGeometry(99_500, 0, 100_000)).toEqual({ left: 99, width: 1 });
  expect(barGeometry(null, null, null)).toEqual({ left: 0, width: 100 });
  expect(duration(61_000)).toBe("1m01s");
  expect(duration(null)).toBe("–");
});
