import type { Runtime } from "../shell/useRuntime";
import { describeFailure } from "../failures";
import { viewInfo } from "../content/views";
import { Box, Page } from "@luuna/ui";
import { HISTORY_LIMIT } from "../shell/runtime";
import { EventPanel, History, StartSession } from "./SessionParts";
import { useSessionReplay } from "./useSessionReplay";

/** A free-form session (started here from a prompt): the runtime marks its metadata `demo_only`. */
export function isFreeSession(run: { metadata?: { [key: string]: unknown } }): boolean {
  return run.metadata?.demo_only === true;
}

/** The runs the Sessions view lists (ADR 0074): the chosen project's, and free-form sessions, never another project's. */
export function sessionRuns<T extends { project_id: string; metadata?: { [key: string]: unknown } }>(runs: T[], projectId: string | null): T[] {
  return runs.filter((run) => isFreeSession(run) || (projectId !== null && run.project_id === projectId));
}

/** The Sessions view: run history beside the start form and the selected session's events. */
export function Sessions({ runtime, projectId }: { runtime: Runtime; projectId: string | null }) {
  const { client, runs: everyRun, selected, setSelected, setRuns, busy, live, setLive, refresh, reload, perform, history } = runtime;
  const runs = sessionRuns(everyRun, projectId);
  const { events, output, candidateActive } = useSessionReplay(client, selected, runs, refresh, setLive);
  const active = runs.find((run) => run.id === selected);
  const info = viewInfo("sessions");

  function start(request: { prompt: string; provider?: string; model?: string }, done: () => void) {
    if (!client) return;
    void perform(async (signal) => {
      const run = await client.startRun(request, signal);
      if (signal.aborted) return;
      history.reset();
      reload();
      setRuns((previous) => [run, ...previous.filter((item) => item.id !== run.id)].slice(0, 200));
      setSelected(run.id);
      done();
    }, describeFailure);
  }

  function cancel() {
    if (!client || !active) return;
    void perform(async (signal) => {
      const run = await client.cancelRun(active.id, signal);
      if (!signal.aborted) setRuns((previous) => previous.map((item) => item.id === run.id ? run : item));
    }, describeFailure);
  }

  return <Page id="sessions" title={info.label} description={info.description} className="sessions-panel">
    <Box className="workspace">
      <History runs={runs} selected={selected} connected={client !== null} newer={history.newer} older={everyRun.length >= HISTORY_LIMIT} onSelect={setSelected} onRefresh={reload}
        onNewer={history.showNewer} onOlder={() => history.showOlder(everyRun[everyRun.length - 1].id)} />
      <Box className="main-column">
        <StartSession disabled={!client || busy} onStart={start} />
        <EventPanel client={client} active={active} events={events} output={output} live={live} candidateActive={candidateActive} busy={busy} onCancel={cancel} />
      </Box>
    </Box>
  </Page>;
}
