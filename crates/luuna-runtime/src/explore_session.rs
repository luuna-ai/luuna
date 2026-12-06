//! The exploration worker (ADR 0088). It creates one Luuna-owned detached
//! worktree per repository at the observed HEAD, starts one sandboxed,
//! read-only Pi explorer per (repository, area) at most `concurrency` at a
//! time, accounts each explorer's time, tokens and cost as writers are
//! accounted, validates every result against `luuna-explorer-result/1`,
//! synthesizes the valid ones and removes the worktrees when it settles.
//! The developer's working tree and index are never written; Git's
//! `.git/worktrees/` bookkeeping is added and removed as for writer
//! worktrees (ADR 0008). Raw Pi records are not persisted.
use crate::{
    explore::{now, save},
    explore_schema::{
        self as schema, Assignment, Document, ExplorerRecord, Offered, RejectedOutput, Usage,
        ValidOutput,
    },
    AppState,
};
use luuna_domain::{ManifestCheck, RunState};
use luuna_engine_pi::{PiConfig, PiProcess, ReviewerProfile, SessionProfile};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    sync::{watch, OwnedSemaphorePermit, Semaphore},
    task::JoinSet,
};

/// Tool calls recorded per explorer, by tool and path only.
const MAX_TOOL_EVENTS: usize = 100;

/// What the start handler hands the worker.
pub(crate) struct Job {
    pub(crate) document: Document,
    /// The registered checkout of each explored repository.
    pub(crate) roots: BTreeMap<String, PathBuf>,
    /// The confirmed manifest's checks of each repository, as id and command
    /// line, for the assignment.
    pub(crate) known_checks: BTreeMap<String, Vec<(String, String)>>,
    /// The confirmed manifest's checks, for synthesis.
    pub(crate) confirmed: BTreeMap<String, Vec<ManifestCheck>>,
    pub(crate) concurrency: usize,
}

/// How one explorer ended.
struct Outcome {
    index: usize,
    record: ExplorerRecord,
    result: Option<schema::ExplorerResult>,
}

/// One explorer's fixed inputs.
#[derive(Clone)]
struct Explorer {
    index: usize,
    exploration_id: String,
    project_id: String,
    record: ExplorerRecord,
    worktree: PathBuf,
    head_commit: String,
    known_checks: Vec<(String, String)>,
    provider: Option<String>,
    model: Option<String>,
    timeout_seconds: u64,
    max_tokens: u64,
    cost_budget: u64,
}

fn persist(state: &AppState, document: &mut Document) {
    if let Err(error) = save(state, document) {
        eprintln!(
            "luuna-runtime: cannot record exploration {}: {}",
            document.id, error
        );
    }
}

fn stopped_outcome(state: &AppState) -> &'static str {
    if state.shutting_down() {
        "interrupted"
    } else {
        "cancelled"
    }
}

fn sum_usage(document: &mut Document) {
    let mut total = Usage::default();
    for explorer in &document.explorers {
        total.elapsed_seconds = total
            .elapsed_seconds
            .saturating_add(explorer.usage.elapsed_seconds);
        total.cost_usd_micros = total
            .cost_usd_micros
            .saturating_add(explorer.usage.cost_usd_micros);
        total.tokens = total.tokens.saturating_add(explorer.usage.tokens);
        total.cost_unreported |= explorer.usage.cost_unreported;
    }
    document.usage = total;
}

fn finished_event(state: &AppState, id: &str, record: &ExplorerRecord) {
    let _ = state.event(
        id,
        "explorer.finished",
        json!({
            "explorer_id": record.id,
            "repository_id": record.repository_id,
            "area": record.area,
            "outcome": record.outcome,
            "reason": record.reason,
            "budget": record.budget,
            "usage": record.usage,
            "offered": record.offered,
        }),
    );
}

