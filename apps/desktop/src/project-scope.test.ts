import { expect, test } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { createElement } from "react";
import { sessionRuns } from "./sessions/Sessions";
import { History } from "./sessions/SessionParts";
import { initialProject } from "./projects/useProjects";

test("Sessions lists the chosen project's runs and free-form sessions, never another project's (ADR 0074)", () => {
  const runs = [
    { id: "a", project_id: "one", metadata: {} },
    { id: "b", project_id: "two", metadata: {} },
    { id: "c", project_id: "demo", metadata: { demo_only: true } },
    // A registered project may be called demo: its runs are a project's, not free-form sessions.
    { id: "d", project_id: "demo", metadata: { kind: "workflow" } },
  ];
  expect(sessionRuns(runs, "one").map((run) => run.id)).toEqual(["a", "c"]);
  expect(sessionRuns(runs, null).map((run) => run.id)).toEqual(["c"]);
  expect(sessionRuns(runs, "demo").map((run) => run.id)).toEqual(["c", "d"]);
});

test("History pages by the runtime's page, so a page with none of the chosen project's runs still reaches older ones", () => {
  const props = { runs: [], selected: null, connected: true, onSelect: () => {}, onRefresh: () => {}, onNewer: () => {}, onOlder: () => {} };
  const html = renderToStaticMarkup(createElement(History, { ...props, newer: true, older: true }));
  expect(html).toMatch(/<button[^>]*>Older sessions<\/button>/);
  expect(html).not.toMatch(/<button[^>]*disabled=""[^>]*>Older sessions/);
  expect(html).toContain("Newer sessions");
  expect(renderToStaticMarkup(createElement(History, { ...props, newer: false, older: false }))).not.toContain("Older sessions");
});

test("the window reopens the project chosen last time while it is still registered, else the first", () => {
  const list = [{ id: "one" }, { id: "two" }];
  expect(initialProject(list, "two")).toBe("two");
  expect(initialProject(list, "gone")).toBe("one");
  expect(initialProject(list, null)).toBe("one");
  expect(initialProject([], "two")).toBeNull();
});
