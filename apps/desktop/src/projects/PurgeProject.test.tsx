import { expect, test } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import type { ProjectPurgeResult, ProjectView } from "@luuna/api-client";
import { PurgeProject, purgeNotice } from "./PurgeProject";

// ADR 0087: the purge control waits for the typed project ID and says what stays.
test("purging asks for the typed project ID and says the backup is written and the checkouts are not touched", () => {
  const view = { project: { id: "walkthrough", name: "Walkthrough" } } as unknown as ProjectView;
  const html = renderToStaticMarkup(<PurgeProject view={view} busy={false} onPurge={async () => true} />);
  expect(html).toContain("Delete project records");
  expect(html).toContain("Type walkthrough to delete its records for good");
  expect(html).toContain("A backup of everything deleted is written to the data folder&#x27;s backups first.");
  expect(html).toContain("Its registered checkouts and their .luuna stores are not touched.");
  expect(html).toMatch(/<button[^>]*disabled=""[^>]*data-capability="projects.remove"/);
});

test("the purge notice names the backup, every checkout left alone and, in repository mode, the .luuna stores", () => {
  const result: ProjectPurgeResult = {
    purged: "walkthrough",
    was_removed: false,
    backup: "/data/backups/purge-walkthrough-20261201T000000000Z",
    deleted: { projects: 1, runs: 2 },
    moved: ["project-records/walkthrough"],
    kept_checkouts: [{ repository_id: "app", local_path: "/srv/app" }, { repository_id: "api", local_path: "/srv/api" }],
    repository_store: null,
  };
  const notice = purgeNotice(result);
  expect(notice).toContain("/data/backups/purge-walkthrough-20261201T000000000Z");
  expect(notice).toContain("Not touched: app at /srv/app.");
  expect(notice).toContain("Not touched: api at /srv/api.");
  expect(notice).not.toContain(".luuna");
  const repository = purgeNotice({ ...result, repository_store: { repository_id: "app", local_path: "/srv/app" } });
  expect(repository).toContain("Tickets, memory and prompts in /srv/app/.luuna stay there.");
});