/// Remove the exploration's worktrees and its folder under `worktrees/`.
async fn remove_worktrees(
    state: &AppState,
    document: &Document,
    roots: &BTreeMap<String, PathBuf>,
) {
    let folder = state.config.data_dir.join("worktrees").join(&document.id);
    for repository in &document.repositories {
        let (Some(repository_id), Some(path)) = (
            repository["repository_id"].as_str(),
            repository["worktree"].as_str(),
        ) else {
            continue;
        };
        let path = PathBuf::from(path);
        if !path.exists() {
            continue;
        }
        let removed = match roots.get(repository_id) {
            Some(root) => state.git.remove_worktree(root, &path).await.is_ok(),
            None => false,
        };
        let _ = state.event(
            &document.id,
            "worktree.removed",
            json!({"repository_id": repository_id, "removed": removed}),
        );
    }
    if folder.exists() {
        let _ = std::fs::remove_dir_all(&folder);
    }
}

/// Settle the run and the document; the file is written first, so a reader
/// that sees the run settled also sees the file's final state.
fn settle(state: &AppState, document: &mut Document, run_state: RunState, reason: String) {
    sum_usage(document);
    document.state = serde_json::to_value(run_state)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "failed".into());
    document.reason = Some(reason.clone());
    document.finished_at = Some(now());
    persist(state, document);
    let _ = state.finish(
        &document.id,
        run_state,
        json!({"reason": reason, "usage": document.usage, "synthesis": document.synthesis}),
    );
    if let Ok(mut store) = state.store.lock() {
        let _ = store.record_project_event(
            &document.project_id,
            "exploration.finished",
            json!({
                "exploration_id": document.id,
                "state": document.state,
                "proposals": document.proposals.len(),
            }),
        );
    }
}

