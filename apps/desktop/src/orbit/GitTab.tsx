import { useEffect, useRef, useState } from "react";
import type { GitActionRequest, GitDiff, GitFile, GitView, LuunaClient } from "@luuna/api-client";
import { Box, Button, CodeBlock, EmptyState, ErrorBanner, Form, FormFooter, Hint, Id, Item, List, Loading, Meta, Section, SelectField, StatusLine, TextField, options, submitted } from "@luuna/ui";
import { describeFailure } from "../failures";

/** A path has changes Git has not staged yet (an untracked file counts). */
export function hasUnstaged(file: GitFile): boolean {
  return file.worktree !== "." || file.kind === "untracked";
}
/** A path has staged changes (a conflict is never "staged"). */
export function hasStaged(file: GitFile): boolean {
  return file.index !== "." && file.index !== "?" && file.kind !== "conflicted";
}

/** The one-line summary above the files: branch, upstream and counts. */
export function gitSummary(view: GitView): string {
  const panel = view.panel;
  if (!panel) return view.error ?? "";
  const branch = panel.branch ? `On ${panel.branch}` : `Detached at ${panel.head ?? "no commit"}`;
  const upstream = panel.upstream ? `${panel.upstream.name} ↑${panel.upstream.ahead} ↓${panel.upstream.behind}` : "no upstream (Push sets it)";
  const staged = panel.files.filter(hasStaged).length;
  return `${branch} · ${upstream} · ${panel.files.length} changed, ${staged} staged`;
}

/**
 * Keeps only the newest request's answer: `start` returns a check that holds until the next
 * `start` or `drop`, so a diff asked for before a repository change never fills the pane.
 */
export function latestOnly() {
  let latest = 0;
  return {
    start() { const id = ++latest; return () => id === latest; },
    drop() { latest += 1; },
  };
}

/**
 * The Git tab under Repositories (ADR 0096): a lazygit-style view of one registered checkout.
 * Changed paths with their staged and unstaged state, the selected path's diff, branches,
 * recent commits and stashes; buttons stage, commit, branch, fetch, pull (fast-forward only),
 * push (never forced) and stash. Nothing here discards work. Agents run the same actions with
 * `lu repos git-do`.
 */
