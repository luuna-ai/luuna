import { useEffect, useState } from "react";
import type { BaselineEvidence, HomeBlocker, HomeSummary, LuunaClient, ProjectView, RunRecord, Ticket } from "@luuna/api-client";
import { homeSummary, stopReason } from "@luuna/api-client";
import { boundedMap } from "./Workflows";
import { describeFailure } from "./failures";
import { baselineTone, manifestTone, runTone, Actions, Button, copyText, EmptyState, ErrorBanner, Grid, Id, ListGroup, ListRow, Loading, Meta, MetricCard, Page, ReasonNote, Section, Stack, StatusBadge, Surface, useNotify, VisuallyHidden, ShortId } from "@luuna/ui";
import { viewInfo } from "./content/views";
import type { View } from "./content/views";

/** Where a Home control sends the developer: the project's panel, its ticket form, or one ticket. */
export interface OpenRequest { projectId: string; ticketId?: string; ticketForm?: boolean }

/**
 * One read of everything the Home summary projects (docs/09-experience.md) for the chosen project
 * (ADR 0074): its view (with its testing-setup offers), its recorded baselines and tickets, and its
 * runs. The runtime's records are projected by `homeSummary`, the same projection `lu home` prints.
 */
export async function readHome(client: Pick<LuunaClient, "listProjects" | "project" | "listBaselines" | "listTickets" | "listRuns"> & Partial<Pick<LuunaClient, "eventPage">>, projectId: string, signal: AbortSignal): Promise<HomeSummary> {
  const [listed, runs] = await Promise.all([client.listProjects(signal), client.listRuns(signal)]);
  const projects = listed.filter((project) => project.id === projectId);
  const details = await boundedMap(projects, (project) => Promise.all([client.project(project.id, signal), client.listBaselines(project.id, signal), client.listTickets(project.id, signal)]));
  const views: ProjectView[] = details.map(([view]) => view);
  const baselines: Record<string, BaselineEvidence[]> = Object.fromEntries(details.map(([view, recorded]) => [view.project.id, recorded]));
  const tickets: Record<string, Ticket[]> = Object.fromEntries(details.map(([view, , listed]) => [view.project.id, listed]));
  const summary = homeSummary({ projects: views, baselines, tickets, runs: (runs as RunRecord[]).filter((run) => run.project_id === projectId) });
  return explainBlockers(client, summary, signal);
}

/**
 * Why each stopped workflow stopped, from its newest events (ADR 0075). Best effort: a blocker
 * whose events cannot be read keeps its summary line, so Home never fails on one broken record.
 */
async function explainBlockers(client: Partial<Pick<LuunaClient, "eventPage">>, summary: HomeSummary, signal: AbortSignal): Promise<HomeSummary> {
  const eventPage = client.eventPage?.bind(client);
  if (!eventPage) return summary;
  const blockers = await Promise.all(summary.blockers.map(async (blocker, index) => {
    if (!blocker.run_id || index >= 12) return blocker;
    try {
      const reason = stopReason(await eventPage(blocker.run_id, 0, Number.MAX_SAFE_INTEGER, signal));
      return reason ? { ...blocker, reason } : blocker;
    } catch {
      return blocker;
    }
  }));
  return { ...summary, blockers };
}

/** Shown until a project is chosen: every view shows one project's records, never all of them. */
export function ChooseProject({ onAddProject }: { onAddProject?: () => void }) {
  return <EmptyState boxed title="Choose a project" action={onAddProject && <Button variant="primary" onClick={onAddProject}>Open Projects</Button>}>Pick a project with the Project switcher at the top. Luuna then shows only that project's tickets, memory, prompts and runs.</EmptyState>;
}

function blockerTone(blocker: HomeBlocker) {
  return blocker.kind === "prerequisite" || !blocker.state ? "attention" : runTone[blocker.state];
}

type Summary = { summary: HomeSummary; busy: boolean; onOpen: (request: OpenRequest) => void; onDismiss?: (runId: string) => void };

