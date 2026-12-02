import { useEffect, useRef, useState } from "react";
import { explorationRequest } from "@luuna/api-client";
import type { ExplorationProposal, ExplorationView, LuunaClient } from "@luuna/api-client";
import { Button, ErrorBanner, Hint, Inline, ListGroup, ListRow, Section, ShortId, Stack, StatusLine, TextField } from "@luuna/ui";

function evidenceText(proposal: ExplorationProposal): string {
  return proposal.evidence.map((item) => item.line !== undefined ? `${item.path}:${item.line}` : item.key !== undefined ? `${item.path} key ${item.key}` : item.path).join(", ");
}

function summary(proposal: ExplorationProposal): string {
  if (proposal.check) return `${[proposal.check.executable, ...proposal.check.args].join(" ")} (${proposal.check.required ? "required" : "optional"} check ${proposal.check.id}, profile ${proposal.check.profile})`;
  if (proposal.memory) return `[${proposal.memory.type}, ${proposal.memory.classification}] ${proposal.memory.content}`;
  if (proposal.ticket) return `${proposal.ticket.title}: ${proposal.ticket.intent}`;
  return "";
}

/** One exploration's proposals: what each proposes, its evidence and, while open, Accept and Reject. */
export function ExplorationProposals({ proposals, busy, onAccept, onReject }: { proposals: ExplorationProposal[]; busy: boolean; onAccept: (proposal: ExplorationProposal) => void; onReject: (proposal: ExplorationProposal) => void }) {
  if (!proposals.length) return <Hint>No proposals.</Hint>;
  return <ListGroup aria-label="Exploration proposals">{proposals.map((proposal) => <ListRow key={proposal.id}
    title={<strong>{proposal.id} · {proposal.kind} · {proposal.repository_id} · {proposal.status}</strong>}
    detail={<Stack gap={2}>
      <span>{summary(proposal)}</span>
      <span>Areas: {proposal.areas.join(", ")}</span>
      {proposal.evidence.length > 0 && <span>Evidence: {evidenceText(proposal)}</span>}
      {proposal.decision && <span>{proposal.decision.decision} by {proposal.decision.by} at {proposal.decision.at}{proposal.decision.reason ? ` · ${proposal.decision.reason}` : ""}</span>}
      {proposal.status === "open" && <Inline gap={2} wrap>
        <Button disabled={busy} data-capability="explorations.proposals.accept" onClick={() => onAccept(proposal)}>Accept proposal</Button>
        <Button disabled={busy} data-capability="explorations.proposals.reject" onClick={() => onReject(proposal)}>Reject proposal</Button>
      </Inline>}
    </Stack>} />)}</ListGroup>;
}

/**
 * Opt-in, read-only exploration (ADR 0088): the runtime alone starts sandboxed explorers and
 * synthesizes their proposals; each is accepted or rejected here under your name. Nothing is
 * requested until you ask, and nothing is recorded, run or confirmed before a decision.
 */
