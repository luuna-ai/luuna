import { expect, test, vi } from "vitest";
import { LuunaClient, approvalPolicyAcknowledgementProblem } from "../src/index";

test("scouting and approval-policy requests use the ADR 0103 routes with encoded identities", async () => {
  const fetcher = vi.fn<typeof fetch>().mockImplementation(() => Promise.resolve(new Response("{}")));
  const client = new LuunaClient("http://localhost:4242", "synthetic-token", fetcher);
  await client.startScouting("ticket/1", { key: "k-1", scouts: 2, cost_usd: 3 });
  await client.getScouting("sc/1");
  await client.cancelScouting("sc/1");
  await client.getApprovalPolicy("project/1");
  await client.setApprovalPolicy("project/1", { expected_revision: 2, acknowledged_by: " Ada ", policy: null });
  await client.approvePlanByPolicy("plan/1");
  expect(fetcher.mock.calls.map(([url, init]) => [String(url), init?.method ?? "GET"])).toEqual([
    ["http://localhost:4242/api/v1/tickets/ticket%2F1/scouting", "POST"],
    ["http://localhost:4242/api/v1/scouting/sc%2F1", "GET"],
    ["http://localhost:4242/api/v1/scouting/sc%2F1/cancel", "POST"],
    ["http://localhost:4242/api/v1/projects/project%2F1/approval-policy", "GET"],
    ["http://localhost:4242/api/v1/projects/project%2F1/approval-policy", "PUT"],
    ["http://localhost:4242/api/v1/plans/plan%2F1/approvals/policy", "POST"],
  ]);
  expect(JSON.parse(String(fetcher.mock.calls[0][1]?.body))).toEqual({ key: "k-1", scouts: 2, cost_usd: 3 });
  expect(JSON.parse(String(fetcher.mock.calls[4][1]?.body))).toEqual({ expected_revision: 2, acknowledged_by: "Ada", policy: null });
  expect(JSON.parse(String(fetcher.mock.calls[5][1]?.body))).toEqual({});
});

test("clients refuse requests the runtime would refuse", () => {
  const client = new LuunaClient("http://localhost:4242", "t", vi.fn<typeof fetch>());
  expect(() => client.startScouting("t", { key: "k", scouts: 5 })).toThrow(/1 to 4/);
  expect(() => client.startScouting("t", { key: "k", cost_usd: 16 })).toThrow(/15/);
  expect(() => client.setApprovalPolicy("p", { expected_revision: 0, acknowledged_by: "agent:x", policy: null })).toThrow(/person/);
  expect(approvalPolicyAcknowledgementProblem("  ")).toMatch(/Type your name/);
  expect(approvalPolicyAcknowledgementProblem("policy:abc")).not.toBeNull();
  expect(approvalPolicyAcknowledgementProblem("Ada")).toBeNull();
});