/** What waits on the developer: testing-setup offers and workflows that stopped. */
function Blockers({ summary, busy, onOpen, onDismiss }: Summary) {
  const count = summary.blockers.length;
  return <Section id="home-waiting" variant="plain" title={<>Waiting on you{count > 0 && <Meta> {count}</Meta>}</>}>
    {count > 0 ? <ListGroup className="home-blockers" aria-label="Blockers waiting on you">{summary.blockers.map((blocker, index) => {
      const tone = blockerTone(blocker);
      return <ListRow key={`${blocker.project_id}-${blocker.run_id ?? blocker.repository_id ?? index}`} className="home-blocker"
        leading={<StatusBadge tone={tone}>{blocker.state ? blocker.state.replace(/_/g, " ") : "testing setup"}</StatusBadge>}
        title={blocker.title}
        meta={<>{blocker.project_id}{blocker.run_id && <> · workflow <ShortId value={blocker.run_id} kind="workflow" /></>}{blocker.repository_id && <> · repository <Id>{blocker.repository_id}</Id></>}</>}
        detail={<Stack gap={1}>
          <ReasonNote tone={tone} reason={blocker.reason ? `${blocker.detail}: ${blocker.reason}` : blocker.detail} />
          {blocker.next && <Meta>{blocker.next}</Meta>}
        </Stack>}
        trailing={<>
          <Button variant="text" disabled={busy} aria-label={`Open ${blocker.title}`} onClick={() => onOpen({ projectId: blocker.project_id, ticketId: blocker.ticket_id })}>Open</Button>
          {blocker.run_id && onDismiss && <Button variant="text" disabled={busy} data-capability="runs.dismiss" aria-label={`Dismiss ${blocker.title}`} onClick={() => onDismiss(blocker.run_id!)}>Dismiss</Button>}
        </>} />;
    })}</ListGroup> : <EmptyState>Nothing is waiting on you.</EmptyState>}
    {(summary.dismissed ?? 0) > 0 && <Meta>{summary.dismissed} dismissed workflow(s) hidden; Workflows still lists them.</Meta>}
  </Section>;
}

/** The chosen project with its validation health: the latest baseline per repository. */
function ProjectHealth({ summary, busy, onOpen }: Summary) {
  const notify = useNotify();
  return <Section id="home-projects-heading" variant="plain" title="Validation health">
    <ListGroup className="home-projects" aria-label="Projects and validation health">{summary.projects.map((project) => <ListRow key={project.id} className="home-project"
      title={project.name}
      meta={<><StatusBadge tone={manifestTone(project.revision)}>{project.revision > 0 ? `manifest r${project.revision}` : "unconfirmed"}</StatusBadge> <Id>{project.id}</Id> · {project.tickets} ticket(s) · {project.active_workflows} active workflow(s)</>}
      menuLabel={`Actions for ${project.name}`}
      commands={() => [
        { label: "Open project", onSelect: () => onOpen({ projectId: project.id }), disabled: busy },
        { label: "New ticket", onSelect: () => onOpen({ projectId: project.id, ticketForm: true }), disabled: busy || project.revision === 0 },
        { label: "Copy project ID", group: true, onSelect: () => void copyText(project.id).then(() => notify("Project ID copied")) },
      ]}
      detail={<Stack gap={2}>
        <ListGroup aria-label={`Validation health of ${project.name}`}>{project.repositories.map((repository) => <ListRow key={repository.repository_id}
          title={<Id>{repository.repository_id}</Id>}
          meta={repository.baseline && <>manifest r{repository.baseline.manifest_revision} · commit <Id>{repository.baseline.commit.slice(0, 12)}</Id></>}
          trailing={<>
            {repository.baseline ? <StatusBadge tone={baselineTone[repository.baseline.status]}>{repository.baseline.status}</StatusBadge> : <StatusBadge tone="attention">no baseline</StatusBadge>}
            {repository.prerequisite && <StatusBadge tone="attention">testing setup needed</StatusBadge>}
          </>} />)}</ListGroup>
        <Actions>
          <Button disabled={busy} onClick={() => onOpen({ projectId: project.id })}>Open {project.name}</Button>
          <Button variant="text" disabled={busy || project.revision === 0} aria-label={`New ticket in ${project.name}`} onClick={() => onOpen({ projectId: project.id, ticketForm: true })}>New ticket</Button>
        </Actions>
      </Stack>} />)}</ListGroup>
  </Section>;
}