pub(crate) async fn worker(state: AppState, job: Job, mut cancel: watch::Receiver<bool>) {
    let Job {
        mut document,
        roots,
        known_checks,
        confirmed,
        concurrency,
    } = job;
    let id = document.id.clone();
    if *cancel.borrow() {
        let outcome = stopped_outcome(&state);
        for explorer in &mut document.explorers {
            explorer.outcome = outcome.into();
        }
        settle(
            &state,
            &mut document,
            state.stop_run_state(),
            state.stop_reason("cancelled before startup"),
        );
        return;
    }
    let running = state
        .store
        .lock()
        .map_err(|e| e.to_string())
        .and_then(|mut store| {
            let run = store
                .get_run(&id)
                .map_err(|e| e.to_string())?
                .ok_or("run missing")?;
            store
            .transition_run(
                &id,
                run.revision,
                RunState::Running,
                "run.running",
                json!({"pi_version": luuna_engine_pi::last_version(), "concurrency": concurrency}),
            )
            .map_err(|e| e.to_string())
        });
    if running.is_err() {
        settle(
            &state,
            &mut document,
            RunState::Failed,
            "cannot persist the exploration's start".into(),
        );
        return;
    }
    document.state = "running".into();
    persist(&state, &mut document);
    // One worktree per repository, shared read-only by its explorers. Its
    // path is recorded before Git creates it, so a crash leaves it findable.
    let mut worktrees: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut stopped = false;
    for index in 0..document.repositories.len() {
        let repository_id = document.repositories[index]["repository_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let head = document.repositories[index]["head_commit"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let path = state
            .config
            .data_dir
            .join("worktrees")
            .join(&id)
            .join(&repository_id);
        document.repositories[index]["worktree"] = json!(path.to_string_lossy());
        persist(&state, &mut document);
        let Some(root) = roots.get(&repository_id) else {
            continue;
        };
        let created = tokio::select! {
            biased;
            _ = cancel.changed() => { stopped = true; break; }
            created = state.git.add_detached_worktree(root, &path, &head) => created,
        };
        match created {
            Ok(()) => {
                let _ = state.event(
                    &id,
                    "worktree.created",
                    json!({"repository_id": repository_id, "path": path.to_string_lossy(), "base_commit": head}),
                );
                worktrees.insert(repository_id, path);
            }
            Err(error) => {
                for explorer in document
                    .explorers
                    .iter_mut()
                    .filter(|e| e.repository_id == repository_id)
                {
                    explorer.outcome = "failed".into();
                    explorer.reason =
                        Some(format!("cannot create the exploration worktree: {error}"));
                    finished_event(&state, &id, explorer);
                }
                persist(&state, &mut document);
            }
        }
    }
    let secrets = Arc::new(crate::writer::known_secrets(&state));
    let semaphore = Arc::new(Semaphore::new(concurrency.max(1)));
    // The exploration's cost across its explorers: reported spend, plus the
    // reserve of any session that ended with spend unreported.
    let spend = Arc::new(AtomicU64::new(0));
    let mut set: JoinSet<Outcome> = JoinSet::new();
    let runtime = tokio::runtime::Handle::current();
    let apply = |document: &mut Document,
                 joined: Result<Outcome, tokio::task::JoinError>,
                 running: &mut Vec<usize>| {
        match joined {
            Ok(outcome) => {
                running.retain(|i| *i != outcome.index);
                document.explorers[outcome.index] = outcome.record;
                outcome.result.map(|result| (outcome.index, result))
            }
            Err(_) => None,
        }
    };
    let mut results: BTreeMap<usize, schema::ExplorerResult> = BTreeMap::new();
    let mut running: Vec<usize> = Vec::new();
    let pending: Vec<usize> = document
        .explorers
        .iter()
        .enumerate()
        .filter(|(_, e)| e.outcome == "pending")
        .map(|(index, _)| index)
        .collect();
    if !stopped {
        for index in pending {
            let permit = loop {
                tokio::select! {
                    biased;
                    _ = cancel.changed() => break None,
                    Some(joined) = set.join_next(), if !set.is_empty() => {
                        if let Some((done, result)) = apply(&mut document, joined, &mut running) {
                            results.insert(done, result);
                        }
                        persist(&state, &mut document);
                    }
                    permit = semaphore.clone().acquire_owned() => break permit.ok(),
                }
            };
            let Some(permit): Option<OwnedSemaphorePermit> = permit.filter(|_| !*cancel.borrow())
            else {
                stopped = true;
                break;
            };
            let explorer = &mut document.explorers[index];
            let Some(worktree) = worktrees.get(&explorer.repository_id).cloned() else {
                drop(permit);
                continue;
            };
            if spend.load(Ordering::SeqCst) >= document.budgets.cost_usd_micros {
                explorer.outcome = "skipped".into();
                explorer.budget = Some("cost_usd_micros".into());
                explorer.reason = Some("the exploration's cost budget is spent".into());
                finished_event(&state, &id, explorer);
                drop(permit);
                persist(&state, &mut document);
                continue;
            }
            explorer.outcome = "running".into();
            explorer.started_at = Some(now());
            let head = document
                .repositories
                .iter()
                .find(|r| r["repository_id"].as_str() == Some(explorer.repository_id.as_str()))
                .and_then(|r| r["head_commit"].as_str())
                .unwrap_or_default()
                .to_owned();
            let job = Explorer {
                index,
                exploration_id: id.clone(),
                project_id: document.project_id.clone(),
                record: explorer.clone(),
                worktree,
                head_commit: head,
                known_checks: known_checks
                    .get(&explorer.repository_id)
                    .cloned()
                    .unwrap_or_default(),
                provider: document.provider.clone(),
                model: document.model.clone(),
                timeout_seconds: document.budgets.timeout_seconds,
                max_tokens: document.budgets.max_tokens,
                cost_budget: document.budgets.cost_usd_micros,
            };
            running.push(index);
            persist(&state, &mut document);
            let (task_state, task_cancel, task_spend, task_secrets, handle) = (
                state.clone(),
                cancel.clone(),
                spend.clone(),
                secrets.clone(),
                runtime.clone(),
            );
            // Explorers write SQLite events, so each runs on the bounded
            // blocking pool as workers do (ADR 0015).
            set.spawn_blocking(move || {
                handle.block_on(async move {
                    let outcome =
                        explore(&task_state, job, task_cancel, &task_spend, &task_secrets).await;
                    drop(permit);
                    outcome
                })
            });
        }
    }
    while let Some(joined) = set.join_next().await {
        if let Some((done, result)) = apply(&mut document, joined, &mut running) {
            results.insert(done, result);
        }
        persist(&state, &mut document);
    }
    // A task that panicked left its explorer running: it failed.
    for index in running {
        let explorer = &mut document.explorers[index];
        explorer.outcome = "failed".into();
        explorer.reason = Some("internal error: the explorer stopped unexpectedly".into());
        finished_event(&state, &id, explorer);
    }
    let interrupted = stopped || *cancel.borrow();
    if interrupted {
        let outcome = stopped_outcome(&state);
        for explorer in &mut document.explorers {
            if matches!(explorer.outcome.as_str(), "pending" | "running") {
                explorer.outcome = outcome.into();
                explorer.reason = Some(state.stop_reason("the exploration was cancelled"));
                finished_event(&state, &id, explorer);
            }
        }
    }
    remove_worktrees(&state, &document, &roots).await;
    if interrupted {
        // A cancelled or interrupted exploration synthesizes nothing.
        settle(
            &state,
            &mut document,
            state.stop_run_state(),
            state.stop_reason("abort requested; explorers stopped, worktrees removed"),
        );
        return;
    }
    let valid: Vec<ValidOutput<'_>> = results
        .iter()
        .map(|(index, result)| ValidOutput {
            explorer_id: document.explorers[*index].id.as_str(),
            result,
        })
        .collect();
    let (proposals, counts) = schema::synthesize(&valid, &confirmed);
    let any_valid = !valid.is_empty();
    drop(valid);
    let _ = state.event(&id, "exploration.synthesized", json!(counts));
    document.proposals = proposals;
    document.synthesis = Some(counts);
    if any_valid {
        let reason = format!(
            "{} of {} explorers returned a valid result; {} proposals to decide",
            results.len(),
            document.explorers.len(),
            document.proposals.len()
        );
        settle(&state, &mut document, RunState::Completed, reason);
    } else {
        let mut outcomes: BTreeMap<&str, usize> = BTreeMap::new();
        for explorer in &document.explorers {
            *outcomes.entry(explorer.outcome.as_str()).or_default() += 1;
        }
        let summary = outcomes
            .iter()
            .map(|(outcome, n)| format!("{n} {outcome}"))
            .collect::<Vec<_>>()
            .join(", ");
        settle(
            &state,
            &mut document,
            RunState::Failed,
            format!("no explorer returned a valid result ({summary})"),
        );
    }
}

/// An explorer's tool use as evidence of what it read: the tool name and
/// its `path` argument only (never patterns, contents or results), and
/// whether the call failed or the scope guard refused it.
fn record_tool(
    state: &AppState,
    exploration_id: &str,
    agent: &str,
    explorer_id: &str,
    record: &luuna_engine_pi::Record,
    recorded: &mut usize,
) {
    let failed = record.kind == "tool_execution_end" && record.raw["isError"] == true;
    if (record.kind != "tool_execution_start" && !failed) || *recorded >= MAX_TOOL_EVENTS {
        return;
    }
    *recorded += 1;
    let field = |value: &Value, limit: usize| {
        value.as_str().map(|text| {
            text.chars()
                .filter(|c| !c.is_control())
                .take(limit)
                .collect::<String>()
        })
    };
    let mut payload = json!({
        format!("{agent}_id"): explorer_id,
        "tool_call_id": field(&record.raw["toolCallId"], 128),
        "tool": field(&record.raw["toolName"], 64),
    });
    if failed {
        payload["failed"] = json!(true);
    } else {
        payload["path"] = json!(field(&record.raw["args"]["path"], 1024));
    }
    if *recorded == MAX_TOOL_EVENTS {
        payload["later_calls_not_recorded"] = json!(true);
    }
    let _ = state.event(exploration_id, &format!("{agent}.tool_call"), payload);
}

/// Keep an explorer output the runtime rejected as a private run artifact
/// (`explorer-<repository>-<area>.stdout`, 0600 in a 0700 folder, served by
/// the authenticated artifact route): bounded, with every line a credential
/// rule recognises redacted, and the digest of exactly what is kept.
fn keep_rejected(
    state: &AppState,
    exploration_id: &str,
    explorer_id: &str,
    output: &str,
    secrets: &[String],
) -> Option<RejectedOutput> {
    let output = schema::redact_rejected(output, secrets);
    let directory = crate::baselines::artifact_dir(state, exploration_id);
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&directory).ok()?;
    let artifact = format!("{explorer_id}.stdout");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(luuna_executor::artifact_log_path(&directory, &artifact))
        .ok()?;
    std::io::Write::write_all(&mut file, output.as_bytes()).ok()?;
    Some(RejectedOutput {
        artifact,
        digest: format!("sha256:{}", luuna_executor::sha256_hex(output.as_bytes())),
    })
}

