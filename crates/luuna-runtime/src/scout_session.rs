//! Ticket-scoped scouting (ADR 0103). `POST /api/v1/tickets/{id}/scouting`
//! starts a run (`metadata.kind = "scouting"`) of up to four sandboxed,
//! read-only Pi scouts, each on one slice of the ticket, sized by the
//! ticket's category (ADR 0109, `routing`): a feature gets three, a bug two,
//! a chore one, and a no-code ticket is refused. They run through the
//! explorer machinery of `explore_session` (`run_read_only`): the same scope
//! guard, OS sandbox, per-session token bound, run-wide cost budget and
//! accounting. Scouts read one Luuna-owned detached worktree per ticket
//! repository at the observed HEAD, with every `.luuna/` entry but the
//! allowed stores removed, and the ticket as assignment data. Each final
//! message is checked against `luuna-scout-result/1` (`scout_schema`).
//!
//! When the scouts settle, the runtime opens the ticket's next plan revision
//! through the ordinary plan-create handler (`writer::create_plan`), keyed by
//! the run so a retry never opens a second one, and refuses with `conflict`
//! when the ticket revision moved. Only at autonomy level `run` is the plan
//! offered to the project's standing approval policy; `propose` hands it to a person.
//!
//! The file under `scouting/` is the authority for the run; SQLite holds
//! its run record and events. A run the runtime no longer owns (a restart)
//! fails closed as interrupted when it is next read.
use crate::{
    explore::now,
    explore_schema::Usage,
    explore_session::{run_read_only, ReadOnlySession, Stop},
    internal, recover,
    scout_schema::{
        self as schema, Budgets, Document, ScoutRecord, DEFAULT_COST_USD_MICROS,
        DEFAULT_TIMEOUT_SECONDS, MAX_COST_USD_MICROS, MAX_SCOUTS, MAX_TIMEOUT_SECONDS,
        MAX_TOKENS_PER_SCOUT,
    },
    ApiError, AppState,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use luuna_domain::{Operation, RunState};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{atomic::AtomicU64, Arc},
};
use tokio::{sync::watch, task::JoinSet};

fn unprocessable(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::UNPROCESSABLE_ENTITY, message.into())
}
fn conflict(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::CONFLICT, message.into())
}
fn not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "scouting run not found".into())
}
fn ticket_not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "ticket not found".into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartScouting {
    /// Repeating a start with the same key returns the run it made.
    pub key: String,
    pub scouts: Option<u32>,
    pub cost_usd: Option<f64>,
    pub timeout_seconds: Option<u64>,
    pub provider: Option<String>,
    pub model: Option<String>,
    /// An earlier workflow of this ticket that spent its budget: its failing
    /// checks and review findings become the scouts' `prior_attempt`
    /// (luuna-020e).
    pub previous_workflow: Option<String>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        && !id.starts_with('.')
}

fn folder(state: &AppState) -> PathBuf {
    state.config.data_dir.join("scouting")
}

/// Write the run's file under the store lock, replacing it atomically.
fn save(state: &AppState, document: &mut Document) -> Result<(), String> {
    document.updated_at = now();
    let bytes = serde_json::to_vec_pretty(&*document).map_err(|e| e.to_string())?;
    let _store = state.store.lock().map_err(|e| e.to_string())?;
    let directory = folder(state);
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let path = directory.join(format!("{}.json", document.id));
    let temporary = directory.join(format!(".{}.json.tmp", document.id));
    std::fs::write(&temporary, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&temporary, &path).map_err(|e| e.to_string())
}

fn persist(state: &AppState, document: &mut Document) {
    if let Err(error) = save(state, document) {
        eprintln!(
            "luuna-runtime: cannot record scouting run {}: {error}",
            document.id
        );
    }
}

fn load(state: &AppState, id: &str) -> Result<Option<Document>, ApiError> {
    if !valid_id(id) {
        return Ok(None);
    }
    let _store = state.store.lock().map_err(internal)?;
    match std::fs::read(folder(state).join(format!("{id}.json"))) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(internal),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(internal(error)),
    }
}

/// Every recorded scouting run.
fn all(state: &AppState) -> Result<Vec<Document>, ApiError> {
    let _store = state.store.lock().map_err(internal)?;
    let entries = match std::fs::read_dir(folder(state)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(internal(error)),
    };
    let mut documents = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !name.ends_with(".json") {
            continue;
        }
        if let Ok(bytes) = std::fs::read(entry.path()) {
            if let Ok(document) = serde_json::from_slice::<Document>(&bytes) {
                documents.push(document);
            }
        }
    }
    Ok(documents)
}

fn owned(state: &AppState, id: &str) -> bool {
    recover(&state.active).contains_key(id)
}

/// The run as clients see it. A run whose worker the runtime no longer owns
/// (it stopped, crashed or restarted mid-run) fails closed as interrupted.
fn current(state: &AppState, mut document: Document) -> Document {
    if !document.terminal() && !owned(state, &document.id) {
        for scout in &mut document.scouts {
            if matches!(scout.state.as_str(), "pending" | "running") {
                scout.state = "interrupted".into();
            }
        }
        document.state = "failed".into();
        document.error =
            Some("interrupted: the runtime stopped while the scouting run was in progress".into());
        persist(state, &mut document);
        let _ = state.event(
            &document.id,
            "scouting.failed",
            json!({"scouting_id": document.id, "reason": document.error}),
        );
    }
    document
}

fn request_hash(
    budgets: &Budgets,
    provider: &Option<String>,
    model: &Option<String>,
    previous_workflow: &Option<String>,
) -> String {
    let mut request = json!({
        "scouts": budgets.scouts,
        "cost_usd_micros": budgets.cost_usd_micros,
        "timeout_seconds": budgets.timeout_seconds,
        "provider": provider,
        "model": model,
    });
    // Only when given, so runs started before luuna-020e keep their hash.
    if let Some(run) = previous_workflow {
        request["previous_workflow"] = json!(run);
    }
    luuna_domain::hash_value(&request).unwrap_or_default()
}

/// Most failing checks and review findings a `prior_attempt` carries.
const MAX_PRIOR_ITEMS: usize = 20;
/// How a scouting run that could not create its worktree ends; the steward
/// does not count it as the ticket's cycle (luuna-2529).
pub(crate) const WORKTREE_FAILURE: &str = "cannot create the scouting worktree";
/// Longest reason or finding explanation a `prior_attempt` carries, in bytes.
const MAX_PRIOR_TEXT: usize = 2000;