export function GitTab({ client, projectId, connectionEpoch = 0 }: { client: LuunaClient | null; projectId: string; connectionEpoch?: number }) {
  const [repository, setRepository] = useState<string | undefined>(undefined);
  const [view, setView] = useState<GitView | null>(null);
  const [diff, setDiff] = useState<GitDiff | null>(null);
  const [message, setMessage] = useState("");
  const [branch, setBranch] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [tick, setTick] = useState(0);
  const operation = useRef<AbortController | null>(null);
  // Bumped whenever the shown diff stops applying, so an older answer is dropped.
  const diffRequest = useRef(latestOnly());
  // Set when a failed action asks for a re-read, so the failure stays on screen after it.
  const keepError = useRef(false);

  // The project and runtime an answer belongs to: an answer for another one is never shown or acted on.
  const scope = useRef({ client, projectId });
  scope.current = { client, projectId };
  const current = (asked: { client: LuunaClient | null; projectId: string }) => scope.current.client === asked.client && scope.current.projectId === asked.projectId;

  useEffect(() => () => operation.current?.abort(), []);
  // Another project or runtime: a pending action stops waiting, and nothing of the old one stays.
  useEffect(() => {
    operation.current?.abort();
    operation.current = null;
    setBusy(false);
    setRepository(undefined);
    setView(null);
    setDiff(null);
    // A draft belongs to the project it was typed in; the switch confirmation says it is not kept.
    setMessage("");
    setBranch("");
  }, [projectId, client]);

  useEffect(() => {
    if (!client) return;
    const controller = new AbortController();
    client.orbitGit(projectId, repository, controller.signal).then((next) => {
      if (controller.signal.aborted) return;
      setView(next);
      if (!keepError.current) setError("");
      keepError.current = false;
    }).catch((failure) => { if (!controller.signal.aborted) setError(describeFailure(failure)); });
    return () => controller.abort();
  }, [client, projectId, repository, connectionEpoch, tick]);

  const act = (request: GitActionRequest, after?: () => void) => {
    if (!client || !view) return;
    operation.current?.abort();
    const controller = new AbortController();
    operation.current = controller;
    setBusy(true);
    setError("");
    let sent: Promise<GitView>;
    try {
      sent = client.orbitGitAct(projectId, { ...request, repository: view.repository_id }, controller.signal);
    } catch (refused) {
      setBusy(false);
      setError(describeFailure(refused));
      return;
    }
    const asked = { client, projectId };
    sent.then((next) => {
      if (controller.signal.aborted || !current(asked)) return;
      setView(next);
      diffRequest.current.drop();
      setDiff(null);
      after?.();
    }).catch((failure) => {
      if (controller.signal.aborted || !current(asked)) return;
      setError(describeFailure(failure));
      // A failed action can still change the checkout (a conflicted stash pop), so read it again.
      diffRequest.current.drop();
      setDiff(null);
      keepError.current = true;
      setTick((n) => n + 1);
    })
      .finally(() => { if (!controller.signal.aborted) setBusy(false); });
  };

  const showDiff = (file: GitFile) => {
    if (!client || !view) return;
    const asked = { client, projectId };
    const repositoryId = view.repository_id;
    const latest = diffRequest.current.start();
    const fresh = () => current(asked) && latest();
    client.orbitGitDiff(projectId, repositoryId, file.path, !hasUnstaged(file)).then(
      (next) => { if (fresh() && next.repository_id === repositoryId) setDiff(next); },
      (failure) => { if (fresh()) setError(describeFailure(failure)); });
  };

  if (!client) return <EmptyState boxed>Connect to the runtime to use Git here.</EmptyState>;
  if (!view) return <>{error ? <Hint>{error}</Hint> : <Loading label="Reading the checkout…" rows={4} />}</>;
  const panel = view.panel;
  const staged = panel?.files.filter(hasStaged).length ?? 0;
  return <Box className="git-tab">
    <Box className="git-toolbar">
      {view.repositories.length > 1 && <SelectField label="Repository" value={view.repository_id} options={options(view.repositories)} disabled={busy}
        onChange={(event) => { diffRequest.current.drop(); setRepository(event.target.value); setDiff(null); }} />}
      <Button variant="text" disabled={busy} data-capability="orbit.git" onClick={() => setTick((n) => n + 1)}>Refresh</Button>
      <Button disabled={busy || !panel} data-capability="orbit.git.act" onClick={() => act({ action: "fetch" })}>Fetch</Button>
      <Button disabled={busy || !panel} onClick={() => act({ action: "pull" })}>Pull</Button>
      <Button disabled={busy || !panel} onClick={() => act({ action: "push" })}>Push</Button>
      <Button disabled={busy || !panel?.files.length} onClick={() => act({ action: "stash" })}>Stash all</Button>
      <Button disabled={busy || !panel?.stashes.length} onClick={() => act({ action: "stash_pop" })}>Pop stash</Button>
    </Box>
    <StatusLine className="git-summary">{busy ? "Running Git…" : view.result ?? gitSummary(view)}</StatusLine>
    {error && <ErrorBanner message={error} onDismiss={() => setError("")} />}
    {!panel ? <Hint>{view.error}</Hint> : <Box className="git-columns">
      <Box className="git-left">
        <Section id="git-files-heading" level={4} variant="subpanel" title="Files" description={panel.in_progress ? `${panel.in_progress} is in progress in this checkout.` : "Stage a path to include it in the next commit. Select a path to see its diff."}>
          {panel.files.length === 0 ? <Hint>Clean: nothing to commit.</Hint> : <List label="Changed paths" className="git-files">
            {panel.files.map((file) => <Item key={file.path} className={diff?.path === file.path ? "selected" : undefined}>
              <Id className={`git-${file.kind}`}>{file.index}{file.worktree}</Id>
              <Button variant="text" className="git-path" data-capability="orbit.git.diff" onClick={() => showDiff(file)}>{file.original ? `${file.original} → ${file.path}` : file.path}</Button>
              {hasUnstaged(file) && <Button variant="text" disabled={busy} onClick={() => act({ action: "stage", paths: [file.path] })}>Stage</Button>}
              {hasStaged(file) && <Button variant="text" disabled={busy} onClick={() => act({ action: "unstage", paths: [file.path] })}>Unstage</Button>}
            </Item>)}
          </List>}
          {panel.files_omitted > 0 && <Hint>{panel.files_omitted} more changed paths are not listed.</Hint>}
          <Box className="git-bulk">
            <Button variant="text" disabled={busy || !panel.files.some(hasUnstaged)} onClick={() => act({ action: "stage" })}>Stage all</Button>
            <Button variant="text" disabled={busy || staged === 0} onClick={() => act({ action: "unstage" })}>Unstage all</Button>
          </Box>
        </Section>
        <Section id="git-commit-heading" level={4} variant="subpanel" title="Commit" description="Commits what is staged with your own Git identity. Luuna runs no repository hooks; run hook-dependent commits from your terminal.">
          <Form className="git-commit" disabled={busy} onSubmit={submitted(() => act({ action: "commit", message }, () => setMessage("")))}>
            <TextField label="Message" value={message} placeholder="Describe the change" onChange={(event) => setMessage(event.target.value)} />
            <FormFooter hint={staged ? `${staged} staged path${staged === 1 ? "" : "s"}` : "Nothing staged yet."}>
              <Button submit variant="primary" disabled={!message.trim() || staged === 0}>Commit</Button>
            </FormFooter>
          </Form>
        </Section>
        <Section id="git-branches-heading" level={4} variant="subpanel" title="Branches" description="Switching keeps your changes; Git refuses when a change would be overwritten.">
          <List label="Local branches" className="git-branches">
            {panel.branches.map((item) => <Item key={item.name}>
              <Id>{item.current ? "● " : ""}{item.name}</Id>
              {item.upstream && <Meta>→ {item.upstream}</Meta>}
              {!item.current && <Button variant="text" disabled={busy} onClick={() => act({ action: "switch", branch: item.name })}>Switch</Button>}
            </Item>)}
          </List>
          <Form className="git-branch" disabled={busy} onSubmit={submitted(() => act({ action: "create_branch", branch }, () => setBranch("")))}>
            <TextField label="New branch" mono value={branch} placeholder="feature/name" autoComplete="off" onChange={(event) => setBranch(event.target.value)} />
            <FormFooter><Button submit disabled={!branch.trim()}>Create and switch</Button></FormFooter>
          </Form>
          {panel.stashes.length > 0 && <>
            <Hint>Stashes</Hint>
            <List label="Stashes" className="git-stashes">{panel.stashes.map((stash) => <Item key={stash.reference}><Id>{stash.reference}</Id> {stash.subject}</Item>)}</List>
          </>}
        </Section>
      </Box>
      <Box className="git-right">
        {diff ? <Section id="git-diff-heading" level={4} variant="subpanel" title={`${diff.path} (${diff.staged ? "staged" : "not staged"})`}>
          <CodeBlock label={`Diff of ${diff.path}`} className="git-diff">{diff.diff.split("\n").map((line, index) => <span key={index} className={line.startsWith("+") && !line.startsWith("+++") ? "git-add" : line.startsWith("-") && !line.startsWith("---") ? "git-del" : line.startsWith("@@") ? "git-hunk" : undefined}>{line}{"\n"}</span>)}</CodeBlock>
        </Section> : <Section id="git-log-heading" level={4} variant="subpanel" title="Recent commits">
          {panel.log.length === 0 ? <Hint>No commits yet.</Hint> : <List label="Recent commits" className="git-log">
            {panel.log.map((commit) => <Item key={commit.commit}><Id>{commit.commit}</Id> {commit.subject} <Meta>{commit.author} · {commit.when}</Meta></Item>)}
          </List>}
        </Section>}
      </Box>
    </Box>}
  </Box>;
}
