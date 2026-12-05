/**
 * The views of the window, in sidebar order, with the words each page opens with. Titles and
 * descriptions live here, not in the views, so every page is described the same way and the
 * sidebar, the shortcuts and the page template read one source.
 */
export const VIEWS = [
  { id: "home", label: "Home", description: "What needs your attention in the chosen project, and how its checks stand." },
  { id: "board", label: "Tickets", description: "The chosen project's tickets, in the column of their latest plan's state. Select a card to open it." },
  { id: "projects", label: "Projects", description: "Add a repository to plan, implement and review changes. Luuna reads your checkout but never changes it." },
  { id: "orbit", label: "Repositories", description: "Every repository of a project at once: status, one command across all of them, and the sandbox that reaches only them." },
  { id: "sessions", label: "Sessions", description: "The chosen project's runs and your free-form sessions, with live output and the durable event record." },
  { id: "intent", label: "Intent", description: "Why the chosen project exists, in your own words: the ideas you planted, how they link, and what agents propose or ask. Only a person decides." },
  { id: "config", label: "Configuration", description: "The files that tell coding agents how to work in each checkout (AGENTS.md, CLAUDE.md and agent settings), audited, and the repository settings you trust." },
  { id: "settings", label: "Settings", description: "The connected runtime and its environment." },
  { id: "help", label: "Help", description: "How Luuna works, what each status means and where its evidence is kept." },
] as const;

export type View = (typeof VIEWS)[number]["id"];

/** The sidebar's sections, in VIEWS order so the Ctrl+N shortcuts stay stable. */
export const NAV_SECTIONS = [
  { id: "workspace", label: "Workspace", views: ["home", "board", "projects", "orbit", "sessions", "intent", "config"] },
  { id: "general", label: "General", views: ["settings", "help"] },
] as const satisfies ReadonlyArray<{ id: string; label: string; views: readonly View[] }>;

/** The shortcut that selects a view: Ctrl+, for Settings, otherwise Ctrl with the view's position. */
export function viewShortcut(id: View): string {
  return id === "settings" ? "Ctrl+," : `Ctrl+${VIEWS.findIndex((item) => item.id === id) + 1}`;
}

export function viewInfo(id: View) {
  return VIEWS.find((item) => item.id === id)!;
}

/** The view named by the location hash (`#projects`), or Home. */
export function viewFromHash(hash: string): View {
  return VIEWS.find((item) => `#${item.id}` === hash)?.id ?? "home";
}

/**
 * The window's keyboard shortcuts: Ctrl (Command on a Mac) with the view's position, and the
 * platform's own Ctrl+, for Settings. Returns the view a key press selects, or null.
 */
export function viewForShortcut(event: Pick<KeyboardEvent, "key" | "ctrlKey" | "metaKey" | "altKey" | "shiftKey">): View | null {
  if (!(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey) return null;
  if (event.key === ",") return "settings";
  return VIEWS[Number(event.key) - 1]?.id ?? null;
}

/** The connection status line, in the words the sidebar and the smokes use. */
export const CONNECTION_LABEL = { connected: "Local runtime connected", reconnecting: "Reconnecting to runtime", offline: "Local runtime offline" } as const;

/** The banner shown while the runtime is unreachable: its label, and the sentence that follows the outage text. */
export const OUTAGE_LABEL = "Reconnecting";
export const OUTAGE_NOTE = "Runs, candidates and worktrees are durable in the runtime; nothing is lost while Luuna waits.";