fn bounded(text: &str) -> String {
    if text.len() <= MAX_PRIOR_TEXT {
        return text.to_owned();
    }
    let mut end = MAX_PRIOR_TEXT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// What a workflow of `ticket_id` left when it stopped (luuna-020e): why its
/// newest candidate stopped, the checks that did not pass on the newest
/// candidate that ran checks, and the findings of the newest review that did
/// not pass. `None` when the run is not a workflow of that ticket or has no
/// candidate.
pub(crate) fn prior_attempt(
    store: &luuna_storage::Store,
    run_id: &str,
    ticket_id: &str,
) -> Option<Value> {
    let run = store.get_run(run_id).ok()??;
    if run.metadata["kind"] != "workflow" {
        return None;
    }
    let plan = store
        .get_plan(
            run.metadata["plan_id"].as_str()?,
            run.metadata["plan_revision"].as_u64()?,
        )
        .ok()??;
    if plan.ticket_id != ticket_id {
        return None;
    }
    let candidates = store.candidates(run_id).ok()?;
    let newest = candidates.last()?;
    let mut seen = BTreeSet::new();
    let failing_checks: Vec<Value> = candidates
        .iter()
        .rev()
        .find(|c| !c.results.is_empty())
        .map(|c| {
            c.results
                .iter()
                .rev()
                .filter(|r| {
                    seen.insert((r.repository_id.clone(), r.recipe_id.clone()))
                        && r.status != luuna_domain::CheckStatus::Passed
                })
                .take(MAX_PRIOR_ITEMS)
                .map(|r| {
                    json!({"repository": r.repository_id, "check": r.recipe_id,
                        "status": r.status})
                })
                .collect()
        })
        .unwrap_or_default();
    let review_findings: Vec<Value> = candidates
        .iter()
        .rev()
        .filter_map(|c| c.review.as_ref())
        .find(|r| r.verdict != luuna_domain::ReviewVerdict::Passed)
        .map(|review| {
            review
                .findings
                .iter()
                .take(MAX_PRIOR_ITEMS)
                .map(|f| {
                    json!({"severity": f.severity, "path": f.path, "line": f.line,
                        "explanation": bounded(&f.explanation)})
                })
                .collect()
        })
        .unwrap_or_default();
    Some(json!({
        "run": run_id,
        "reason": bounded(newest.reason.as_deref().unwrap_or("no reason recorded")),
        "failing_checks": failing_checks,
        "review_findings": review_findings,
    }))
}

/// Remove the scouting worktrees an unowned run left behind.
async fn remove_worktrees(
    state: &AppState,
    document: &Document,
    roots: &BTreeMap<String, PathBuf>,
) {
    let base = state.config.data_dir.join("worktrees").join(&document.id);
    for repository in &document.repositories {
        let (Some(repository_id), Some(path)) = (
            repository["repository_id"].as_str(),
            repository["worktree"].as_str(),
        ) else {
            continue;
        };
        let path = PathBuf::from(path);
        if !path.starts_with(&base) || !path.exists() {
            continue;
        }
        if let Some(root) = roots.get(repository_id) {
            let _ = state.git.remove_worktree(root, &path).await;
        }
    }
    if base.exists() {
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// `POST /api/v1/tickets/{id}/scouting`: start a scouting run. Every
/// refusal happens before any state changes.
pub async fn start(
    State(state): State<AppState>,
    Path(ticket_id): Path<String>,
    Json(request): Json<StartScouting>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if !valid_id(&ticket_id) {
        return Err(ticket_not_found());
    }
    if request.key.is_empty()
        || request.key.len() > 128
        || !request.key.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(unprocessable(
            "key must be 1 to 128 visible ASCII characters",
        ));
    }
    if request
        .scouts
        .is_some_and(|scouts| !(1..=MAX_SCOUTS).contains(&scouts))
    {
        return Err(unprocessable(format!(
            "scouts must be between 1 and {MAX_SCOUTS}"
        )));
    }
    let cost_usd_micros = match request.cost_usd {
        None => DEFAULT_COST_USD_MICROS,
        Some(cost)
            if cost.is_finite() && cost > 0.0 && cost <= MAX_COST_USD_MICROS as f64 / 1e6 =>
        {
            ((cost * 1_000_000.0).round() as u64).max(1)
        }
        Some(_) => {
            return Err(unprocessable(format!(
                "cost_usd must be above 0 and at most {}",
                MAX_COST_USD_MICROS / 1_000_000
            )))
        }
    };
    let timeout_seconds = request.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT_SECONDS);
    if !(1..=MAX_TIMEOUT_SECONDS).contains(&timeout_seconds) {
        return Err(unprocessable(format!(
            "timeout_seconds must be between 1 and {MAX_TIMEOUT_SECONDS}"
        )));
    }
    let ticket = state
        .store
        .lock()
        .map_err(internal)?
        .get_ticket(&ticket_id)
        .map_err(internal)?
        .ok_or_else(ticket_not_found)?;
    let provider = request
        .provider
        .clone()
        .or_else(|| state.config.provider.clone())
        .filter(|s| !s.is_empty());
    let model = request
        .model
        .clone()
        .or_else(|| state.config.model.clone())
        .filter(|s| !s.is_empty());
    if provider.is_none()
        || model.is_none()
        || provider.as_ref().is_some_and(|s| s.len() > 128)
        || model.as_ref().is_some_and(|s| s.len() > 256)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            crate::defaults::GUIDANCE.into(),
        ));
    }
    let documents = all(&state)?;
    // A same-key retry replays its run before the ticket's current category
    // is read: an omitted scout count means the count that run resolved, so
    // editing the ticket's type or labels never turns a replay into a 409.
    if let Some(existing) = documents
        .iter()
        .find(|d| d.ticket_id == ticket_id && d.key == request.key)
    {
        let replayed = Budgets {
            scouts: request.scouts.unwrap_or(existing.budgets.scouts),
            cost_usd_micros,
            timeout_seconds,
            max_tokens: MAX_TOKENS_PER_SCOUT,
        };
        if existing.request_hash
            != request_hash(&replayed, &provider, &model, &request.previous_workflow)
        {
            return Err(conflict(
                "this key already started a scouting run with a different request",
            ));
        }
        let document = current(&state, existing.clone());
        return Ok((StatusCode::OK, Json(document.view())));
    }
    // The ticket's category sizes a new run (ADR 0109).
    let category = ticket.category();
    if category == luuna_domain::TicketCategory::NoCode {
        return Err(unprocessable(
            "this ticket is labelled no-code: a person verifies, folds or decides it, so it is never scouted; remove the no-code label to plan it",
        ));
    }
    let areas = crate::routing::route(category).scout_areas(request.scouts);
    let budgets = Budgets {
        scouts: areas.len() as u32,
        cost_usd_micros,
        timeout_seconds,
        max_tokens: MAX_TOKENS_PER_SCOUT,
    };
    let hash = request_hash(&budgets, &provider, &model, &request.previous_workflow);
    let prior_attempt = match &request.previous_workflow {
        None => None,
        Some(run) => {
            let store = state.store.lock().map_err(internal)?;
            Some(prior_attempt(&store, run, &ticket.id).ok_or_else(|| {
                unprocessable(format!(
                    "previous_workflow {run} is not a workflow of this ticket with a candidate"
                ))
            })?)
        }
    };
    let (registrations, manifest) = {
        let store = state.store.lock().map_err(internal)?;
        (
            store.repositories(&ticket.project_id).map_err(internal)?,
            store
                .current_manifest(&ticket.project_id)
                .map_err(internal)?,
        )
    };
    if manifest.is_none() {
        return Err(unprocessable("confirm a manifest before scouting a plan"));
    }
    let all_roots: BTreeMap<String, PathBuf> = registrations
        .iter()
        .map(|r| (r.repository_id.clone(), PathBuf::from(&r.local_path)))
        .collect();
    let mut repositories = Vec::new();
    let mut roots = BTreeMap::new();
    for repository_id in &ticket.repository_ids {
        let registration = registrations
            .iter()
            .find(|r| &r.repository_id == repository_id)
            .ok_or_else(|| {
                unprocessable(format!(
                    "repository {repository_id} of the ticket is not registered"
                ))
            })?;
        let root = PathBuf::from(&registration.local_path);
        let observation = state
            .git
            .inspect(&root)
            .await
            .map_err(|error| unprocessable(format!("repository {repository_id}: {error}")))?;
        registration
            .observation
            .identity
            .matches(&observation.identity)
            .map_err(|error| {
                crate::projects::identity_changed(&ticket.project_id, repository_id, error)
            })?;
        repositories.push(json!({
            "repository_id": repository_id,
            "head_commit": observation.head_commit,
        }));
        roots.insert(repository_id.clone(), root);
    }
    if repositories.is_empty() {
        return Err(unprocessable("the ticket names no repository"));
    }
    for document in &documents {
        if document.ticket_id == ticket_id && owned(&state, &document.id) {
            return Err(conflict(format!(
                "scouting run {} of this ticket is still running; wait for it or cancel it",
                document.id
            )));
        }
    }
    for document in documents.iter().filter(|d| !owned(&state, &d.id)) {
        remove_worktrees(&state, document, &all_roots).await;
    }
    let id = format!("scouting-{}", uuid::Uuid::new_v4());
    let created = now();
    let mut document = Document {
        id: id.clone(),
        ticket_id: ticket.id.clone(),
        project_id: ticket.project_id.clone(),
        ticket_revision: ticket.revision,
        state: "queued".into(),
        scouts: areas.iter().map(|area| ScoutRecord::new(area)).collect(),
        plan_id: None,
        plan_revision: None,
        plan_hash: None,
        provenance: None,
        approval: None,
        error: None,
        usage: Usage::default(),
        created_at: created.clone(),
        updated_at: created,
        key: request.key.clone(),
        request_hash: hash,
        budgets,
        provider: provider.clone(),
        model: model.clone(),
        repositories,
        prior_attempt,
        children: Vec::new(),
    };
    let (sender, receiver) = watch::channel(false);
    {
        // The run, its file and its worker are registered together under the
        // active map's lock, so a concurrent start of this ticket sees it.
        let mut active = state.active.lock().map_err(internal)?;
        if let Some(other) = all(&state)?.iter().find(|d| {
            d.ticket_id == ticket_id && (active.contains_key(&d.id) || d.key == request.key)
        }) {
            return Err(conflict(format!(
                "scouting run {} of this ticket was started concurrently",
                other.id
            )));
        }
        if active.len() >= crate::active_run_limit() {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "four runs are already active".into(),
            ));
        }
        state
            .store
            .lock()
            .map_err(internal)?
            .create_run(
                &id,
                &ticket.project_id,
                json!({
                    "kind": "scouting",
                    "ticket_id": ticket.id,
                    "ticket_revision": ticket.revision,
                    "provider": provider,
                    "model": model,
                    "scouts": document.budgets.scouts,
                    "category": category.as_str(),
                }),
            )
            .map_err(internal)?;
        if let Err(error) = save(&state, &mut document) {
            let _ = state.finish(
                &id,
                RunState::Failed,
                json!({"reason": "cannot record the scouting file"}),
            );
            return Err(internal(error));
        }
        active.insert(id.clone(), sender);
    }
    let _ = state.event(
        &id,
        "scouting.started",
        json!({
            "scouting_id": id,
            "ticket_id": ticket.id,
            "ticket_revision": ticket.revision,
            "areas": document.scouts.iter().map(|s| s.area.clone()).collect::<Vec<_>>(),
            "category": category.as_str(),
            "budgets": document.budgets,
            "previous_workflow": request.previous_workflow,
        }),
    );
    if let Ok(mut store) = state.store.lock() {
        let _ = store.record_project_event(
            &ticket.project_id,
            "scouting.started",
            json!({"scouting_id": id, "ticket_id": ticket.id}),
        );
    }
    let body = document.view();
    state.spawn_supervised(
        id.clone(),
        worker(state.clone(), document, ticket, roots, receiver),
    );
    Ok((StatusCode::ACCEPTED, Json(body)))
}

