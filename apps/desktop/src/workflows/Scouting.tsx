import { useEffect, useRef, useState } from "react";
import type { ScoutingRun, Ticket } from "@luuna/api-client";
import { Alert, Button, Hint, Inline, Meta, Stack } from "@luuna/ui";

/** Scouting calls a ticket card makes (ADR 0103); each resolves to the runtime's authoritative run. */
export interface ScoutingActions {
  start: (ticket: Ticket) => Promise<ScoutingRun>;
  show: (id: string) => Promise<ScoutingRun>;
  cancel: (id: string) => Promise<ScoutingRun>;
}

const ACTIVE = new Set(["queued", "running"]);
const POLL_MS = 2000;

/** "Scout a plan": starts a scouting run, shows its progress until it settles and offers cancel. */
export function ScoutPanel({ ticket, actions, disabled }: { ticket: Ticket; actions: ScoutingActions; disabled: boolean }) {
  const [run, setRun] = useState<ScoutingRun | null>(null);
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  const live = useRef(true);
  useEffect(() => () => { live.current = false; }, []);
  const active = run !== null && ACTIVE.has(run.state);

  useEffect(() => {
    if (!run || !ACTIVE.has(run.state)) return;
    const timer = setTimeout(() => {
      actions.show(run.id).then((next) => { if (live.current) setRun(next); }, (failure: unknown) => { if (live.current) setError(String((failure as Error)?.message ?? failure)); });
    }, POLL_MS);
    return () => clearTimeout(timer);
  }, [run, actions]);

  function call(work: () => Promise<ScoutingRun>) {
    setPending(true);
    setError("");
    work().then((next) => { if (live.current) setRun(next); }, (failure: unknown) => { if (live.current) setError(String((failure as Error)?.message ?? failure)); }).finally(() => { if (live.current) setPending(false); });
  }

  return <Stack gap={1} className="scouting">
    <Inline gap={2}>
      <Button disabled={disabled || pending || active} data-capability="scouting.start" onClick={() => call(() => actions.start(ticket))}>Scout a plan</Button>
      {run && <Button variant="quiet" disabled={pending} data-capability="scouting.show" onClick={() => call(() => actions.show(run.id))}>Refresh scouting</Button>}
      {active && <Button variant="danger" disabled={pending} data-capability="scouting.cancel" onClick={() => call(() => actions.cancel(run.id))}>Cancel scouting</Button>}
    </Inline>
    {run && <Meta block className="scouting-progress">Scouting {run.id}: {run.state} · {run.scouts.filter((scout) => scout.result_hash).length} of {run.scouts.length} scouts reported · ${run.usage.cost_usd.toFixed(2)}</Meta>}
    {run?.plan_id && <Hint className="scouting-plan">Proposed plan {run.plan_id} ({run.plan_hash}). Review it below before approving.</Hint>}
    {run?.approval && <Alert tone="active" className="scouting-approval">Approved by {run.approval.approved_by} (policy {run.approval.policy_id}); hands-off workflow enabled.</Alert>}
    {run?.error && <Alert tone="danger" announce="status">{run.error}</Alert>}
    {error && <Alert tone="danger" onDismiss={() => setError("")}>{error}</Alert>}
  </Stack>;
}
