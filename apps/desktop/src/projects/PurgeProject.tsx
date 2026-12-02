import { useState } from "react";
import type { ProjectPurgeResult, ProjectView } from "@luuna/api-client";
import { Button, Disclosure, Form, FormFooter, TextField, submitted } from "@luuna/ui";

/** The notice after a purge (ADR 0087): where the backup is, and what it left alone. */
export function purgeNotice(result: ProjectPurgeResult): string {
  const parts = [`Purged ${result.purged}: its records are deleted for good. A backup of everything deleted is in ${result.backup}.`];
  for (const checkout of result.kept_checkouts) parts.push(`Not touched: ${checkout.repository_id} at ${checkout.local_path}.`);
  if (result.repository_store) parts.push(`Tickets, memory and prompts in ${result.repository_store.local_path}/.luuna stay there.`);
  return parts.join(" ");
}

/**
 * Deletes the selected project's records for good (ADR 0087), unlike removal, which keeps them.
 * The runtime writes a backup of everything it deletes first and never touches the registered
 * checkouts. The button stays disabled until the project's ID is typed, and that ID is what the
 * request restates as its confirmation. Rendered per selected project (keyed by it), so the typed
 * ID starts empty for each project.
 */
export function PurgeProject({ view, busy, onPurge }: { view: ProjectView; busy: boolean; onPurge: () => Promise<boolean> }) {
  const [typed, setTyped] = useState("");
  const id = view.project.id;
  const confirmed = typed.trim() === id;

  async function purge() {
    if (!confirmed) return;
    if (!(await onPurge())) return;
    setTyped("");
  }

  return <Disclosure className="purge-project" summary="Delete project records">
    <Form onSubmit={submitted(() => void purge())} className="purge-project-form" disabled={busy}>
      <TextField label={`Type ${id} to delete its records for good`} value={typed} onChange={(event) => setTyped(event.target.value)} mono autoComplete="off" />
      <FormFooter hint="Deletes its tickets, runs, evidence and history, and its ID and folders become free. A backup of everything deleted is written to the data folder's backups first. Its registered checkouts and their .luuna stores are not touched. Refused while a run of the project is working. A removed project can be purged with lu remove-project <project> --purge --confirm.">
        <Button variant="danger" submit disabled={!confirmed} data-capability="projects.remove">Delete project records</Button>
      </FormFooter>
    </Form>
  </Disclosure>;
}