/// How a read-only session ended before its output is judged.
pub(crate) enum Stop {
    /// Cancelled, or interrupted by shutdown; the reason is stop-worded.
    Cancelled(String),
    /// A budget was spent: its name and the reason.
    Budget(&'static str, String),
    Failed(String),
}

/// One sandboxed, read-only Pi session's fixed inputs (ADR 0088; reused by
/// scouting, ADR 0103). Events are named `<agent>.started` and
/// `<agent>.tool_call` and carry `<agent>_id`.
pub(crate) struct ReadOnlySession<'a> {
    pub(crate) run_id: &'a str,
    /// `explorer` or `scout`.
    pub(crate) agent: &'static str,
    pub(crate) agent_id: &'a str,
    /// What the shared cost budget belongs to, for reasons: "exploration".
    pub(crate) run_noun: &'static str,
    pub(crate) project_id: &'a str,
    /// The real path the agent reads, which is its scope root and cwd.
    pub(crate) cwd: PathBuf,
    pub(crate) session_dir: PathBuf,
    pub(crate) system_prompt: String,
    pub(crate) message: String,
    pub(crate) provider: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) timeout_seconds: u64,
    pub(crate) max_tokens: u64,
    /// The run's cost budget, shared through `spend`.
    pub(crate) cost_budget: u64,
    /// Fields added to the `<agent>.started` event.
    pub(crate) started_fields: Value,
}

