import { expect, test } from "vitest";
import type { GitFile, GitView } from "@luuna/api-client";
import { gitSummary, hasStaged, hasUnstaged } from "./GitTab";

const file = (index: string, worktree: string, kind: GitFile["kind"] = "changed"): GitFile => ({ path: "a", index, worktree, kind });

test("the Git tab tells staged from unstaged the way git status does (ADR 0096)", () => {
  expect(hasStaged(file("M", "."))).toBe(true);
  expect(hasUnstaged(file("M", "."))).toBe(false);
  expect(hasUnstaged(file(".", "M"))).toBe(true);
  expect(hasStaged(file("?", "?", "untracked"))).toBe(false);
  expect(hasUnstaged(file("?", "?", "untracked"))).toBe(true);
  expect(hasStaged(file("U", "U", "conflicted"))).toBe(false);
});

test("the summary names the branch, upstream and what is staged", () => {
  const view: GitView = { project_id: "p", repository_id: "app", local_path: "/x", repositories: ["app"], observed_at: "", error: null,
    panel: { branch: "main", head: "abc", upstream: { name: "origin/main", ahead: 1, behind: 0 }, files: [file("M", "."), file(".", "M")], files_omitted: 0, branches: [], log: [], stashes: [], in_progress: null } };
  expect(gitSummary(view)).toBe("On main · origin/main ↑1 ↓0 · 2 changed, 1 staged");
  expect(gitSummary({ ...view, panel: null, error: "missing" })).toBe("missing");
});
