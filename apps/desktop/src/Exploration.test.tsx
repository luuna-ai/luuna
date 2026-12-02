import { expect, test } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { ExplorationProposals } from "./project-components/Exploration";
import type { ExplorationProposal } from "@luuna/api-client";

const open: ExplorationProposal = {
  id: "memory-1", kind: "memory", repository_id: "app", areas: ["architecture", "implicit"], explorers: ["explorer-app-architecture"], status: "open",
  evidence: [{ path: "src/<script>alert(1)</script>.py", line: 3 }, { path: "pyproject.toml", key: "project" }],
  memory: { type: "convention", classification: "foundational", content: "Keep <b>src</b> and tests apart.", files: ["src/main.py"] },
};
const accepted: ExplorationProposal = {
  id: "check-1", kind: "check", repository_id: "app", areas: ["testing"], explorers: ["explorer-app-testing"], status: "accepted",
  evidence: [{ path: "tests/test_main.py", line: 1 }],
  check: { id: "unit-2", executable: "python3", args: ["-m", "unittest"], cwd: ".", required: true, timeout_seconds: 120, capabilities: ["python"], profile: "python", rationale: "unittest" },
  decision: { decision: "accepted", by: "human:alice", at: "2026-12-01T10:00:00.000Z", result: { discovery_id: "explore-x-check-1" } },
};

test("proposals show their evidence escaped and offer Accept and Reject only while open", () => {
  const html = renderToStaticMarkup(<ExplorationProposals proposals={[open, accepted]} busy={false} onAccept={() => {}} onReject={() => {}} />);
  expect(html).toContain("src/&lt;script&gt;alert(1)&lt;/script&gt;.py:3");
  expect(html).toContain("pyproject.toml key project");
  expect(html).not.toContain("<script>");
  expect(html).toContain("Keep &lt;b&gt;src&lt;/b&gt; and tests apart.");
  expect(html).toContain("[convention, foundational]");
  expect(html).toContain("Areas: architecture, implicit");
  expect(html).toContain("python3 -m unittest (required check unit-2, profile python)");
  expect(html).toContain("accepted by human:alice");
  expect(html.match(/data-capability="explorations.proposals.accept"/g)).toHaveLength(1);
  expect(html.match(/data-capability="explorations.proposals.reject"/g)).toHaveLength(1);
  expect(renderToStaticMarkup(<ExplorationProposals proposals={[]} busy={false} onAccept={() => {}} onReject={() => {}} />)).toContain("No proposals.");
});
