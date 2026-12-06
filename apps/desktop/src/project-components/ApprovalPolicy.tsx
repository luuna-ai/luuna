import { useEffect, useState } from "react";
import { Button, Disclosure, ErrorBanner, FormFooter, Hint, StatusLine, TextArea, TextField } from "@luuna/ui";
import { approvalPolicyAcknowledgementProblem } from "@luuna/api-client";
import type { ApprovalPolicy, ApprovalPolicyView, LuunaClient } from "@luuna/api-client";
import { actionFailure } from "../failures";

/** A starting point the developer edits; nothing is saved until they type their name and save. */
export const POLICY_TEMPLATE: ApprovalPolicy = {
  schema: "luuna-approval-policy/1",
  repositories: [],
  allowed_paths: [],
  forbidden_paths: [],
  max_cost_usd: 5,
  max_attempts: 3,
  max_workers: 1,
  max_repairs: 1,
  forbid: ["dependencies", "lockfiles", "migrations", "ci", "secrets"],
  require_passing_baseline: true,
  expires_at: "",
};

/**
 * The project's standing approval policy (ADR 0103): plans within it may be approved by the policy
 * instead of a person. Saving requires the developer to type their own name; the field is never
 * pre-filled, so an acknowledgement is always typed.
 */
export function ApprovalPolicyEditor({ client, projectId }: { client: LuunaClient | null; projectId: string }) {
  const [view, setView] = useState<ApprovalPolicyView | null>(null);
  const [text, setText] = useState("");
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [saved, setSaved] = useState("");

  const show = (next: ApprovalPolicyView) => {
    setView(next);
    setText(JSON.stringify(next.policy ?? POLICY_TEMPLATE, null, 2));
  };
  async function run(label: string, action: () => Promise<ApprovalPolicyView>, done = "") {
    setBusy(true);
    setError("");
    try {
      show(await action());
      setSaved(done);
      setName("");
    } catch (failure) {
      setError(actionFailure(label, failure));
    } finally {
      setBusy(false);
    }
  }
  const load = () => { if (client) void run("Approval policy inspection", () => client.getApprovalPolicy(projectId)); };
  useEffect(() => { setView(null); setText(""); setName(""); setSaved(""); if (client) load(); }, [client, projectId]); // eslint-disable-line react-hooks/exhaustive-deps

  const problem = approvalPolicyAcknowledgementProblem(name);
  function save(remove: boolean) {
    if (!client || !view || problem) return;
    let policy: ApprovalPolicy | null = null;
    if (!remove) {
      try { policy = JSON.parse(text) as ApprovalPolicy; } catch { setError("The approval policy is not valid JSON."); return; }
    }
    void run(remove ? "Approval policy removal" : "Approval policy", () => client.setApprovalPolicy(projectId, { expected_revision: view.revision, acknowledged_by: name, policy }, undefined), remove ? "Approval policy removed." : "Approval policy saved.");
  }

  const summary = `Approval policy${view ? view.policy ? ` · r${view.revision} ${view.hash?.slice(0, 19) ?? ""}` : " · none" : ""}`;
  return <Disclosure className="approval-policy" summary={summary}>
    {error && <ErrorBanner message={error} onDismiss={() => setError("")} />}
    <Hint>A standing approval policy lets the runtime approve a plan in your name when every rule passes: repositories, allowed and forbidden paths, cost and attempt caps, forbidden change kinds, a passing baseline and an expiry. Each approval records the policy hash and per-rule results.</Hint>
    <TextArea label="Policy (luuna-approval-policy/1)" mono rows={14} value={text} disabled={busy || !view} onChange={(event) => setText(event.target.value)} />
    <TextField label="Type your name to acknowledge this policy" value={name} autoComplete="off" disabled={busy || !view} onChange={(event) => setName(event.target.value)} />
    {name && problem && <Hint>{problem}</Hint>}
    <FormFooter>
      <Button variant="text" disabled={busy || !client} data-capability="approval_policy.show" onClick={load}>Reload policy</Button>
      {view?.policy && <Button variant="danger" disabled={busy || problem !== null} data-capability="approval_policy.set" onClick={() => save(true)}>Remove policy</Button>}
      <Button variant="primary" disabled={busy || !view || problem !== null} data-capability="approval_policy.set" onClick={() => save(false)}>Save approval policy</Button>
    </FormFooter>
    {saved && <StatusLine>{saved}</StatusLine>}
  </Disclosure>;
}