/// `GET /api/v1/scouting/{id}`.
pub async fn show(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let document = load(&state, &id)?.ok_or_else(not_found)?;
    Ok(Json(current(&state, document).view()))
}

/// `POST /api/v1/scouting/{id}/cancel`: stop the scouts; a settled run
/// answers with its state, as a repeated cancel of a run does.
pub async fn cancel(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let document = load(&state, &id)?.ok_or_else(not_found)?;
    if recover(&state.active)
        .get(&id)
        .is_some_and(|sender| sender.send(true).is_ok())
    {
        return Ok((StatusCode::ACCEPTED, Json(document.view())));
    }
    let document = load(&state, &id)?.ok_or_else(not_found)?;
    Ok((StatusCode::OK, Json(current(&state, document).view())))
}

fn sum_usage(document: &mut Document) {
    let mut total = Usage::default();
    for scout in &document.scouts {
        total.elapsed_seconds = total
            .elapsed_seconds
            .saturating_add(scout.usage.elapsed_seconds);
        total.cost_usd_micros = total
            .cost_usd_micros
            .saturating_add(scout.usage.cost_usd_micros);
        total.tokens = total.tokens.saturating_add(scout.usage.tokens);
        total.cost_unreported |= scout.usage.cost_unreported;
    }
    document.usage = total;
}

