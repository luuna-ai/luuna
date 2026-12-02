import { expect, test } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { boardProjection } from "@luuna/api-client";
import type { RunRecord, Ticket } from "@luuna/api-client";
import { BoardView } from "./Board";

const ticket = (revision: number): Ticket => ({ schema_version: "0.1", id: "t1", project_id: "one", revision, source: "luuna_sqlite_temporary", title: "Greeting", intent: "", acceptance_criteria: [], repository_ids: ["app"], created_at: "", updated_at: "" });
const approved: RunRecord = { id: "run-1", project_id: "one", state: "approved", revision: 2, metadata: { kind: "workflow", ticket_id: "t1", plan_id: "plan-1", plan_revision: 1, ticket_revision: 1 }, created_at: "", updated_at: "1" };

test("a plan made for an earlier ticket revision shows as a stale plan in Discovery / plan", () => {
  const stale = boardProjection({ projects: [], tickets: [ticket(2)], runs: [approved] });
  expect(stale.columns.find(({ column }) => column.id === "plan")!.cards.map((card) => card.ticket_id)).toEqual(["t1"]);
  expect(renderToStaticMarkup(<BoardView projection={stale} busy={false} onOpen={() => {}} />)).toContain(">stale plan</span>");
  const current = boardProjection({ projects: [], tickets: [ticket(1)], runs: [approved] });
  expect(current.columns.find(({ column }) => column.id === "implementation")!.cards).toHaveLength(1);
  expect(renderToStaticMarkup(<BoardView projection={current} busy={false} onOpen={() => {}} />)).not.toContain(">stale plan</span>");
});
