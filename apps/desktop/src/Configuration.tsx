import { useEffect, useState } from "react";
import type { AgentFile, AgentFilesStatus, LuunaClient } from "@luuna/api-client";
import { Button, CodeBlock, Disclosure, EmptyState, ErrorBanner, Hint, ListGroup, ListRow, Loading, Page, Section, Stack, StatusBadge } from "@luuna/ui";
import { viewInfo } from "./content/views";
import type { View } from "./content/views";
import { ChooseProject } from "./Home";
import { actionFailure } from "./failures";
import { RepoConfig } from "./project-components/RepoConfig";

/** A finding reads as a word-sized mark and a sentence (ADR 0033: status is a word plus a shape). */
const FINDING_MARK = { ok: "✓", info: "·", warning: "!" } as const;

function fileState(file: AgentFile): { tone: "success" | "neutral" | "attention"; label: string } {
  if (file.findings.some((finding) => finding.level === "warning")) return { tone: "attention", label: "needs a fix" };
  if (!file.present) return { tone: "neutral", label: "missing" };
  if (file.findings.some((finding) => finding.level === "ok")) return { tone: "success", label: "good" };
  return { tone: "neutral", label: "present" };
}

/** One agent instruction file: what it is for, what to fix, and its text (redacted by the runtime). */
function AgentFileRow({ file }: { file: AgentFile }) {
  const state = fileState(file);
  return <ListRow titleAs="div" className="agent-file"
    title={<>{file.path} <StatusBadge tone={state.tone}>{state.label}</StatusBadge></>}
    detail={<Stack gap={1} align="start">
      <Hint>{file.purpose}{file.present && !file.link ? ` · ${file.bytes} bytes${file.hash ? ` · sha256 ${file.hash.slice(0, 12)}` : ""}` : ""}{file.link ? ` · links to ${file.link}` : ""}</Hint>
      {file.findings.map((finding) => <Hint key={finding.text}>{FINDING_MARK[finding.level]} {finding.text}</Hint>)}
      {file.content !== null && <Disclosure section={false} summary={`Show ${file.path}`}>
        <CodeBlock label={`${file.path} contents`}>{file.content}</CodeBlock>
      </Disclosure>}
    </Stack>} />;
}

/**
 * Configuration (ADR 0098): view and audit the files that instruct coding agents in every
 * checkout, and the committed repository settings with their trust (ADR 0071). The window reads;
 * editing happens in the developer's editor or in the terminal workbench (9, Enter).
 */
export function Configuration({ client, projectId, connectionEpoch = 0, refreshEpoch = 0, onNavigate }: { client: LuunaClient | null; projectId: string | null; connectionEpoch?: number; refreshEpoch?: number; onNavigate?: (view: View) => void }) {
  const info = viewInfo("config");
  const [status, setStatus] = useState<AgentFilesStatus | null>(null);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);
  const [reload, setReload] = useState(0);
  useEffect(() => {
    setStatus(null);
    if (!client || !projectId) return;
    const controller = new AbortController();
    setLoading(true);
    client.agentFiles(projectId, controller.signal)
      .then((next) => { if (!controller.signal.aborted) { setStatus(next); setError(""); } })
      .catch((failure) => { if (!controller.signal.aborted) setError(actionFailure("Agent instructions", failure)); })
      .finally(() => { if (!controller.signal.aborted) setLoading(false); });
    return () => controller.abort();
  }, [client, projectId, connectionEpoch, refreshEpoch, reload]);
  const actions = <Button variant="text" disabled={!client || !projectId || loading} data-capability="projects.agentfiles.show" onClick={() => setReload((n) => n + 1)}>Re-audit</Button>;
  return <Page id="config" title={info.label} description={info.description} actions={actions}>
    {error && <ErrorBanner message={error} onDismiss={() => setError("")} />}
    {!client ? <EmptyState boxed>Connect to the runtime to audit a project's agent instructions.</EmptyState>
      : !projectId ? <ChooseProject onAddProject={onNavigate && (() => onNavigate("projects"))} />
        : <>
          <Section id="agent-files-heading" title="Agent instructions" description={status ? (status.warnings ? `${status.warnings} thing(s) to fix across the checkouts.` : "Nothing to fix.") : undefined}>
            {!status ? <Loading label="Reading each checkout's agent instructions…" rows={3} />
              : <Stack gap={3}>
                {status.repositories.map((repository) => <Section key={repository.repository} id={`agent-files-${repository.repository}`} level={4} variant="plain" title={`${repository.repository} · ${repository.local_path}`}>
                  {!repository.checkout_found ? <Hint>The checkout is not on this computer.</Hint>
                    : <ListGroup aria-label={`${repository.repository} agent instruction files`}>{repository.files.map((file) => <AgentFileRow key={file.path} file={file} />)}</ListGroup>}
                </Section>)}
                <Hint>Edit these files in your editor, or in the terminal workbench (lu, then 9 and Enter); Luuna audits them again when you come back. Shown text has credentials removed.</Hint>
              </Stack>}
          </Section>
          <RepoConfig key={projectId} client={client} projectId={projectId} />
        </>}
  </Page>;
}