/// Settle the run: the file first, then the run record and events.
fn settle(state: &AppState, document: &mut Document, outcome: &str, error: Option<String>) {
    sum_usage(document);
    document.state = outcome.into();
    document.error = error.clone();
    persist(state, document);
    let (run_state, event) = match outcome {
        "settled" => (RunState::Completed, "scouting.settled"),
        "cancelled" => (state.stop_run_state(), "scouting.failed"),
        _ => (RunState::Failed, "scouting.failed"),
    };
    let payload = json!({
        "scouting_id": document.id,
        "state": document.state,
        "reason": error,
        "plan_id": document.plan_id,
        "plan_hash": document.plan_hash,
        "approval": document.approval,
        "usage": document.usage,
    });
    let _ = state.event(&document.id, event, payload.clone());
    let _ = state.finish(&document.id, run_state, payload.clone());
    if let Ok(mut store) = state.store.lock() {
        let _ = store.record_project_event(&document.project_id, event, payload);
    }
}

fn scout_finished(state: &AppState, id: &str, scout: &ScoutRecord) {
    let _ = state.event(
        id,
        "scouting.scout_finished",
        json!({
            "scouting_id": id,
            "area": scout.area,
            "state": scout.state,
            "reason": scout.reason,
            "budget": scout.budget,
            "result_hash": scout.result_hash,
            "usage": scout.usage,
        }),
    );
}

/// Remove every `.luuna/` entry of a scouting worktree that is not an allowed
/// store, so imported history is never in reach of a scout.
fn prune_stores(worktree: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(worktree.join(".luuna")) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if schema::ALLOWED_STORES.contains(&name.as_str()) {
            continue;
        }
        let path = entry.path();
        let _ = match entry.file_type() {
            Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(&path),
            _ => std::fs::remove_file(&path),
        };
    }
}

struct ScoutJob {
    index: usize,
    id: String,
    project_id: String,
    area: String,
    root: PathBuf,
    message: String,
    provider: Option<String>,
    model: Option<String>,
    budgets: Budgets,
    repositories: Vec<String>,
}

async fn scout(
    state: AppState,
    job: ScoutJob,
    cancel: watch::Receiver<bool>,
    spend: Arc<AtomicU64>,
    secrets: Arc<Vec<String>>,
) -> (usize, ScoutRecord) {
    let started = std::time::Instant::now();
    let mut record = ScoutRecord::new(&job.area);
    let agent_id = record.id();
    let session_dir = crate::agent_sandbox::real_dir(
        &state
            .config
            .data_dir
            .join("scouting-sessions")
            .join(&job.id)
            .join(&agent_id)
            .join("pi"),
    );
    let end = run_read_only(
        &state,
        ReadOnlySession {
            run_id: &job.id,
            agent: "scout",
            agent_id: &agent_id,
            run_noun: "scouting run",
            project_id: &job.project_id,
            cwd: job.root.clone(),
            session_dir,
            system_prompt: schema::system_prompt(&job.id, &job.area),
            message: job.message.clone(),
            provider: job.provider.clone(),
            model: job.model.clone(),
            timeout_seconds: job.budgets.timeout_seconds,
            max_tokens: job.budgets.max_tokens,
            cost_budget: job.budgets.cost_usd_micros,
            started_fields: json!({"area": job.area}),
        },
        cancel,
        &spend,
    )
    .await;
    record.usage = end.usage;
    record.usage.elapsed_seconds = crate::writer::charged_seconds(started.elapsed());
    match end.result {
        Err(Stop::Cancelled(reason)) => {
            record.state = if state.shutting_down() {
                "interrupted"
            } else {
                "cancelled"
            }
            .into();
            record.reason = Some(reason);
        }
        Err(Stop::Budget(budget, reason)) => {
            record.state = "budget_exceeded".into();
            record.budget = Some(budget.into());
            record.reason = Some(reason);
        }
        Err(Stop::Failed(reason)) => {
            record.state = "failed".into();
            record.reason = Some(reason);
        }
        Ok(text) if text.len() > schema::MAX_FINAL_MESSAGE_BYTES => {
            record.state = "invalid".into();
            record.reason = Some(format!(
                "the final message is larger than {} KiB",
                schema::MAX_FINAL_MESSAGE_BYTES / 1024
            ));
        }
        Ok(text) => {
            let assignment = schema::Assignment {
                area: &job.area,
                root: &job.root,
                repositories: &job.repositories,
                known_secrets: &secrets,
            };
            match schema::parse_result(&text, &assignment) {
                Ok(result) => {
                    record.state = "valid".into();
                    record.result_hash = Some(result.hash());
                    record.result = Some(result);
                }
                Err(reason) => {
                    record.state = "invalid".into();
                    record.reason = Some(reason);
                }
            }
        }
    }
    scout_finished(&state, &job.id, &record);
    (job.index, record)
}

