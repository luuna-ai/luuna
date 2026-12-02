import { expect, expectTypeOf, it, vi } from "vitest";
import { LuunaClient } from "../src/index";
import type { ProjectPurgeResult } from "../src/index";

// ADR 0087: a purge is the removal route with the project ID restated as its confirmation.
it("removes without a query and purges with the project ID restated as confirm", async () => {
  const result: ProjectPurgeResult = {
    purged: "p/one",
    was_removed: false,
    backup: "/data/backups/purge-p-20261201T000000000Z",
    deleted: { projects: 1 },
    moved: ["project-records/p"],
    kept_checkouts: [{ repository_id: "app", local_path: "/srv/app" }],
    repository_store: null,
  };
  const fetcher = vi.fn<typeof fetch>()
    .mockImplementationOnce(() => Promise.resolve(new Response(JSON.stringify({ removed: "p/one" }))))
    .mockImplementationOnce(() => Promise.resolve(new Response(JSON.stringify(result))));
  const client = new LuunaClient("http://localhost:4242", "private-token", fetcher);
  const signal = new AbortController().signal;

  const removed = await client.removeProject("p/one", signal);
  expectTypeOf(removed).toEqualTypeOf<{ removed: string }>();
  expect(removed).toEqual({ removed: "p/one" });
  const purged = await client.removeProject("p/one", signal, { purge: true });
  expectTypeOf(purged).toEqualTypeOf<ProjectPurgeResult>();
  expect(purged).toEqual(result);

  expect(fetcher.mock.calls.map(([url, init]) => [String(url), init?.method, init?.body])).toEqual([
    ["http://localhost:4242/api/v1/projects/p%2Fone", "DELETE", undefined],
    ["http://localhost:4242/api/v1/projects/p%2Fone?purge=true&confirm=p%2Fone", "DELETE", undefined],
  ]);
  for (const [, init] of fetcher.mock.calls) {
    expect(new Headers(init?.headers).get("Authorization")).toBe("Bearer private-token");
    expect(init?.signal).toBe(signal);
  }
});
