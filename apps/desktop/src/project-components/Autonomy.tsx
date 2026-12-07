import { useEffect, useState } from "react";
import { Button, Disclosure, ErrorBanner, FormFooter, Hint, StatusLine, TextArea, TextField } from "@luuna/ui";
import { autonomyNameProblem } from "@luuna/api-client";
import type { AutonomySetting, AutonomyView, LuunaClient } from "@luuna/api-client";
import { actionFailure } from "../failures";

/** A starting point the developer edits; every limit shows its default. Nothing is saved until they type their name. */
export const AUTONOMY_TEMPLATE: AutonomySetting = {
  schema: "luuna-autonomy/1",
  enabled: false,
  level: "ask",
  pick_up: ["all"],
  max_concurrent: 1,
  max_new_per_day: 20,
  max_cycles_per_ticket: 3,
  failure_pause_threshold: 3,
  max_approved_unstarted: 2,
  explore_every_hours: 0,
  plan_cost_usd: 1,
  plan_attempts: 3,
  paused: false,
};

/**
 * The project's autonomy setting (ADR 0106): how far the runtime's steward may go on its own, with
 * every limit it obeys. Saving, pausing and resuming require the developer to type their own name;
 * the field is never pre-filled.
 */
export function AutonomyEditor({ client, projectId }: { client: LuunaClient | null; projectId: string }) {
  const [view, setView] = useState<AutonomyView | null>(null);
  const [text, setText] = useState("");
  const [name, setName] = useState("");
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [saved, setSaved] = useState("");

  const show = (next: AutonomyView) => {
    setView(next);
    setText(JSON.stringify(next.setting ?? AUTONOMY_TEMPLATE, null, 2));
  };
  async function run(label: string, action: () => Promise<AutonomyView>, done = "") {
    setBusy(true);
    setError("");
    try {
      show(await action());
      setSaved(done);
      setName("");
      setReason("");
    } catch (failure) {
      setError(actionFailure(label, failure));
    } finally {
      setBusy(false);
    }
  }
  const load = () => { if (client) void run("Autonomy setting inspection", () => client.getAutonomy(projectId)); };
  useEffect(() => { setView(null); setText(""); setName(""); setReason(""); setSaved(""); if (client) load(); }, [client, projectId]); // eslint-disable-line react-hooks/exhaustive-deps

  const problem = autonomyNameProblem(name);
  function save(clear: boolean) {
    if (!client || !view || problem) return;
    let setting: AutonomySetting | null = null;
    if (!clear) {
      try { setting = JSON.parse(text) as AutonomySetting; } catch { setError("The autonomy setting is not valid JSON."); return; }
    }
    void run(clear ? "Autonomy setting removal" : "Autonomy setting", () => client.setAutonomy(projectId, { expected_revision: view.revision, acknowledged_by: name, setting }), clear ? "Autonomy setting cleared." : "Autonomy setting saved.");
  }
  function pause(paused: boolean) {
    if (!client || problem) return;
    const request = { by: name, ...(reason.trim() ? { reason: reason.trim() } : {}) };
    void run(paused ? "Pause autonomy" : "Resume autonomy", () => paused ? client.pauseAutonomy(projectId, request) : client.resumeAutonomy(projectId, request), paused ? "Autonomy paused." : "Autonomy resumed.");
  }

  const setting = view?.setting;
  const state = setting ? setting.paused ? "paused" : setting.enabled ? `on · ${setting.level ?? "ask"}` : "off" : "none";
  const summary = `Autonomy${view ? ` · ${state}${setting ? ` · r${view.revision}` : ""}` : ""}`;
  return <Disclosure className="autonomy" summary={summary}>
    {error && <ErrorBanner message={error} onDismiss={() => setError("")} />}
    <Hint>The autonomy setting tells the runtime's steward how far it may go on its own (off, ask, propose or run) and every limit it obeys: which tickets it picks up, how many at once, how many per day, cycles per ticket, failures before it pauses, quiet hours and a daily spend cap. Pause stops it at once.</Hint>
    <Hint>Workflow budgets are separate from scouting: plan_cost_usd defaults to 1 and plan_attempts to 3, capped by standing policy. Add plan_timeout_seconds (1–86400) to override automatic sizing: at least 3600 seconds, or 1800 plus three passing baseline durations for validation and two repair passes, capped at 86400. Omit it to keep baseline sizing.</Hint>
    <TextArea label="Setting (luuna-autonomy/1)" mono rows={14} value={text} disabled={busy || !view} onChange={(event) => setText(event.target.value)} />
    <TextField label="Type your name to change autonomy" value={name} autoComplete="off" disabled={busy || !view} onChange={(event) => setName(event.target.value)} />
    {name && problem && <Hint>{problem}</Hint>}
    {setting && <TextField label="Reason for pausing or resuming (optional)" value={reason} autoComplete="off" disabled={busy} onChange={(event) => setReason(event.target.value)} />}
    <FormFooter>
      <Button variant="text" disabled={busy || !client} data-capability="autonomy.show" onClick={load}>Reload autonomy</Button>
      {setting && !setting.paused && <Button variant="danger" disabled={busy || problem !== null} data-capability="autonomy.pause" onClick={() => pause(true)}>Pause autonomy</Button>}
      {setting?.paused && <Button disabled={busy || problem !== null} data-capability="autonomy.resume" onClick={() => pause(false)}>Resume autonomy</Button>}
      {setting && <Button variant="danger" disabled={busy || problem !== null} data-capability="autonomy.set" onClick={() => save(true)}>Clear setting</Button>}
      <Button variant="primary" disabled={busy || !view || problem !== null} data-capability="autonomy.set" onClick={() => save(false)}>Save autonomy</Button>
    </FormFooter>
    {saved && <StatusLine>{saved}</StatusLine>}
  </Disclosure>;
}