pub(crate) async fn worker(
    state: AppState,
    mut document: Document,
    ticket: luuna_domain::Ticket,
    roots: BTreeMap<String, PathBuf>,
    mut cancel: watch::Receiver<bool>,
) {
    let id = document.id.clone();
    let stopped_state = |state: &AppState| {
        if state.shutting_down() {
            "failed"
        } else {
            "cancelled"
        }
    };
    if *cancel.borrow() {
        let outcome = stopped_state(&state);
        for scout in &mut document.scouts {
            scout.state = "cancelled".into();
        }
        settle(
            &state,
            &mut document,
            outcome,
            Some(state.stop_reason("cancelled before startup")),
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
                    json!({}),
                )
                .map_err(|e| e.to_string())
        });
    if running.is_err() {
        settle(
            &state,
            &mut document,
            "failed",
            Some("cannot persist the scouting run's start".into()),
        );
        return;
    }
    document.state = "running".into();
    persist(&state, &mut document);
    // One worktree per ticket repository under one root, its path recorded
    // before Git creates it so a crash leaves it findable.
    let base = state.config.data_dir.join("worktrees").join(&id);
    let mut failure: Option<String> = None;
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
        let path = base.join(&repository_id);
        document.repositories[index]["worktree"] = json!(path.to_string_lossy());
        persist(&state, &mut document);
        let Some(root) = roots.get(&repository_id) else {
            failure = Some(format!(
                "repository {repository_id} has no registered checkout"
            ));
            break;
        };
        let created = tokio::select! {
            biased;
            _ = cancel.changed() => { stopped = true; break; }
            created = state.git.add_detached_worktree(root, &path, &head) => created,
        };
        match created {
            Ok(()) => {
                prune_stores(&path);
                let _ = state.event(
                    &id,
                    "worktree.created",
                    json!({"repository_id": repository_id, "base_commit": head}),
                );
            }
            Err(error) => {
                failure = Some(format!("{WORKTREE_FAILURE} of {repository_id}: {error}"));
                break;
            }
        }
    }
    let repository_ids: Vec<String> = document
        .repositories
        .iter()
        .filter_map(|r| r["repository_id"].as_str().map(str::to_owned))
        .collect();
    if stopped || failure.is_some() {
        for scout in &mut document.scouts {
            scout.state = if stopped { "cancelled" } else { "skipped" }.into();
        }
        remove_worktrees(&state, &document, &roots).await;
        if stopped {
            let outcome = stopped_state(&state);
            settle(
                &state,
                &mut document,
                outcome,
                Some(state.stop_reason("the scouting run was cancelled")),
            );
        } else {
            settle(&state, &mut document, "failed", failure);
        }
        return;
    }
    let root = crate::agent_sandbox::real_dir(&base);
    let secrets = Arc::new(crate::writer::known_secrets(&state));
    let spend = Arc::new(AtomicU64::new(0));
    let runtime = tokio::runtime::Handle::current();
    let mut set: JoinSet<(usize, ScoutRecord)> = JoinSet::new();
    for (index, record) in document.scouts.iter_mut().enumerate() {
        record.state = "running".into();
        let job = ScoutJob {
            index,
            id: id.clone(),
            project_id: document.project_id.clone(),
            area: record.area.clone(),
            root: root.clone(),
            message: schema::assignment_message(
                &id,
                &record.area,
                &ticket,
                &document.repositories,
                document.prior_attempt.as_ref(),
            ),
            provider: document.provider.clone(),
            model: document.model.clone(),
            budgets: document.budgets.clone(),
            repositories: repository_ids.clone(),
        };
        let (task_state, task_cancel, task_spend, task_secrets, handle) = (
            state.clone(),
            cancel.clone(),
            spend.clone(),
            secrets.clone(),
            runtime.clone(),
        );
        // Scouts write SQLite events, so each runs on the bounded blocking
        // pool as explorers do (ADR 0015).
        set.spawn_blocking(move || {
            handle.block_on(scout(
                task_state,
                job,
                task_cancel,
                task_spend,
                task_secrets,
            ))
        });
    }
    persist(&state, &mut document);
    while let Some(joined) = set.join_next().await {
        if let Ok((index, record)) = joined {
            document.scouts[index] = record;
        }
        persist(&state, &mut document);
    }
    for scout in &mut document.scouts {
        if scout.state == "running" {
            scout.state = "failed".into();
            scout.reason = Some("internal error: the scout stopped unexpectedly".into());
        }
    }
    remove_worktrees(&state, &document, &roots).await;
    let _ = std::fs::remove_dir_all(state.config.data_dir.join("scouting-sessions").join(&id));
    if *cancel.borrow() {
        let outcome = stopped_state(&state);
        settle(
            &state,
            &mut document,
            outcome,
            Some(state.stop_reason("abort requested; scouts stopped, worktrees removed")),
        );
        return;
    }
    if let Some(over) = document
        .scouts
        .iter()
        .find(|s| s.state == "budget_exceeded")
    {
        let reason = format!(
            "budget exceeded: scout {} stopped ({}); no plan was proposed",
            over.area,
            over.reason.clone().unwrap_or_default()
        );
        settle(&state, &mut document, "failed", Some(reason));
        return;
    }
    let valid: Vec<&schema::ScoutResult> = document
        .scouts
        .iter()
        .filter_map(|s| s.result.as_ref())
        .collect();
    if valid.is_empty() {
        let summary = document
            .scouts
            .iter()
            .map(|s| format!("{} {}", s.area, s.state))
            .collect::<Vec<_>>()
            .join(", ");
        settle(
            &state,
            &mut document,
            "failed",
            Some(format!("no scout returned a valid result ({summary})")),
        );
        return;
    }
    propose(&state, &mut document, &ticket).await;
}

/// The plan request the scouts' valid results propose: one implementer task
/// per ticket repository a scout named a path in, the union of those paths,
/// the ticket's criteria then the proposed ones. Workflow budgets are resolved
/// separately at proposal time, never inherited from scouting.
/// `None` when no scout named a path.
fn plan_request(
    document: &Document,
    ticket: &luuna_domain::Ticket,
) -> Option<crate::writer::CreatePlan> {
    let repositories: Vec<String> = ticket.repository_ids.clone();
    let mut paths: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut criteria: Vec<String> = ticket.acceptance_criteria.clone();
    // A bug or a chore keeps (nearly) the ticket's own criteria; only a
    // feature-sized ticket lets the scouts widen the plan (ADR 0109).
    let limit = (ticket.acceptance_criteria.len()
        + crate::routing::route(ticket.category()).extra_criteria)
        .min(schema::MAX_PLAN_CRITERIA);
    for result in document.scouts.iter().filter_map(|s| s.result.as_ref()) {
        for path in &result.proposal.paths {
            if let Some((repository, relative)) = schema::split_path(path, &repositories) {
                paths
                    .entry(repository.to_owned())
                    .or_default()
                    .insert(relative.to_owned());
            }
        }
        for criterion in &result.proposal.criteria {
            if !criteria.contains(criterion) && criteria.len() < limit {
                criteria.push(criterion.clone());
            }
        }
    }
    if paths.is_empty() {
        return None;
    }
    let single = paths.len() == 1;
    let tasks: Vec<crate::writer::PlanTaskRequest> = paths
        .into_iter()
        .map(|(repository_id, paths)| {
            // A repository named whole (`.`) covers every narrower path.
            let paths: Vec<String> = if paths.contains(".") {
                vec![".".into()]
            } else {
                paths.into_iter().collect()
            };
            crate::writer::PlanTaskRequest {
                id: if single {
                    "implement".into()
                } else {
                    format!("implement-{repository_id}")
                },
                repository_id,
                paths,
                operations: vec![Operation::Read, Operation::Write],
                acceptance_criteria: criteria.clone(),
                depends_on: Vec::new(),
                role: luuna_domain::TaskRole::Implementer.as_str().into(),
                derived_from_task: None,
            }
        })
        .collect();
    let workers = tasks.len() as u32;
    let (task, tasks) = if single {
        (tasks.into_iter().next(), Vec::new())
    } else {
        (None, tasks)
    };
    Some(crate::writer::CreatePlan {
        max_task_repairs: None,
        task,
        tasks,
        permissions: BTreeMap::new(),
        dependency_overrides: Vec::new(),
        budgets: crate::writer::BudgetRequest {
            max_workers: workers,
            max_attempts: 3,
            timeout_seconds: 3600,
            cost_usd_micros: 1_000_000,
        },
        component_context: None,
        idempotency_key: Some(format!("scouting:{}", document.id)),
        checks: Vec::new(),
    })
}

/// Three validation passes (initial plus two repairs), plus 30 minutes for
/// implementation/review; at least one hour, capped at the domain's day limit.
fn plan_timeout(setting: &luuna_domain::AutonomySetting, baseline_seconds: u64) -> u64 {
    setting.plan_timeout_seconds.unwrap_or_else(|| {
        baseline_seconds
            .saturating_mul(3)
            .saturating_add(1800)
            .clamp(3600, 86_400)
    })
}