export function ExplorationPanel({ client, projectId }: { client: LuunaClient | null; projectId: string }) {
  const [exploration, setExploration] = useState<ExplorationView | null>(null);
  const [proposals, setProposals] = useState<ExplorationProposal[]>([]);
  const [areas, setAreas] = useState("");
  const [by, setBy] = useState("developer");
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [result, setResult] = useState("");
  const operation = useRef<AbortController | null>(null);
  useEffect(() => {
    setExploration(null); setProposals([]); setError(""); setResult(""); setBusy(false);
    return () => operation.current?.abort();
  }, [client, projectId]);
  async function perform(work: (signal: AbortSignal) => Promise<void>) {
    if (!client) return;
    operation.current?.abort(); const controller = new AbortController(); operation.current = controller;
    setBusy(true); setError("");
    try { await work(controller.signal); }
    catch (failure) { if (!controller.signal.aborted) setError(failure instanceof Error ? failure.message : "Exploration request failed."); }
    finally { if (!controller.signal.aborted) setBusy(false); }
  }
  async function show(id: string, signal: AbortSignal) {
    const [next, listed] = await Promise.all([client!.showExploration(projectId, id, signal), client!.listExplorationProposals(projectId, id, signal)]);
    if (signal.aborted) return;
    setExploration(next); setProposals(listed);
  }
  const human = { by, ...(reason.trim() ? { reason: reason.trim() } : {}) };
  const disabled = !client || busy;
  return <Section id="exploration-heading" level={4} variant="plain" title="Exploration">
    <Stack gap={3}>
      <Hint>Read-only agents explore the project in the OS sandbox and propose check recipes, memory and tickets. You accept or reject each proposal; a check becomes a manifest proposal you still confirm.</Hint>
      <TextField label="Areas (comma-separated; all six when empty)" value={areas} onChange={(event) => setAreas(event.target.value)} />
      <Inline gap={2} wrap>
        <Button disabled={disabled} data-capability="explorations.start" onClick={() => void perform(async (signal) => {
          const started = await client!.startExploration(projectId, explorationRequest({ areas: [areas] }), signal);
          if (signal.aborted) return; setExploration(started); setProposals(started.proposals ?? []); setResult(`Started ${started.id}; refresh to follow it.`);
        })}>Start exploration</Button>
        <Button disabled={disabled} data-capability="explorations.list" onClick={() => void perform(async (signal) => {
          const listed = await client!.listExplorations(projectId, signal);
          if (signal.aborted) return;
          if (!listed.length) { setExploration(null); setProposals([]); setResult("No explorations yet."); return; }
          await show(listed[0].id, signal);
        })}>Show the latest exploration</Button>
        {exploration && <Button disabled={disabled} data-capability="explorations.show explorations.proposals" onClick={() => void perform((signal) => show(exploration.id, signal))}>Refresh exploration</Button>}
        {exploration?.active && <Button disabled={disabled} data-capability="explorations.cancel" onClick={() => void perform(async (signal) => {
          const next = await client!.cancelExploration(projectId, exploration.id, signal); if (signal.aborted) return; setExploration(next);
        })}>Cancel exploration</Button>}
      </Inline>
      {error && <ErrorBanner message={error} onDismiss={() => setError("")} />}
      {result && <StatusLine>{result}</StatusLine>}
      {exploration && <>
        <Hint><ShortId value={exploration.id} /> · {exploration.state}{exploration.active ? " · running" : ""}{exploration.reason ? ` · ${exploration.reason}` : ""}</Hint>
        <ListGroup aria-label="Explorers">{exploration.explorers.map((explorer) => <ListRow key={explorer.id} title={`${explorer.repository_id} · ${explorer.area}`} detail={`${explorer.outcome}${explorer.reason ? ` · ${explorer.reason}` : ""}`} />)}</ListGroup>
        <TextField label="Your name" value={by} onChange={(event) => setBy(event.target.value)} required maxLength={200} />
        <Hint>Agent and Roots identities cannot decide proposals.</Hint>
        <TextField label="Decision reason (optional)" value={reason} onChange={(event) => setReason(event.target.value)} />
        <ExplorationProposals proposals={proposals} busy={disabled || !by.trim()}
          onAccept={(proposal) => void perform(async (signal) => {
            const decided = await client!.acceptExplorationProposal(projectId, exploration.id, proposal.id, human, signal);
            if (signal.aborted) return; setResult(`${decided.id}: ${decided.status}`); await show(exploration.id, signal);
          })}
          onReject={(proposal) => void perform(async (signal) => {
            const decided = await client!.rejectExplorationProposal(projectId, exploration.id, proposal.id, human, signal);
            if (signal.aborted) return; setResult(`${decided.id}: ${decided.status}`); await show(exploration.id, signal);
          })} />
      </>}
    </Stack>
  </Section>;
}