/// What a read-only session produced: the final assistant text or why it
/// stopped, and its accounting (elapsed time is the caller's).
pub(crate) struct SessionEnd {
    pub(crate) result: Result<String, Stop>,
    pub(crate) usage: Usage,
    pub(crate) tools: Vec<String>,
    pub(crate) sandbox: Option<Value>,
}

enum Ended {
    Settled(String),
    Failed(String),
    Budget(&'static str),
    Cancelled,
}

/// Run one read-only Pi session to its end. A deadline covering guard
/// installation, Pi's start and the session bounds it; tokens are bounded
/// per session and cost across the run through `spend`. The child is
/// stopped and reaped before this returns.
pub(crate) async fn run_read_only(
    state: &AppState,
    job: ReadOnlySession<'_>,
    mut cancel: watch::Receiver<bool>,
    spend: &AtomicU64,
) -> SessionEnd {
    let agent = job.agent;
    let id = job.run_id;
    let mut end = SessionEnd {
        result: Err(Stop::Failed(String::new())),
        usage: Usage::default(),
        tools: Vec::new(),
        sandbox: None,
    };
    let stop = |end: SessionEnd, stop: Stop| SessionEnd {
        result: Err(stop),
        ..end
    };
    let deadline = crate::deadline_after(Duration::from_secs(job.timeout_seconds));
    let installed = tokio::select! {
        biased;
        _ = cancel.changed() => {
            return stop(end, Stop::Cancelled(state.stop_reason("cancelled while installing the scope guard")));
        }
        installed = crate::writer::install_guard_by(job.session_dir.clone(), deadline) => installed,
    };
    let guard = match installed {
        Ok(Some(path)) => path,
        Ok(None) => {
            return stop(
                end,
                Stop::Budget(
                    "timeout_seconds",
                    format!(
                        "budget exceeded: timeout_seconds {} elapsed while installing the scope guard",
                        job.timeout_seconds
                    ),
                ),
            );
        }
        Err(error) => {
            return stop(
                end,
                Stop::Failed(format!("cannot install scope guard: {error}")),
            );
        }
    };
    let worktree = job.cwd.clone();
    let scope = json!({"root": worktree.to_string_lossy(), "paths": ["."], "operations": ["read"]});
    let (sandbox, sandbox_status) =
        crate::agent_sandbox::for_session(state, job.project_id, &worktree, &job.session_dir, &[]);
    let mut recorded = sandbox_status.clone();
    recorded["agent"] = json!(agent);
    recorded[format!("{agent}_id")] = json!(job.agent_id);
    let _ = state.event(id, "agent.sandbox", recorded);
    end.sandbox = Some(sandbox_status.clone());
    let config = PiConfig {
        sandbox,
        program: state.config.pi_program.clone(),
        launcher_args: state.config.pi_launcher_args.clone(),
        cwd: worktree.clone(),
        config_dir: job.session_dir.clone(),
        provider: job.provider.clone(),
        model: job.model.clone(),
        profile: SessionProfile::Reviewer(ReviewerProfile {
            system_prompt: job.system_prompt.clone(),
            extensions: vec![guard.clone()],
            environment: vec![("LUUNA_SCOPE_JSON".into(), scope.to_string())],
        }),
    };
    let spawned = tokio::select! {
        biased;
        _ = cancel.changed() => {
            return stop(end, Stop::Cancelled(state.stop_reason(&format!("cancelled during {agent} startup"))));
        }
        _ = tokio::time::sleep_until(deadline) => {
            return stop(end, Stop::Budget("timeout_seconds", format!("budget exceeded: timeout_seconds {} elapsed during {agent} startup", job.timeout_seconds)));
        }
        spawned = PiProcess::spawn(&config) => spawned,
    };
    let mut process = match spawned {
        Ok(process) => process,
        Err(error) => {
            return stop(end, Stop::Failed(format!("cannot start Pi: {error}")));
        }
    };
    end.tools = process.tools().declared.clone();
    let mut started = json!({
        format!("{agent}_id"): job.agent_id,
        "pid": process.pid(),
        "process_group": crate::pi_process_group(&process),
        "pi_version": process.version(),
        "tools": process.tools().declared,
        "omitted_tools": process.tools().omitted_json(),
        "scope": scope,
        "sandbox": sandbox_status,
        "provider": job.provider,
        "model": job.model,
        "provider_credentials": crate::doctor::provider_keys().configured,
    });
    if let (Some(fields), Some(object)) = (job.started_fields.as_object(), started.as_object_mut())
    {
        for (key, value) in fields {
            object.insert(key.clone(), value.clone());
        }
    }
    let _ = state.event(id, &format!("{agent}.started"), started);
    let message = job.message.clone();
    // Whether model work may have spent more than Pi reported (as for
    // writers): set when the prompt is sent, cleared by an explicit rejection
    // or when the session settles.
    let in_flight = AtomicBool::new(false);
    // This session's reported cost, already added to the shared spend.
    let charged = AtomicU64::new(0);
    let tokens = AtomicU64::new(0);
    let unreported = AtomicBool::new(false);
    let operation = async {
        process
            .command("state-1", "get_state", json!({}))
            .await
            .map_err(|e| Ended::Failed(e.to_string()))?;
        let handshake = tokio::time::timeout(Duration::from_secs(15), process.next())
            .await
            .map_err(|_| Ended::Failed("Pi startup timed out".into()))?
            .map_err(|e| Ended::Failed(e.to_string()))?;
        if handshake.kind != "response"
            || handshake.raw["id"] != "state-1"
            || handshake.raw["success"] != true
        {
            return Err(Ended::Failed("Pi startup handshake rejected".into()));
        }
        in_flight.store(true, Ordering::Relaxed);
        process
            .command("prompt-1", "prompt", json!({"message": message}))
            .await
            .map_err(|e| Ended::Failed(e.to_string()))?;
        let mut accepted = false;
        let mut failure: Option<String> = None;
        let mut output: Option<String> = None;
        let mut usage = luuna_engine_pi::SessionUsage::default();
        let mut tally = schema::TokenTally::default();
        let mut tool_events = 0usize;
        loop {
            let record_in = process
                .next()
                .await
                .map_err(|e| Ended::Failed(e.to_string()))?;
            record_tool(state, id, agent, job.agent_id, &record_in, &mut tool_events);
            if record_in.kind == "extension_error" {
                in_flight.store(false, Ordering::Relaxed);
                return Err(Ended::Failed(
                    "scope extension failed; session refused".into(),
                ));
            }
            let cost = usage.observe(&record_in);
            let before = charged.swap(cost, Ordering::SeqCst);
            let total = spend.fetch_add(cost.saturating_sub(before), Ordering::SeqCst)
                + cost.saturating_sub(before);
            tokens.store(tally.observe(&record_in), Ordering::SeqCst);
            if usage.cost_unreported() && !unreported.swap(true, Ordering::SeqCst) {
                let _ = state.event(
                    id,
                    luuna_storage::COST_UNREPORTED_EVENT,
                    json!({"source": agent, format!("{agent}_id"): job.agent_id, "reason": crate::writer::COST_UNREPORTED_REASON}),
                );
            }
            // Every record is checked; the first breach stops the session.
            if tokens.load(Ordering::SeqCst) > job.max_tokens {
                return Err(Ended::Budget("max_tokens"));
            }
            if total > job.cost_budget {
                return Err(Ended::Budget("cost_usd_micros"));
            }
            if record_in.kind == "response" && record_in.raw["id"] == "prompt-1" {
                if record_in.raw["success"] != true
                    || record_in.raw["data"]["disposition"] == "handled"
                {
                    in_flight.store(false, Ordering::Relaxed);
                    return Err(Ended::Failed(format!(
                        "{agent} prompt rejected or handled without model work"
                    )));
                }
                accepted = true;
            }
            if record_in.kind == "extension_ui_request" {
                in_flight.store(false, Ordering::Relaxed);
                return Err(Ended::Failed(format!(
                    "{agent} requested interactive input; refused"
                )));
            }
            if record_in.kind == "message_end" && record_in.raw["message"]["role"] == "assistant" {
                failure = record_in.model_error();
                if let Some(text) = record_in.assistant_text() {
                    output = Some(text);
                }
            }
            if record_in.kind == "agent_end" && record_in.raw["willRetry"] != true {
                if let Some(error) = record_in.model_error() {
                    failure = Some(error);
                }
            }
            if record_in.kind == "agent_settled" {
                in_flight.store(false, Ordering::Relaxed);
                if !accepted || record_in.raw["aborted"] == true {
                    return Err(Ended::Failed(format!(
                        "{agent} settled without accepted successful work"
                    )));
                }
                if let Some(error) = failure {
                    return Err(Ended::Failed(error));
                }
                return output
                    .ok_or_else(|| Ended::Failed(format!("{agent} returned no final message")));
            }
        }
    };
    let ended = tokio::select! {
        biased;
        _ = cancel.changed() => Ended::Cancelled,
        result = tokio::time::timeout_at(deadline, operation) => match result {
            Ok(Ok(text)) => Ended::Settled(text),
            Ok(Err(ended)) => ended,
            Err(_) => Ended::Budget("timeout_seconds"),
        },
    };
    // The child is stopped and reaped before any verdict is recorded.
    let stopped = process.stop().await;
    let mut cost = charged.load(Ordering::SeqCst);
    // Unreported spend is reserved as for writers: this session is charged
    // the rest of the run's cost budget, so later sessions are skipped
    // rather than spend what the provider may already have billed.
    let reserve = !matches!(ended, Ended::Settled(_)) && in_flight.load(Ordering::Relaxed);
    if reserve {
        let before = spend.fetch_max(job.cost_budget, Ordering::SeqCst);
        cost = cost.saturating_add(job.cost_budget.saturating_sub(before));
    }
    end.usage = Usage {
        elapsed_seconds: 0,
        cost_usd_micros: cost,
        tokens: tokens.load(Ordering::SeqCst),
        cost_unreported: unreported.load(Ordering::SeqCst),
    };
    let reserve_note = if reserve {
        format!(
            "; Pi stopped before reporting its final usage, so the rest of the {}'s cost budget is reserved",
            job.run_noun
        )
    } else {
        String::new()
    };
    if let Err(error) = stopped {
        return stop(
            end,
            Stop::Failed(format!("process cleanup failed: {error}{reserve_note}")),
        );
    }
    end.result = match ended {
        Ended::Cancelled => Err(Stop::Cancelled(
            state.stop_reason(&format!("abort requested; Pi reaped{reserve_note}")),
        )),
        Ended::Budget(budget) => {
            let limit = match budget {
                "max_tokens" => job.max_tokens,
                "cost_usd_micros" => job.cost_budget,
                _ => job.timeout_seconds,
            };
            Err(Stop::Budget(
                budget,
                format!("budget exceeded: {budget} {limit}{reserve_note}"),
            ))
        }
        Ended::Failed(reason) => Err(Stop::Failed(format!("{reason}{reserve_note}"))),
        Ended::Settled(text) => Ok(text),
    };
    end
}

/// Run one explorer to its outcome through [`run_read_only`].
async fn explore(
    state: &AppState,
    job: Explorer,
    cancel: watch::Receiver<bool>,
    spend: &AtomicU64,
    secrets: &[String],
) -> Outcome {
    let started = std::time::Instant::now();
    let mut record = job.record.clone();
    let id = job.exploration_id.as_str();
    let finish = |mut record: ExplorerRecord,
                  outcome: &str,
                  reason: Option<String>,
                  result: Option<schema::ExplorerResult>| {
        record.outcome = outcome.into();
        record.reason = reason;
        record.usage.elapsed_seconds = crate::writer::charged_seconds(started.elapsed());
        record.finished_at = Some(now());
        finished_event(state, id, &record);
        Outcome {
            index: job.index,
            record,
            result,
        }
    };
    if *cancel.borrow() {
        let outcome = stopped_outcome(state);
        return finish(
            record,
            outcome,
            Some(state.stop_reason("cancelled before startup")),
            None,
        );
    }
    let session_dir = crate::agent_sandbox::real_dir(
        &state
            .config
            .data_dir
            .join("explorations")
            .join(id)
            .join(&record.id)
            .join("pi"),
    );
    let worktree = crate::agent_sandbox::real_path(&job.worktree);
    let message = schema::assignment_message(
        id,
        &record.id,
        &record.repository_id,
        &record.area,
        &job.head_commit,
        &job.known_checks,
    );
    let end = run_read_only(
        state,
        ReadOnlySession {
            run_id: id,
            agent: "explorer",
            agent_id: &record.id,
            run_noun: "exploration",
            project_id: &job.project_id,
            cwd: worktree.clone(),
            session_dir,
            system_prompt: schema::system_prompt(id, &record.repository_id, &record.area),
            message,
            provider: job.provider.clone(),
            model: job.model.clone(),
            timeout_seconds: job.timeout_seconds,
            max_tokens: job.max_tokens,
            cost_budget: job.cost_budget,
            started_fields: json!({"repository_id": record.repository_id, "area": record.area}),
        },
        cancel,
        spend,
    )
    .await;
    if end.sandbox.is_some() {
        record.sandbox = end.sandbox;
    }
    if !end.tools.is_empty() {
        record.tools = end.tools;
    }
    record.usage = end.usage;
    let text = match end.result {
        Ok(text) => text,
        Err(Stop::Cancelled(reason)) => {
            let outcome = stopped_outcome(state);
            return finish(record, outcome, Some(reason), None);
        }
        Err(Stop::Budget(budget, reason)) => {
            record.budget = Some(budget.into());
            return finish(record, "budget_exceeded", Some(reason), None);
        }
        Err(Stop::Failed(reason)) => {
            return finish(record, "failed", Some(reason), None);
        }
    };
    // The final message is untrusted data: validated in full or dropped.
    let rejected = |record: ExplorerRecord, reason: String, output: &str| {
        let mut record = record;
        let kept = keep_rejected(state, id, &record.id, output, secrets);
        let _ = state.event(
            id,
            "explorer.output_rejected",
            json!({
                "explorer_id": record.id,
                "reason": reason,
                "artifact": kept.as_ref().map(|k| k.artifact.clone()),
                "digest": kept.as_ref().map(|k| k.digest.clone()),
            }),
        );
        record.rejected_output = kept;
        finish(record, "invalid", Some(reason), None)
    };
    if text.len() > schema::MAX_FINAL_MESSAGE_BYTES {
        let mut cut = schema::MAX_FINAL_MESSAGE_BYTES;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        return rejected(
            record,
            format!(
                "the final message is larger than {} KiB",
                schema::MAX_FINAL_MESSAGE_BYTES / 1024
            ),
            &text[..cut],
        );
    }
    let assignment = Assignment {
        repository_id: &record.repository_id,
        area: &record.area,
        worktree: &worktree,
        known_secrets: secrets,
    };
    match schema::parse_result(&text, &assignment) {
        Ok(result) => {
            record.findings = result.findings.clone();
            record.offered = Offered {
                checks: result.check_recipes.len(),
                memory: result.memory_records.len(),
                tickets: result.tickets.len(),
            };
            finish(record, "valid", None, Some(result))
        }
        Err(reason) => rejected(record, reason, &text),
    }
}