/// Both manual and steward scouting use current owner-controlled settings at
/// proposal time. No new scouting request inputs or persisted document fields:
/// old documents remain readable and an existing plan's idempotency key is unchanged.
fn resolve_plan_budgets(
    state: &AppState,
    project: &str,
    ticket: &luuna_domain::Ticket,
    budgets: &mut crate::writer::BudgetRequest,
) -> Result<(), String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    let setting = store
        .autonomy(project)
        .map_err(|e| e.to_string())?
        .and_then(|r| r.setting)
        .unwrap_or_default();
    setting.validate().map_err(|e| e.to_string())?;
    let mut seconds = 0u64;
    for repository in &ticket.repository_ids {
        if let Some(baseline) = store
            .latest_baseline(project, repository)
            .map_err(|e| e.to_string())?
        {
            if baseline.status == luuna_domain::BaselineStatus::Passed {
                if let Some(finished) = baseline.finished_at.as_deref() {
                    seconds =
                        seconds.saturating_add(baseline_seconds(&baseline.started_at, finished));
                }
            }
        }
    }
    budgets.timeout_seconds = plan_timeout(&setting, seconds);
    budgets.cost_usd_micros = (setting.plan_cost_usd.unwrap_or(1.0) * 1_000_000.0).round() as u64;
    budgets.max_attempts = setting.plan_attempts.unwrap_or(3);
    if let Some(policy) = store
        .approval_policy(project)
        .map_err(|e| e.to_string())?
        .and_then(|r| r.policy)
    {
        clamp_plan_policy(budgets, policy.max_cost_usd, policy.max_attempts);
    }
    if budgets.cost_usd_micros == 0 || budgets.max_attempts == 0 {
        return Err("standing policy cannot accommodate a domain-valid plan budget; a person must review the settings".into());
    }
    Ok(())
}

fn clamp_plan_policy(budgets: &mut crate::writer::BudgetRequest, cost: f64, attempts: u32) {
    budgets.cost_usd_micros = budgets
        .cost_usd_micros
        .min((cost * 1_000_000.0).round() as u64);
    budgets.max_attempts = budgets.max_attempts.min(attempts);
}

fn baseline_seconds(started: &str, finished: &str) -> u64 {
    let (Ok(started), Ok(finished)) = (
        chrono::DateTime::parse_from_rfc3339(started),
        chrono::DateTime::parse_from_rfc3339(finished),
    ) else {
        return 0;
    };
    let millis = finished.signed_duration_since(started).num_milliseconds();
    if millis <= 0 {
        0
    } else {
        (millis as u64).saturating_add(999) / 1000
    }
}

/// Open the ticket's next plan revision from the valid results, refusing
/// with `conflict` if the ticket moved, then offer it to the standing policy.
async fn propose(state: &AppState, document: &mut Document, ticket: &luuna_domain::Ticket) {
    let moved = |state: &AppState, document: &Document| -> Option<u64> {
        let revision = state
            .store
            .lock()
            .ok()?
            .get_ticket(&document.ticket_id)
            .ok()??
            .revision;
        (revision != document.ticket_revision).then_some(revision)
    };
    if let Some(revision) = moved(state, document) {
        let reason = format!(
            "conflict: ticket {} moved from revision {} to {revision} while scouting; scout it again",
            document.ticket_id, document.ticket_revision
        );
        settle(state, document, "conflict", Some(reason));
        return;
    }
    let Some(mut request) = plan_request(document, ticket) else {
        settle(
            state,
            document,
            "failed",
            Some("no scout proposed a path in the ticket's repositories".into()),
        );
        return;
    };
    // A testing-setup ticket establishes the baseline in one plan; a part is
    // planned whole. Neither is broken down.
    if ticket.purpose.is_feature()
        && !ticket.labels.iter().any(|l| l == BREAKDOWN_PART)
        && oversized_request(&request)
    {
        break_down(state, document, ticket).await;
        return;
    }
    if let Err(reason) =
        resolve_plan_budgets(state, &document.project_id, ticket, &mut request.budgets)
    {
        settle(state, document, "failed", Some(reason));
        return;
    }
    let opened = crate::writer::create_plan(
        State(state.clone()),
        Path(document.ticket_id.clone()),
        Json(request),
    )
    .await;
    let plan = match opened {
        Ok((_, Json(opened))) => opened.plan,
        Err(ApiError(status, message)) => {
            let outcome = if status == StatusCode::CONFLICT && moved(state, document).is_some() {
                "conflict"
            } else {
                "failed"
            };
            settle(
                state,
                document,
                outcome,
                Some(format!("the plan revision was refused: {message}")),
            );
            return;
        }
    };
    let result_hashes: Vec<String> = document
        .scouts
        .iter()
        .filter_map(|s| s.result_hash.clone())
        .collect();
    let provenance = json!({"scouting_id": document.id, "result_hashes": result_hashes});
    document.plan_id = Some(plan.id.clone());
    document.plan_revision = Some(plan.revision);
    document.plan_hash = Some(plan.hash.clone());
    document.provenance = Some(provenance.clone());
    persist(state, document);
    let proposed = json!({
        "scouting_id": document.id,
        "ticket_id": document.ticket_id,
        "plan_id": plan.id,
        "plan_revision": plan.revision,
        "plan_hash": plan.hash,
        "provenance": provenance,
    });
    let _ = state.event(&document.id, "scouting.plan_proposed", proposed.clone());
    if let Ok(mut store) = state.store.lock() {
        let _ =
            store.record_project_event(&document.project_id, "scouting.plan_proposed", proposed);
    }
    if plan.ticket_revision != document.ticket_revision {
        let reason = format!(
            "conflict: the plan revision binds ticket revision {}, not the scouted {}",
            plan.ticket_revision, document.ticket_revision
        );
        settle(state, document, "conflict", Some(reason));
        return;
    }
    // Read the current level at settlement, not the level when scouting started.
    // Missing settings and failed reads must never authorize policy approval.
    let level = state.store.lock().ok().and_then(|store| {
        store
            .autonomy(&document.project_id)
            .ok()
            .flatten()
            .and_then(|record| record.setting)
            .map(|setting| setting.level)
    });
    match level {
        Some(luuna_domain::AutonomyLevel::Run) => {
            document.approval = try_approve(state, document, &plan.id).await;
        }
        Some(luuna_domain::AutonomyLevel::Propose) => {
            crate::steward::needs_human(
                state,
                &document.project_id,
                &document.ticket_id,
                &plan.id,
                plan.revision,
                json!([]),
                "level propose: the plan waits for a person's approval",
            )
            .await;
        }
        _ => {}
    }
    settle(state, document, "settled", None);
}

/// The label of a child ticket a breakdown created (luuna-e286). A part is
/// planned whole, never broken down again, so a breakdown cannot recurse.
pub(crate) const BREAKDOWN_PART: &str = "breakdown-part";

