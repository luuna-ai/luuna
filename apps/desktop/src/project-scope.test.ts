import { expect, test } from "vitest";
import { FREE_SESSION_PROJECT, sessionRuns } from "./sessions/Sessions";
import { initialProject } from "./projects/useProjects";

test("Sessions lists the chosen project's runs and free-form sessions, never another project's (ADR 0074)", () => {
  const runs = [{ id: "a", project_id: "one" }, { id: "b", project_id: "two" }, { id: "c", project_id: FREE_SESSION_PROJECT }];
  expect(sessionRuns(runs, "one").map((run) => run.id)).toEqual(["a", "c"]);
  expect(sessionRuns(runs, null).map((run) => run.id)).toEqual(["c"]);
});

test("the window reopens the project chosen last time while it is still registered, else the first", () => {
  const list = [{ id: "one" }, { id: "two" }];
  expect(initialProject(list, "two")).toBe("two");
  expect(initialProject(list, "gone")).toBe("one");
  expect(initialProject(list, null)).toBe("one");
  expect(initialProject([], "two")).toBeNull();
});
