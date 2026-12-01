import { expect, test, vi } from "vitest";
import { EXPLORATION_AREAS, LuunaClient, explorationRequest } from "../src/index";

test("exploration requests preserve authorization, cancellation and encoded resource identities", async () => {
  const fetcher = vi.fn<typeof fetch>().mockImplementation(() => Promise.resolve(new Response("{}")));
  const client = new LuunaClient("http://localhost:4242", "synthetic-token", fetcher);
  const signal = new AbortController().signal;
  await client.startExploration("project/one", { areas: ["testing"] }, signal);
  await client.listExplorations("project/one", signal);
  await client.showExploration("project/one", "exploration/one", signal);
  await client.listExplorationProposals("project/one", "exploration/one", signal);
  await client.cancelExploration("project/one", "exploration/one", signal);
  await client.acceptExplorationProposal("project/one", "exploration/one", "check/1", { by: " alice ", reason: "yes" }, signal);
  await client.rejectExplorationProposal("project/one", "exploration/one", "memory/1", { by: "bob" }, signal);
  expect(fetcher.mock.calls.map(([url, init]) => [String(url), init?.method ?? "GET"])).toEqual([
    ["http://localhost:4242/api/v1/projects/project%2Fone/explorations", "POST"],
    ["http://localhost:4242/api/v1/projects/project%2Fone/explorations", "GET"],
    ["http://localhost:4242/api/v1/projects/project%2Fone/explorations/exploration%2Fone", "GET"],
    ["http://localhost:4242/api/v1/projects/project%2Fone/explorations/exploration%2Fone/proposals", "GET"],
    ["http://localhost:4242/api/v1/projects/project%2Fone/explorations/exploration%2Fone/cancel", "POST"],
    ["http://localhost:4242/api/v1/projects/project%2Fone/explorations/exploration%2Fone/proposals/check%2F1/accept", "POST"],
    ["http://localhost:4242/api/v1/projects/project%2Fone/explorations/exploration%2Fone/proposals/memory%2F1/reject", "POST"],
  ]);
  expect(JSON.parse(String(fetcher.mock.calls[0][1]?.body))).toEqual({ areas: ["testing"] });
  expect(JSON.parse(String(fetcher.mock.calls[5][1]?.body))).toEqual({ by: "alice", reason: "yes" });
  expect(JSON.parse(String(fetcher.mock.calls[6][1]?.body))).toEqual({ by: "bob" });
  for (const [, init] of fetcher.mock.calls) {
    expect(new Headers(init?.headers).get("Authorization")).toBe("Bearer synthetic-token");
    expect(init?.signal).toBe(signal);
    expect(init?.redirect).toBe("error");
  }
});

test("the exploration request is the one body both clients send", () => {
  expect(EXPLORATION_AREAS).toEqual(["architecture", "dependencies", "testing", "apis", "config", "implicit"]);
  // The same literal the terminal client's test asserts for
  // `explore walkthrough --area testing,config --repository app --no-follow`.
  expect(explorationRequest({ areas: ["testing,config"], repositories: ["app"] })).toEqual({ areas: ["testing", "config"], repositories: ["app"] });
  expect(explorationRequest({})).toEqual({});
  expect(explorationRequest({ areas: [" testing ", "testing", "config,apis"], repositories: ["app,web", "app"], maxExplorers: "2", timeoutSeconds: 120, costUsdMicros: " 500000 ", maxTokens: "", provider: " openai ", model: "gpt", idempotencyKey: " key-1 " })).toEqual({
    idempotency_key: "key-1",
    areas: ["testing", "config", "apis"],
    repositories: ["app", "web"],
    budgets: { max_explorers: 2, timeout_seconds: 120, cost_usd_micros: 500000 },
    provider: "openai",
    model: "gpt",
  });
  expect(() => explorationRequest({ areas: ["testing", "bogus"] })).toThrow("Unknown area bogus");
  for (const value of ["0", "-1", "1.5", "x", 0]) expect(() => explorationRequest({ timeoutSeconds: value })).toThrow("positive whole number");
});

test("decisions and starts refuse what no runtime would accept before any request", async () => {
  const fetcher = vi.fn<typeof fetch>().mockImplementation(() => Promise.resolve(new Response("{}")));
  const client = new LuunaClient("http://localhost:4242", "synthetic-token", fetcher);
  const methods = [
    (by: string) => client.acceptExplorationProposal("app", "exploration-1", "check-1", { by }),
    (by: string) => client.rejectExplorationProposal("app", "exploration-1", "check-1", { by }),
  ];
  for (const method of methods) for (const by of ["", "  ", "agent:x", " agent:run-1 ", "roots", "roots:rule", "a".repeat(201)]) expect(() => method(by)).toThrow("explicit human name");
  expect(() => client.startExploration("app", { idempotency_key: "spaced key" })).toThrow("idempotency key");
  expect(fetcher).not.toHaveBeenCalled();
});
