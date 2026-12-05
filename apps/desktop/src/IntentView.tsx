import type { LuunaClient } from "@luuna/api-client";
import { EmptyState, Page } from "@luuna/ui";
import { viewInfo } from "./content/views";
import type { View } from "./content/views";
import { ChooseProject } from "./Home";
import { IntentPanel } from "./project-components/Intent";

/**
 * Intent (formerly Roots, ADR 0080) as its own view, so a project's purpose is one click away
 * instead of inside Projects. The panel and every decision are the same; the runtime decides.
 */
export function IntentView({ client, projectId, onNavigate }: { client: LuunaClient | null; projectId: string | null; onNavigate?: (view: View) => void }) {
  const info = viewInfo("intent");
  return <Page id="intent" title={info.label} description={info.description}>
    {!client ? <EmptyState boxed>Connect to the runtime to read a project's intent.</EmptyState>
      : !projectId ? <ChooseProject onAddProject={onNavigate && (() => onNavigate("projects"))} />
        : <IntentPanel key={projectId} client={client} projectId={projectId} />}
  </Page>;
}
