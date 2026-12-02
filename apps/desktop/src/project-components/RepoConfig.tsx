import { useEffect, useState } from "react";
import { Button, Disclosure, ErrorBanner, FormFooter, Hint, ListGroup, ListRow, Stack, StatusLine } from "@luuna/ui";
import type { LuunaClient, RepoConfigStatus } from "@luuna/api-client";
import { actionFailure } from "../failures";

/** A repository's committed .luuna/config.toml and this developer's trust in it (ADR 0071). Settings that loosen a protection apply only to the exact file trusted here. */
export function RepoConfig({ client, projectId }: { client: LuunaClient | null; projectId: string }) {
  const [status, setStatus] = useState<RepoConfigStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const run = async (label: string, action: (signal: AbortSignal) => Promise<RepoConfigStatus>, controller = new AbortController()) => {
    setBusy(true);
    try {
      const next = await action(controller.signal);
      if (!controller.signal.aborted) { setStatus(next); setError(""); }
    } catch (failure) {
      if (!controller.signal.aborted) setError(actionFailure(label, failure));
    } finally {
      if (!controller.signal.aborted) setBusy(false);
    }
  };
  useEffect(() => {
    if (!client) return;
    const controller = new AbortController();
    void run("Repository settings", (signal) => client.repoConfig(projectId, signal), controller);
    return () => controller.abort();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, projectId]);
  const summary = `Repository settings${status ? ` · agents sandbox ${status.effective.agents_sandbox} · network ${status.effective.network}` : ""}`;
  return <Disclosure className="repo-config" summary={summary}>
    {error && <ErrorBanner message={error} onDismiss={() => setError("")} />}
    {status && status.repositories.length > 0 && <ListGroup aria-label="Repository settings files">{status.repositories.map((repository) => {
      const trustable = Boolean(repository.settings && !repository.trusted && repository.hash);
      const hasDetail = Boolean(repository.problem) || repository.waiting_for_trust.length > 0 || trustable;
      return <ListRow key={repository.repository} className="repo-config-row" titleAs="div"
        title={<StatusLine>
          {repository.repository}: {!repository.present ? "no .luuna/config.toml" : repository.trusted ? "trusted" : "not trusted"}
          {repository.hash ? ` · sha256 ${repository.hash.slice(0, 12)}` : ""}
        </StatusLine>}
        detail={hasDetail ? <Stack gap={1} align="start">
          {repository.problem && <Hint>Ignored: {repository.problem}</Hint>}
          {repository.waiting_for_trust.length > 0 && <Hint>Waits for your trust: {repository.waiting_for_trust.join(", ")}</Hint>}
          {trustable && <Button variant="secondary" disabled={!client || busy}
            data-capability="projects.repoconfig.trust"
            onClick={() => void run("Repository settings trust", (signal) => client!.trustRepoConfig(projectId, repository.repository, repository.hash!, signal))}>
            Trust this file
          </Button>}
        </Stack> : undefined} />;
    })}</ListGroup>}
    <Hint>Anyone who can push to a repository can change its .luuna/config.toml. Settings that make agents safer apply at once; a setting that turns a protection off applies only after you trust that exact file, and any edit needs your trust again.</Hint>
    <FormFooter>
      <Button variant="text" disabled={!client || busy} data-capability="projects.repoconfig.show" onClick={() => void run("Repository settings", (signal) => client!.repoConfig(projectId, signal))}>Reload</Button>
    </FormFooter>
  </Disclosure>;
}