/// A part's labels: the parent's, without `needs-human`, plus the part
/// marker. Labels past the limit are dropped from the end, but never one the
/// project's `pick_up` names.
fn part_labels(parent: &[String], pick_up: &[String]) -> Vec<String> {
    let mut labels: Vec<String> = parent
        .iter()
        .filter(|l| l.as_str() != crate::steward::NEEDS_HUMAN && l.as_str() != BREAKDOWN_PART)
        .cloned()
        .collect();
    labels.sort_by_key(|l| !pick_up.contains(l));
    labels.truncate(luuna_domain::MAX_TICKET_LABELS - 1);
    labels.sort_by_key(|l| parent.iter().position(|p| p == l));
    labels.push(BREAKDOWN_PART.into());
    labels
}

/// Whether the plan request writes more than one writer attempt can
/// (`scout_schema::oversized`), counting `<repository>/<path>`.
fn oversized_request(request: &crate::writer::CreatePlan) -> bool {
    let paths: Vec<String> = request
        .task
        .iter()
        .chain(request.tasks.iter())
        .flat_map(|task| {
            task.paths
                .iter()
                .map(move |path| format!("{}/{path}", task.repository_id))
        })
        .collect();
    schema::oversized(paths.iter())
}

/// One child ticket a breakdown files, before it is created.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Child {
    title: String,
    intent: String,
    paths: Vec<String>,
    criteria: Vec<String>,
}

/// The ordered parts an oversized proposal splits into: the first proposed
/// breakdown of the scouts in their order, or else one part per subsystem in
/// the order the scouts first named it. `"scouts"` or `"subsystems"` says
/// which.
fn parts(document: &Document) -> (Vec<schema::Part>, &'static str) {
    let results: Vec<&schema::ScoutResult> = document
        .scouts
        .iter()
        .filter_map(|s| s.result.as_ref())
        .collect();
    if let Some(parts) = results.iter().find_map(|r| r.proposal.parts.clone()) {
        return (parts, "scouts");
    }
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for path in results.iter().flat_map(|r| r.proposal.paths.iter()) {
        let key = schema::subsystem(path);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, paths)) if !paths.contains(path) => paths.push(path.clone()),
            Some(_) => {}
            None => groups.push((key, vec![path.clone()])),
        }
    }
    // More subsystems than parts: the last part takes the rest.
    while groups.len() > schema::MAX_PARTS {
        let (key, paths) = groups.pop().unwrap_or_default();
        if let Some((last, rest)) = groups.last_mut() {
            last.push_str(&format!(" and {key}"));
            rest.extend(paths);
        }
    }
    let parts = groups
        .into_iter()
        .map(|(key, paths)| schema::Part {
            title: key.clone(),
            intent: format!("Make the part of the parent ticket that lives in {key}."),
            criteria: vec![format!(
                "{key} does its share of the parent ticket and the code it touches still builds and passes its tests"
            )],
            paths,
        })
        .collect();
    (parts, "subsystems")
}

/// The child tickets of `ticket`'s breakdown, in order: titles numbered
/// `part n of N`, intents that name the parent, its intent and its criteria
/// as context, the part's own paths and criteria.
fn children(ticket: &luuna_domain::Ticket, parts: &[schema::Part]) -> Vec<Child> {
    let total = parts.len();
    parts
        .iter()
        .enumerate()
        .map(|(index, part)| {
            let title = bounded_title(&format!(
                "{}, part {} of {total}: {}",
                ticket.title,
                index + 1,
                part.title
            ));
            let earlier = if index == 0 {
                "It is the first part.".to_owned()
            } else {
                format!("Parts 1 to {index} come first and are merged before it.")
            };
            let mut intent = format!(
                "Part {} of {total} of ticket {} ({}), which scouting found too big for one writer attempt. {earlier}\n\n\
                 This part: {}\n\nChange only: {}\n\n\
                 The parent ticket, as context (the other parts do the rest):\n{}\n\nThe parent's criteria:\n- {}",
                index + 1,
                ticket.id,
                ticket.title,
                part.intent,
                part.paths.join(", "),
                ticket.intent,
                ticket.acceptance_criteria.join("\n- "),
            );
            if intent.len() > luuna_domain::MAX_TICKET_INTENT_BYTES {
                let mut end = luuna_domain::MAX_TICKET_INTENT_BYTES;
                while !intent.is_char_boundary(end) {
                    end -= 1;
                }
                intent.truncate(end);
            }
            Child {
                title,
                intent,
                paths: part.paths.clone(),
                criteria: part
                    .criteria
                    .iter()
                    .take(luuna_domain::MAX_ACCEPTANCE_CRITERIA)
                    .cloned()
                    .collect(),
            }
        })
        .collect()
}

/// A ticket title: at most the domain's limit, cut at a character boundary,
/// without surrounding whitespace.
fn bounded_title(title: &str) -> String {
    let mut end = title.len().min(luuna_domain::MAX_TICKET_TITLE_BYTES);
    while !title.is_char_boundary(end) {
        end -= 1;
    }
    title[..end].trim().to_owned()
}