/** The summary as rendered; pure, so a fixture summary renders without a runtime. */
export function HomeSummaryView({ summary, busy, onOpen, onDismiss, onAddProject }: Summary & { onAddProject?: () => void }) {
  if (summary.projects.length === 0) {
    return <EmptyState boxed title="No projects yet" action={onAddProject && <Button variant="primary" onClick={onAddProject}>Add a project…</Button>}>Add a repository in Projects to get started.</EmptyState>;
  }
  const sum = (pick: (project: HomeSummary["projects"][number]) => number) => summary.projects.reduce((total, project) => total + pick(project), 0);
  return <>
    <Surface level="muted" padded className="home-metrics">
      <Grid cols={{ base: 3, compact: 2 }} gap={4} role="group" aria-label="Home summary counts">
        <MetricCard label="Waiting on you" value={summary.blockers.length} />
        <MetricCard label="Tickets" value={sum((project) => project.tickets)} />
        <MetricCard label="Active workflows" value={sum((project) => project.active_workflows)} />
      </Grid>
    </Surface>
    <Blockers summary={summary} busy={busy} onOpen={onOpen} onDismiss={onDismiss} />
    <ProjectHealth summary={summary} busy={busy} onOpen={onOpen} />
  </>;
}

/**
 * The Home summary of docs/09-experience.md (ADR 0027 point 4): projects, validation health (the
 * latest baseline per repository), blockers (testing-setup prerequisites and workflows that wait
 * on the developer) and the create-ticket shortcut. A projection only: every control opens the
 * existing Projects panel, where the cataloged actions live.
 */
export function Home({ client, projectId, connectionEpoch = 0, refreshEpoch = 0, onOpen, onNavigate }: { client: LuunaClient | null; projectId: string | null; connectionEpoch?: number; refreshEpoch?: number; onOpen: (request: OpenRequest) => void; onNavigate?: (view: View) => void }) {
  const [summary, setSummary] = useState<HomeSummary | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [tick, setTick] = useState(0);
  const info = viewInfo("home");

  useEffect(() => {
    setSummary(null);
    setError("");
    if (!client || !projectId) return;
    const controller = new AbortController();
    setBusy(true);
    readHome(client, projectId, controller.signal).then((next) => {
      if (controller.signal.aborted) return;
      setSummary(next);
      setError("");
    }).catch((failure) => {
      if (!controller.signal.aborted) setError(describeFailure(failure));
    }).finally(() => { if (!controller.signal.aborted) setBusy(false); });
    return () => controller.abort();
  }, [client, projectId, connectionEpoch, refreshEpoch, tick]);

  // A stopped workflow is set aside, never deleted: its records stay and it can still be repaired (ADR 0075).
  const dismiss = (runId: string) => {
    if (!client) return;
    setBusy(true);
    client.dismissRun(runId).then(() => setTick((value) => value + 1)).catch((failure) => {
      setError(describeFailure(failure));
      setBusy(false);
    });
  };
  const refresh = <Button variant="text" disabled={!client || !projectId || busy} onClick={() => setTick((value) => value + 1)}>Refresh<VisuallyHidden> Home</VisuallyHidden></Button>;
  return <Page id="home" title={info.label} description={info.description} actions={refresh} className="home-panel" data-surface="home">
    {error && <ErrorBanner message={error} onDismiss={() => setError("")} />}
    {client && !projectId ? <ChooseProject onAddProject={onNavigate && (() => onNavigate("projects"))} />
      : client ? summary ? <HomeSummaryView summary={summary} busy={busy} onOpen={onOpen} onDismiss={dismiss} onAddProject={onNavigate && (() => onNavigate("projects"))} />
      : !error && <Loading label="Reading the runtime's projects, baselines and workflows…" />
      : <EmptyState boxed>Connect to the runtime to see your projects, their validation health and blockers.</EmptyState>}
  </Page>;
}
