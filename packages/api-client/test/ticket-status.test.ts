import { describe, expect, it, vi } from "vitest";
import { LuunaClient, MAX_TICKET_STATUS_REASON_BYTES, boardProjection, homeSummary, isClosedTicket } from "../src/index";
import type { ProjectView, RunRecord, Ticket } from "../src/index";

// Closing, reopening and reconciling every ticket (ADR 0082), and the projections that leave closed tickets out.

describe("ticket status actions", () => {
  it("sends the revision and the trimmed reason, and posts reconcile-all with no body", async () => {
    const fetcher = vi.fn<typeof fetch>().mockImplementation(() => Promise.resolve(new Response("{}")));
    const client = new LuunaClient("http://localhost:4242", "private-token", fetcher);
    const signal = new AbortController().signal;
    await client.closeTicket("ticket/one", { expected_revision: 3, reason: "  Shipped  " }, signal);
    await client.reopenTicket("ticket/one", { expected_revision: 4, reason: "   " }, signal);
    await client.reopenTicket("ticket/one", { expected_revision: 5 }, signal);
    await client.reconcileTickets("project/one", signal);
    expect(fetcher.mock.calls.map(([url, init]) => [String(url), init?.method ?? "GET", init?.body])).toEqual([
      ["http://localhost:4242/api/v1/tickets/ticket%2Fone/close", "POST", JSON.stringify({ expected_revision: 3, reason: "Shipped" })],
      ["http://localhost:4242/api/v1/tickets/ticket%2Fone/reopen", "POST", JSON.stringify({ expected_revision: 4 })],
      ["http://localhost:4242/api/v1/tickets/ticket%2Fone/reopen", "POST", JSON.stringify({ expected_revision: 5 })],
      ["http://localhost:4242/api/v1/projects/project%2Fone/tickets/reconcile", "POST", undefined],
    ]);
    for (const [, init] of fetcher.mock.calls) {
      expect(new Headers(init?.headers).get("Authorization")).toBe("Bearer private-token");
      expect(init?.signal).toBe(signal);
    }
  });

  it("refuses a bad revision or an over-long reason before sending", async () => {
    const fetcher = vi.fn<typeof fetch>().mockImplementation(() => Promise.resolve(new Response("{}")));
    const client = new LuunaClient("http://localhost:4242", "t", fetcher);
    expect(() => client.closeTicket("t", { expected_revision: 0 })).toThrow("Invalid ticket revision");
    expect(() => client.reopenTicket("t", { expected_revision: 1.5 })).toThrow("Invalid ticket revision");
    expect(() => client.closeTicket("t", { expected_revision: 1, reason: "é".repeat(MAX_TICKET_STATUS_REASON_BYTES / 2 + 1) })).toThrow(`at most ${MAX_TICKET_STATUS_REASON_BYTES}`);
    expect(fetcher).not.toHaveBeenCalled();
    await client.closeTicket("t", { expected_revision: 1, reason: "é".repeat(MAX_TICKET_STATUS_REASON_BYTES / 2) });
    expect(fetcher).toHaveBeenCalledTimes(1);
  });
});

const ticket = (id: string, status?: Ticket["status"]): Ticket => ({ schema_version: "0.1", id, project_id: "p", revision: 2, source: "missions", title: `Ticket ${id}`, intent: "i", acceptance_criteria: ["c"], repository_ids: ["app"], created_at: "", updated_at: "", ...(status && { status }) });
const view = { project: { id: "p", name: "P", revision: 1 }, repositories: [], manifest: null } as unknown as ProjectView;
const failed: RunRecord = { id: "run-c", project_id: "p", state: "failed", revision: 1, metadata: { kind: "workflow", ticket_id: "c", plan_revision: 1 }, created_at: "", updated_at: "" };
const tickets = [ticket("a"), ticket("b", "blocked"), ticket("c", "closed")];

describe("closed tickets in the projections", () => {
  it("tells a closed ticket apart", () => {
    expect(tickets.map(isClosedTicket)).toEqual([false, false, true]);
  });

  it("leaves closed tickets off the board unless asked, and shows a status that is not open", () => {
    const cards = (includeClosed?: boolean) => boardProjection({ projects: [view], tickets, runs: [failed], includeClosed }).columns.flatMap((column) => column.cards);
    expect(cards().map((card) => [card.ticket_id, card.status])).toEqual([["a", undefined], ["b", "blocked"]]);
    expect(cards().every((card) => !("status" in card) || card.status !== "open")).toBe(true);
    const all = cards(true);
    expect(all.map((card) => card.ticket_id)).toEqual(["a", "b", "c"]);
    expect(all.find((card) => card.ticket_id === "c")).toMatchObject({ status: "closed", column: "plan", run_id: "run-c" });
  });

  it("counts only tickets that are not closed on Home, and hides a closed ticket's stopped workflow, unless asked", () => {
    const home = homeSummary({ projects: [view], baselines: {}, tickets: { p: tickets }, runs: [failed] });
    expect(home.projects[0].tickets).toBe(2);
    expect(home.blockers).toEqual([]);
    const all = homeSummary({ projects: [view], baselines: {}, tickets: { p: tickets }, runs: [failed], includeClosed: true });
    expect(all.projects[0].tickets).toBe(3);
    expect(all.blockers.map((blocker) => blocker.ticket_id)).toEqual(["c"]);
  });
});