/// File the oversized proposal as ordered child tickets through the ordinary
/// ticket-create path, each keyed by the ticket revision and its place, so
/// scouting the same revision again after a crash finds the children already
/// filed instead of filing them twice. The run settles with the children and
/// no plan; the steward plans them in order (luuna-e286).
async fn break_down(state: &AppState, document: &mut Document, ticket: &luuna_domain::Ticket) {
    let (parts, origin) = parts(document);
    if parts.len() < 2 {
        settle(
            state,
            document,
            "failed",
            Some("the proposal is too big for one writer attempt but names only one part; narrow the ticket".into()),
        );
        return;
    }
    // Room is made for the part marker by dropping labels from the end, but
    // never one the project's `pick_up` names: a part the steward cannot
    // pick up would hold its parent for good (luuna-e286 review).
    let pick_up = crate::autonomy::current(state, &document.project_id)
        .map(|current| current.pick_up)
        .unwrap_or_default();
    let labels = part_labels(&ticket.labels, &pick_up);
    // The parent's source is checked and the children filed under the same
    // component lock planning holds, so a parent closed, edited or blocked in
    // Missions while scouting ran gets no children (luuna-e286 review).
    let components = state.component_locks.lock().await;
    let current = state
        .store
        .lock()
        .ok()
        .and_then(|store| store.get_ticket(&ticket.id).ok().flatten());
    let source = match current {
        Some(current) if current.revision == document.ticket_revision => {
            crate::missions::ensure_current(state, &current).await
        }
        Some(current) => Err(ApiError(
            StatusCode::CONFLICT,
            format!(
                "ticket {} moved from revision {} to {} while scouting; scout it again",
                ticket.id, document.ticket_revision, current.revision
            ),
        )),
        None => Err(ApiError(StatusCode::NOT_FOUND, "the ticket is gone".into())),
    };
    if let Err(ApiError(status, message)) = source {
        drop(components);
        let outcome = if status == StatusCode::CONFLICT {
            "conflict"
        } else {
            "failed"
        };
        settle(
            state,
            document,
            outcome,
            Some(format!("the ticket cannot be broken down: {message}")),
        );
        return;
    }
    let mut created: Vec<String> = Vec::new();
    for (index, child) in children(ticket, &parts).into_iter().enumerate() {
        let mut repositories: Vec<String> = Vec::new();
        for path in &child.paths {
            if let Some((repository, _)) = schema::split_path(path, &ticket.repository_ids) {
                if !repositories.iter().any(|r| r == repository) {
                    repositories.push(repository.to_owned());
                }
            }
        }
        let request: crate::writer::CreateTicket = match serde_json::from_value(json!({
            // One breakdown per ticket revision: scouting the same revision
            // again files the same children, or is refused if it differs.
            "idempotency_key": format!(
                "breakdown:{}:{}:{}",
                ticket.id,
                document.ticket_revision,
                index + 1
            ),
            "title": child.title,
            "intent": child.intent,
            "acceptance_criteria": child.criteria,
            "repository_ids": repositories,
            "type": ticket.ticket_type.as_str(),
            "priority": ticket.priority,
            "labels": labels,
        })) {
            Ok(request) => request,
            Err(error) => {
                settle(
                    state,
                    document,
                    "failed",
                    Some(format!("part {} is not a valid ticket: {error}", index + 1)),
                );
                return;
            }
        };
        match crate::writer::create_ticket_locked(state, &document.project_id, request).await {
            Ok((_, Json(child))) => created.push(child.id),
            Err(ApiError(_, message)) => {
                drop(components);
                document.children = created;
                settle(
                    state,
                    document,
                    "failed",
                    Some(format!(
                        "part {} of the breakdown was refused: {message}",
                        index + 1
                    )),
                );
                return;
            }
        }
    }
    document.children = created;
    persist(state, document);
    let payload = json!({
        "scouting_id": document.id,
        "ticket_id": document.ticket_id,
        "children": document.children,
        "source": origin,
    });
    let _ = state.event(&document.id, "scouting.broken_down", payload.clone());
    // The steward's ledger folds this project event whoever started the
    // scouting, so the parts are ordered and the parent held even for a
    // manual `lu scout`. A part no breakdown event names yet is never picked.
    if let Ok(mut store) = state.store.lock() {
        let _ = store.record_project_event(&document.project_id, "scouting.broken_down", payload);
    }
    drop(components);
    settle(state, document, "settled", None);
}

/// Offer the plan to the project's standing approval policy
/// (`approval_policy::try_approve`, which also enables hands-off when it
/// approves). The run records the approval only when the policy granted it;
/// a missed rule leaves the plan for a person.
async fn try_approve(state: &AppState, document: &Document, plan_id: &str) -> Option<Value> {
    // Hands-off drives the plan with the provider and model this run used.
    let settings = crate::writer::autopilot::HandsOff {
        provider: document.provider.clone(),
        model: document.model.clone(),
    };
    let outcome = match crate::approval_policy::try_approve_with(state, plan_id, settings).await {
        Ok(Some(outcome)) => outcome,
        Ok(None) => return None,
        Err(ApiError(_, message)) => {
            eprintln!("luuna-runtime: approval policy not evaluated for {plan_id}: {message}");
            return None;
        }
    };
    let approved_by = outcome.approved_by.clone().filter(|_| outcome.approved)?;
    Some(json!({
        "approved_by": approved_by,
        "policy_id": outcome.policy_id,
        "policy_hash": outcome.policy_hash,
        "rules": outcome.rules,
    }))
}

#[cfg(test)]
mod plan_budget_tests {
    use super::*;

    #[test]
    fn a_part_keeps_the_labels_the_steward_picks_up_by() {
        let parent: Vec<String> = (0..16)
            .map(|n| format!("l{n}"))
            .chain(["needs-human".into()])
            .collect();
        let labels = part_labels(&parent, &["l15".into()]);
        assert_eq!(labels.len(), luuna_domain::MAX_TICKET_LABELS);
        assert!(labels.contains(&"l15".into()), "{labels:?}");
        assert!(!labels.contains(&"l14".into()), "{labels:?}");
        assert!(!labels.iter().any(|l| l == "needs-human"));
        assert_eq!(labels.first().map(String::as_str), Some("l0"));
        assert_eq!(labels.last().map(String::as_str), Some(BREAKDOWN_PART));
        let short = part_labels(&["dogfood".into()], &[]);
        assert_eq!(short, ["dogfood", BREAKDOWN_PART]);
    }
    use luuna_domain::AutonomySetting;

    #[test]
    fn ten_minute_baseline_has_validation_and_repair_headroom() {
        let seconds = baseline_seconds("2026-12-06T00:00:00Z", "2026-12-06T00:10:00Z");
        assert_eq!(seconds, 600);
        let setting = AutonomySetting::default();
        assert_eq!(plan_timeout(&setting, seconds), 3600);
        assert!(plan_timeout(&setting, seconds) >= seconds * 3 + 1800);
        assert_eq!(plan_timeout(&setting, u64::MAX), 86_400);
        let explicit = AutonomySetting {
            plan_timeout_seconds: Some(7200),
            ..setting
        };
        assert_eq!(plan_timeout(&explicit, seconds), 7200);
    }

    #[test]
    fn unusable_or_absent_timing_has_one_hour_fallback() {
        assert_eq!(plan_timeout(&AutonomySetting::default(), 0), 3600);
        assert_eq!(baseline_seconds("bad", "bad"), 0);
        assert_eq!(
            baseline_seconds("2026-12-06T00:10:00Z", "2026-12-06T00:00:00Z"),
            0
        );
        assert_eq!(
            baseline_seconds("2026-12-06T00:00:00Z", "2026-12-06T00:00:00Z"),
            0
        );
    }

    #[test]
    fn policy_caps_use_rounded_microdollars_and_leave_timeout_alone() {
        let mut budgets = crate::writer::BudgetRequest {
            max_workers: 1,
            max_attempts: 3,
            timeout_seconds: 3600,
            cost_usd_micros: 1_000_000,
        };
        clamp_plan_policy(&mut budgets, 0.1234567, 1);
        assert_eq!(budgets.cost_usd_micros, 123_457);
        assert_eq!(budgets.max_attempts, 1);
        assert_eq!(budgets.timeout_seconds, 3600);
        clamp_plan_policy(&mut budgets, 10.0, 10);
        assert_eq!(budgets.cost_usd_micros, 123_457);
        assert_eq!(budgets.max_attempts, 1);
    }
}
