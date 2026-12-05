import { useEffect, useRef, useState } from "react";
import type { AuditOutcome, LuunaClient, RunAudit } from "@luuna/api-client";
import { Button, Disclosure, ErrorBanner, Meta, Output, StatusBadge, Timeline, Toolbar } from "@luuna/ui";
import type { Tone } from "@luuna/ui";
import { describeFailure } from "../failures";

const outcomeTone: Record<string, Tone> = { failed: "danger", warning: "attention", stopped: "interrupted", passed: "success", ok: "neutral", recorded: "neutral" };

export function duration(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) return "–";
  const value = Math.max(0, ms);
  if (value < 1000) return `${value}ms`;
  if (value < 60_000) return `${(value / 1000).toFixed(1)}s`;
  if (value < 3_600_000) return `${Math.floor(value / 60_000)}m${String(Math.floor((value % 60_000) / 1000)).padStart(2, "0")}s`;
  return `${Math.floor(value / 3_600_000)}h${String(Math.floor((value % 3_600_000) / 60_000)).padStart(2, "0")}m`;
}

/** Where a phase sits on the run's own clock, as percentages of the whole run. */
export function barGeometry(offset: number | null, length: number | null, total: number | null): { left: number; width: number } {
  if (offset === null || length === null || total === null || total <= 0) return { left: 0, width: 100 };
  const left = Math.min(99, Math.max(0, (offset / total) * 100));
  const width = Math.max(1, Math.min(100 - left, (length / total) * 100));
  return { left, width };
}

/** A timeline of the run's phases with its gates, issues and record integrity (ADR 0099). Asked for, never polled. */
export function RunAuditPanel({ client, runId }: { client: LuunaClient; runId: string }) {
  const [audit, setAudit] = useState<RunAudit | null>(null);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);
  const operation = useRef<AbortController | null>(null);
  useEffect(() => () => operation.current?.abort(), []);
  useEffect(() => { operation.current?.abort(); setAudit(null); setError(""); setLoading(false); }, [runId]);

  async function load() {
    operation.current?.abort();
    const controller = new AbortController();
    operation.current = controller;
    setLoading(true);
    setError("");
    try {
      const result = await client.runAudit(runId, controller.signal);
      if (!controller.signal.aborted) setAudit(result);
    } catch (failure) {
      if (!controller.signal.aborted) setError(describeFailure(failure));
    } finally {
      if (!controller.signal.aborted) setLoading(false);
    }
  }

  return <Disclosure summary="Run audit" section={false} data-capability="runs.audit">
    <Toolbar>
      <Button variant="text" disabled={loading} onClick={() => void load()}>{audit ? "Refresh audit" : "Audit this run"}</Button>
      {audit && <Meta>{audit.event_count} events · {duration(audit.duration_ms)} · {audit.summary.failed_gates} failed gates · {audit.summary.errors} errors · {audit.summary.warnings} warnings</Meta>}
    </Toolbar>
    {error && <ErrorBanner message={error} onDismiss={() => setError("")} />}
    {audit && <>
      <Meta block>{audit.integrity.ok
        ? <StatusBadge tone="success">record whole</StatusBadge>
        : <StatusBadge tone="danger">record not whole: {audit.integrity.gaps.length} gaps, {audit.integrity.duplicates} repeats, {audit.integrity.foreign_events} foreign events</StatusBadge>}</Meta>
      <svg className="audit-gantt" viewBox={`0 0 100 ${Math.max(1, audit.phases.length) * 4}`} preserveAspectRatio="none" role="img" aria-label="Phases on the run's clock">
        {audit.phases.map((phase, index) => {
          const bar = barGeometry(phase.offset_ms, phase.duration_ms, audit.duration_ms);
          return <rect key={`${phase.first_sequence}-${phase.name}`} className={`audit-bar-${outcomeTone[phase.outcome] ?? "neutral"}`} x={bar.left} y={index * 4 + 0.5} width={bar.width} height={3}><title>{`${phase.name}: ${duration(phase.duration_ms)}, ${phase.outcome}`}</title></rect>;
        })}
      </svg>
      <Timeline aria-label="Phases" items={audit.phases.map((phase) => ({
        id: `${phase.first_sequence}-${phase.name}`,
        time: `+${duration(phase.offset_ms)} · ${duration(phase.duration_ms)}`,
        dateTime: phase.started_at,
        title: `${phase.name} · ${phase.events} events · #${phase.first_sequence}–${phase.last_sequence}`,
        tone: outcomeTone[phase.outcome as AuditOutcome],
        status: phase.outcome,
      }))} />
      {audit.phases_truncated && <Meta block>More phases than shown; the event list has every event.</Meta>}
      {audit.gates.length > 0 && <Timeline aria-label="Gates" items={audit.gates.map((gate) => ({
        id: `gate-${gate.sequence}`,
        time: `#${gate.sequence}`,
        dateTime: gate.at,
        title: `${gate.gate} · ${gate.event}${gate.summary ? ` · ${gate.summary}` : ""}`,
        tone: outcomeTone[gate.status],
        status: gate.status,
      }))} />}
      {audit.issues.length > 0 && <Timeline aria-label="Issues" items={audit.issues.map((issue) => ({
        id: `issue-${issue.sequence}`,
        time: `#${issue.sequence}`,
        dateTime: issue.at,
        title: `${issue.event}${issue.summary ? ` · ${issue.summary}` : ""}`,
        tone: issue.severity === "error" ? "danger" : "attention",
        status: issue.severity,
      }))} />}
      <Disclosure summary="Mermaid diagrams" section={false}>
        <Output>{"```mermaid\n" + audit.flow + "```\n\n```mermaid\n" + audit.gantt + "```"}</Output>
      </Disclosure>
    </>}
  </Disclosure>;
}
