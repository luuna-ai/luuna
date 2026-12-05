import { useState } from "react";
import type { ProjectRecord } from "@luuna/api-client";
import { ConfirmDialog, SelectField } from "@luuna/ui";

/** The value of the "choose a project" entry, shown while no project is open. */
const NONE = "";

/** The switcher's entries: the registered projects by name, after a prompt while none is open. */
export function switcherOptions(projects: ProjectRecord[], current: string | null) {
  const listed = projects.map((project) => ({ value: project.id, label: project.name }));
  if (!projects.length) return [{ value: NONE, label: "No projects yet" }];
  return current && projects.some((project) => project.id === current) ? listed : [{ value: NONE, label: "Choose a project" }, ...listed];
}

/** What switching keeps and drops, in plain words (ADR 0096). */
export function switchConsequence(from: string, to: string): string {
  return `${from}'s tickets, memory, prompts and intent are already saved in its .luuna/ store, and its runs, plans and evidence are saved by the runtime; runs still going keep running. `
    + `This window then shows only ${to}. Anything typed into a form here and not yet submitted is not kept. Switch back at any time from this menu.`;
}

/**
 * The project switcher in the top-left corner on every view (owner feedback D1). It shows the
 * project open in Projects and opens another one there; it lists what the Projects view read.
 * Moving from one open project to another asks first and says what is kept (ADR 0096); opening
 * the first project does not.
 */
export function ProjectSwitcher({ projects, current, disabled, onOpen }: { projects: ProjectRecord[]; current: string | null; disabled: boolean; onOpen: (projectId: string) => void }) {
  const value = current && projects.some((project) => project.id === current) ? current : NONE;
  const [pending, setPending] = useState<ProjectRecord | null>(null);
  const open = projects.find((project) => project.id === value);
  const choose = (id: string) => {
    if (!id) return;
    const target = projects.find((project) => project.id === id);
    if (open && target && target.id !== open.id) setPending(target);
    else onOpen(id);
  };
  return <>
    <SelectField label="Project" labelClassName="project-switcher" value={value} disabled={disabled || !projects.length}
      options={switcherOptions(projects, current)} onChange={(event) => choose(event.target.value)} />
    <ConfirmDialog open={pending !== null} tone="neutral" title={pending ? `Switch to ${pending.name}?` : "Switch project"}
      consequence={open && pending ? switchConsequence(open.name, pending.name) : ""} confirmLabel={pending ? `Open ${pending.name}` : "Open"} cancelLabel={open ? `Stay on ${open.name}` : "Cancel"}
      onClose={() => setPending(null)} onConfirm={() => { if (pending) onOpen(pending.id); setPending(null); }} />
  </>;
}
