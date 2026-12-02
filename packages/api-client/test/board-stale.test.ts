import { expect, test } from "vitest";
import type { RunRecord, RunState, Ticket } from "../src/index";
import { boardProjection, isStalePlan } from "../src/projections";

const ticket = (revision: number): Ticket => ({ schema_version: "0.1", id: "t1", project_id: "p", revision, source: "luuna_sqlite_temporary", title: "Greeting", intent: "", acceptance_criteria: [], repository_ids: ["app"], created_at: "", updated_at: "" });
const run = (state: RunState, ticket_revision?: number): RunRecord => ({ id: "r1", project_id: "p", state, revision: 2, metadata: { kind: "workflow", ticket_id: "t1", plan_id: "plan-1", plan_revision: 1, ...(ticket_revision !== undefined && { ticket_revision }) }, created_at: "", updated_at: "1" });
const card = (state: RunState, planned: number | undefined, current = 2) => boardProjection({ projects: [], tickets: [ticket(current)], runs: [run(state, planned)] }).columns.flatMap(({ cards }) => cards)[0];

test("a plan made for an earlier ticket revision is stale and waits for a new plan", () => {
  for (const state of ["approved", "plan_ready"] as const) {
    const stale = card(state, 1);
    expect(stale.column, state).toBe("plan");
    expect(stale.stale, state).toBe(true);
    expect(stale.state).toBe(state);
  }
});

test("a current plan, a plan without a recorded revision and working states keep their columns", () => {
  expect(card("approved", 2)).toMatchObject({ column: "implementation" });
  expect(card("approved", 2).stale).toBeUndefined();
  expect(card("plan_ready", 2).column).toBe("approval");
  expect(card("approved", undefined)).toMatchObject({ column: "implementation" });
  expect(card("approved", undefined).stale).toBeUndefined();
  expect(card("implementing", 1)).toMatchObject({ column: "implementation" });
  expect(card("implementing", 1).stale).toBeUndefined();
  const cancelled = card("cancelled", 1);
  expect(cancelled.column).toBe("plan");
  expect(cancelled.stale).toBeUndefined();
});

test("isStalePlan needs two numeric revisions that differ", () => {
  expect(isStalePlan(run("approved", 1), ticket(2))).toBe(true);
  expect(isStalePlan(run("approved", 2), ticket(2))).toBe(false);
  expect(isStalePlan(run("approved"), ticket(2))).toBe(false);
  expect(isStalePlan(run("approved", 1), {} as Ticket)).toBe(false);
  expect(isStalePlan(run("validating", 1), ticket(2))).toBe(false);
});
