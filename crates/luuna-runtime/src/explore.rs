//! `lu explore` (ADR 0088): an opt-in, agent-driven, read-only exploration of
//! a registered project that returns proposals the developer accepts or
//! rejects one at a time.
//!
//! An exploration is a run (`metadata.kind = "exploration"`) whose worker
//! (`explore_session`) starts one sandboxed, read-only Pi explorer per
//! (repository, area) in a Luuna-owned detached worktree, validates each
//! explorer's structured result and synthesizes the valid ones
//! deterministically (`explore_schema`). Only the runtime starts explorers;
//! nothing an explorer returns is recorded, run or confirmed until the
//! developer decides. The exploration's file under
//! `project-records/<project>/explorations/` is the authority for its
//! explorers, proposals and decisions; SQLite holds only the run and its
//! events.
use crate::{
    explore_schema::{
        self as schema, area_index, Budgets, Document, ExplorerRecord, Usage, AREAS,
        DEFAULT_COST_USD_MICROS, DEFAULT_MAX_TOKENS, DEFAULT_TIMEOUT_SECONDS,
        MAX_CONCURRENT_EXPLORERS, MAX_COST_USD_MICROS, MAX_MAX_TOKENS, MAX_TIMEOUT_SECONDS,
    },
    internal, recover, ApiError, AppState,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use chrono::{SecondsFormat, Utc};
use luuna_domain::{valid_project_id, ManifestCheck, ProjectPolicy};
use luuna_git::GitError;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::PathBuf};
use tokio::sync::watch;

/// Most (repository, area) explorers one exploration may hold.
const MAX_EXPLORERS: usize = 64;

pub(crate) fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}
fn unprocessable(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::UNPROCESSABLE_ENTITY, message.into())
}
fn conflict(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::CONFLICT, message.into())
}
fn project_not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "project not found".into())
}
pub(crate) fn exploration_not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "exploration not found".into())
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ExplorationBudgets {
    pub max_explorers: Option<u32>,
    pub timeout_seconds: Option<u64>,
    pub cost_usd_micros: Option<u64>,
    pub max_tokens: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct StartExploration {
    /// Repeating a start with the same key returns the exploration it made.
    pub idempotency_key: Option<String>,
    /// A subset of the fixed areas; all six when absent.
    pub areas: Option<Vec<String>>,
    /// A subset of the registered repositories; all of them when absent.
    pub repositories: Option<Vec<String>>,
    pub budgets: Option<ExplorationBudgets>,
    pub provider: Option<String>,
    pub model: Option<String>,
}

/// Load one exploration's document under the store lock; `Ok(None)` when
/// no file records it.
pub(crate) fn load(
    state: &AppState,
    project_id: &str,
    id: &str,
) -> Result<Option<Document>, ApiError> {
    if !luuna_storage::valid_exploration_id(id) {
        return Ok(None);
    }
    let _store = state.store.lock().map_err(internal)?;
    let value = luuna_storage::read_exploration_file(&state.config.data_dir, project_id, id)
        .map_err(internal)?;
    value
        .map(|value| serde_json::from_value(value).map_err(internal))
        .transpose()
}

/// Write one exploration's document under the store lock.
pub(crate) fn save(state: &AppState, document: &mut Document) -> Result<(), String> {
    document.updated_at = now();
    let value = serde_json::to_value(&*document).map_err(|e| e.to_string())?;
    let _store = state.store.lock().map_err(|e| e.to_string())?;
    luuna_storage::write_exploration_file(&state.config.data_dir, &document.project_id, &value)
        .map_err(|e| e.to_string())
}

/// The newest explorations, at most `MAX_LISTED_EXPLORATIONS`: the listing
/// clients see.
fn documents(state: &AppState, project_id: &str) -> Result<Vec<Document>, ApiError> {
    let values = {
        let _store = state.store.lock().map_err(internal)?;
        luuna_storage::list_exploration_files(&state.config.data_dir, project_id)
            .map_err(internal)?
    };
    values
        .into_iter()
        .map(|value| serde_json::from_value(value).map_err(internal))
        .collect()
}

/// Every exploration of the project, however old: what the runtime decides
/// on (a replayed idempotency key, the one still running, leftovers) never
/// depends on the client listing's bound.
fn all_documents(state: &AppState, project_id: &str) -> Result<Vec<Document>, ApiError> {
    let values = {
        let _store = state.store.lock().map_err(internal)?;
        luuna_storage::all_exploration_files(&state.config.data_dir, project_id)
            .map_err(internal)?
    };
    values
        .into_iter()
        .map(|value| serde_json::from_value(value).map_err(internal))
        .collect()
}

/// Whether the runtime still owns the exploration's worker.
pub(crate) fn owned(state: &AppState, id: &str) -> bool {
    recover(&state.active).contains_key(id)
}

/// The exploration as clients see it: its document, the state derived from
/// it (an unowned running exploration is interrupted) and `active`.
pub(crate) fn view(state: &AppState, document: &Document) -> Result<Value, ApiError> {
    // Ownership is read after the document: the start handler writes the
    // file and registers the worker under the same lock, and a worker writes
    // its final state before it lets go.
    let active = owned(state, &document.id);
    let run_state = state
        .store
        .lock()
        .map_err(internal)?
        .get_run(&document.id)
        .map_err(internal)?
        .and_then(|run| serde_json::to_value(run.state).ok())
        .and_then(|value| value.as_str().map(str::to_owned));
    let mut value = serde_json::to_value(document).map_err(internal)?;
    value["state"] = json!(schema::view_state(
        &document.state,
        active,
        run_state.as_deref()
    ));
    value["run_id"] = json!(document.id);
    value["active"] = json!(active);
    Ok(value)
}

fn require_project(state: &AppState, project_id: &str) -> Result<(), ApiError> {
    if !valid_project_id(project_id) {
        return Err(project_not_found());
    }
    state
        .store
        .lock()
        .map_err(internal)?
        .get_project(project_id)
        .map_err(internal)?
        .ok_or_else(project_not_found)?;
    Ok(())
}

fn find(state: &AppState, project_id: &str, id: &str) -> Result<Document, ApiError> {
    require_project(state, project_id)?;
    load(state, project_id, id)?.ok_or_else(exploration_not_found)
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 128 && key.bytes().all(|b| b.is_ascii_graphic())
}

fn bounded(name: &str, value: Option<u64>, default: u64, max: u64) -> Result<u64, ApiError> {
    match value.unwrap_or(default) {
        value @ 1.. if value <= max => Ok(value),
        _ => Err(unprocessable(format!(
            "budgets.{name} must be between 1 and {max}"
        ))),
    }
}

fn git_refusal(repository_id: &str, error: GitError) -> ApiError {
    match error {
        GitError::InvalidPath => unprocessable(format!(
            "repository {repository_id}: the registered checkout no longer exists; move it back or rebind the repository"
        )),
        GitError::Unborn => conflict(format!(
            "repository {repository_id} has no commit to explore yet; commit something first"
        )),
        GitError::Timeout(_) | GitError::Io(_) => internal(error),
        other => unprocessable(format!("repository {repository_id}: {other}")),
    }
}

/// Remove what an earlier exploration of the project left behind when its
/// worker did not settle (a crash, a panic, a shutdown that timed out): its
/// recorded worktrees and the Luuna-owned folder under `worktrees/`.
async fn remove_leftovers(
    state: &AppState,
    project_id: &str,
    roots: &BTreeMap<String, PathBuf>,
) -> Result<(), ApiError> {
    for document in all_documents(state, project_id)? {
        if owned(state, &document.id) {
            continue;
        }
        let folder = state.config.data_dir.join("worktrees").join(&document.id);
        for repository in &document.repositories {
            let (Some(repository_id), Some(path)) = (
                repository["repository_id"].as_str(),
                repository["worktree"].as_str(),
            ) else {
                continue;
            };
            let path = PathBuf::from(path);
            // Only a worktree inside this exploration's own folder is removed.
            if !path.starts_with(&folder) || !path.exists() {
                continue;
            }
            if let Some(root) = roots.get(repository_id) {
                let _ = state.git.remove_worktree(root, &path).await;
            }
        }
        if folder.exists() {
            let _ = std::fs::remove_dir_all(&folder);
        }
    }
    Ok(())
}

/// `POST /api/v1/projects/{id}/explorations`: start an exploration. Every
/// refusal happens before any state changes.
pub async fn start(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    Json(request): Json<StartExploration>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require_project(&state, &project_id)?;
    if let Some(key) = &request.idempotency_key {
        if !valid_key(key) {
            return Err(unprocessable(
                "idempotency_key must be 1 to 128 visible ASCII characters",
            ));
        }
        // Every file is searched, not only the bounded listing, so an old
        // exploration's key never starts a second provider-backed run.
        if let Some(existing) = all_documents(&state, &project_id)?
            .into_iter()
            .find(|document| document.request["idempotency_key"].as_str() == Some(key))
        {
            return Ok((StatusCode::OK, Json(view(&state, &existing)?)));
        }
    }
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
            "an explicit provider and model are required".into(),
        ));
    }
    let (registrations, manifest) = {
        let store = state.store.lock().map_err(internal)?;
        (
            store.repositories(&project_id).map_err(internal)?,
            store.current_manifest(&project_id).map_err(internal)?,
        )
    };
    let areas: Vec<String> = match &request.areas {
        None => AREAS.iter().map(|(name, _)| (*name).to_owned()).collect(),
        Some(areas) => {
            if let Some(unknown) = areas.iter().find(|area| area_index(area).is_none()) {
                return Err(unprocessable(format!(
                    "unknown area {unknown:?}; the areas are {}",
                    AREAS.map(|(name, _)| name).join(", ")
                )));
            }
            let mut chosen: Vec<String> = AREAS
                .iter()
                .map(|(name, _)| *name)
                .filter(|name| areas.iter().any(|area| area == name))
                .map(str::to_owned)
                .collect();
            chosen.dedup();
            if chosen.is_empty() {
                return Err(unprocessable("name at least one area to explore"));
            }
            chosen
        }
    };
    let selected: Vec<_> = match &request.repositories {
        None => registrations.iter().collect(),
        Some(wanted) => {
            if let Some(unknown) = wanted
                .iter()
                .find(|id| !registrations.iter().any(|r| &r.repository_id == *id))
            {
                return Err(unprocessable(format!(
                    "repository {unknown:?} is not registered in project {project_id}"
                )));
            }
            if wanted.is_empty() {
                return Err(unprocessable("name at least one repository to explore"));
            }
            registrations
                .iter()
                .filter(|r| wanted.contains(&r.repository_id))
                .collect()
        }
    };
    if selected.is_empty() {
        return Err(unprocessable("the project has no registered repository"));
    }
    if selected.len() * areas.len() > MAX_EXPLORERS {
        return Err(unprocessable(format!(
            "an exploration runs at most {MAX_EXPLORERS} explorers (one per repository and area); name fewer repositories or areas"
        )));
    }
    let (policy, source, revision) = match &manifest {
        Some(record) => (
            record.manifest.policy.clone(),
            "confirmed_manifest",
            Some(record.revision),
        ),
        None => (ProjectPolicy::v1(1, 1, 2), "discovery_default", None),
    };
    let asked = request.budgets.unwrap_or_default();
    let max_explorers = match asked.max_explorers {
        None => policy.max_explorers,
        Some(n) if n >= 1 && n <= policy.max_explorers => n,
        Some(_) => {
            return Err(unprocessable(format!(
                "budgets.max_explorers must be between 1 and the project policy's max_explorers ({}, from the {})",
                policy.max_explorers,
                if manifest.is_some() { "confirmed manifest" } else { "discovery default; confirm a manifest to change it" }
            )))
        }
    };
    let budgets = Budgets {
        max_explorers: max_explorers.min(policy.max_explorers),
        timeout_seconds: bounded(
            "timeout_seconds",
            asked.timeout_seconds,
            DEFAULT_TIMEOUT_SECONDS,
            MAX_TIMEOUT_SECONDS,
        )?,
        cost_usd_micros: bounded(
            "cost_usd_micros",
            asked.cost_usd_micros,
            DEFAULT_COST_USD_MICROS,
            MAX_COST_USD_MICROS,
        )?,
        max_tokens: bounded(
            "max_tokens",
            asked.max_tokens,
            DEFAULT_MAX_TOKENS,
            MAX_MAX_TOKENS,
        )?,
    };
    // Each checkout is observed read-only and must still be the repository
    // that was registered; explorers read a worktree at the observed HEAD.
    let mut repositories = Vec::new();
    let mut roots = BTreeMap::new();
    for registration in &selected {
        let root = PathBuf::from(&registration.local_path);
        let observation = state
            .git
            .inspect(&root)
            .await
            .map_err(|error| git_refusal(&registration.repository_id, error))?;
        registration
            .observation
            .identity
            .matches(&observation.identity)
            .map_err(|error| {
                crate::projects::identity_changed(&project_id, &registration.repository_id, error)
            })?;
        repositories.push(json!({
            "repository_id": registration.repository_id,
            "head_commit": observation.head_commit,
            "dirty": !observation.dirty.is_clean(),
        }));
        roots.insert(registration.repository_id.clone(), root);
    }
    let all_roots: BTreeMap<String, PathBuf> = registrations
        .iter()
        .map(|r| (r.repository_id.clone(), PathBuf::from(&r.local_path)))
        .collect();
    for document in all_documents(&state, &project_id)? {
        if owned(&state, &document.id) {
            return Err(conflict(format!(
                "exploration {} of this project is still running; wait for it or cancel it",
                document.id
            )));
        }
    }
    if recover(&state.active).len() >= crate::active_run_limit() {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "four runs are already active".into(),
        ));
    }
    remove_leftovers(&state, &project_id, &all_roots).await?;
    let confirmed: BTreeMap<String, Vec<ManifestCheck>> = manifest
        .as_ref()
        .map(|record| {
            record
                .manifest
                .repositories
                .iter()
                .map(|r| (r.id.clone(), r.checks.clone()))
                .collect()
        })
        .unwrap_or_default();
    let secrets = crate::writer::known_secrets(&state);
    let known_checks: BTreeMap<String, Vec<(String, String)>> = confirmed
        .iter()
        .map(|(repository, checks)| {
            let listed = checks
                .iter()
                .map(|check| {
                    (
                        check.id.clone(),
                        std::iter::once(check.executable.as_str())
                            .chain(check.args.iter().map(String::as_str))
                            .collect::<Vec<_>>()
                            .join(" "),
                    )
                })
                // A confirmed recipe may carry a credential no rule names;
                // one that any rule recognises never reaches a prompt.
                .filter(|(_, command)| crate::policy::line_finding(command, &secrets).is_none())
                .collect();
            (repository.clone(), listed)
        })
        .collect();
    let id = format!("exploration-{}", uuid::Uuid::new_v4());
    let created = now();
    let explorers: Vec<ExplorerRecord> = selected
        .iter()
        .flat_map(|registration| {
            areas
                .iter()
                .map(|area| ExplorerRecord::new(&registration.repository_id, area))
        })
        .collect();
    let mut document = Document {
        schema_version: luuna_storage::EXPLORATION_SCHEMA_VERSION.into(),
        id: id.clone(),
        project_id: project_id.clone(),
        state: "queued".into(),
        reason: None,
        created_at: created.clone(),
        updated_at: created,
        finished_at: None,
        request: json!({
            "idempotency_key": request.idempotency_key,
            "areas": request.areas,
            "repositories": request.repositories,
        }),
        provider: provider.clone(),
        model: model.clone(),
        policy: json!({
            "max_explorers": policy.max_explorers,
            "source": source,
            "manifest_revision": revision,
        }),
        budgets,
        usage: Usage::default(),
        repositories,
        explorers,
        synthesis: None,
        proposals: Vec::new(),
    };
    let concurrency = document
        .budgets
        .max_explorers
        .clamp(1, MAX_CONCURRENT_EXPLORERS) as usize;
    let (sender, receiver) = watch::channel(false);
    {
        // The run, its file and its worker registration are made together
        // under the active map's lock, so a concurrent start of this project
        // sees this one and a reader never sees an unowned queued file.
        let mut active = state.active.lock().map_err(internal)?;
        let recorded = {
            let _store = state.store.lock().map_err(internal)?;
            luuna_storage::all_exploration_files(&state.config.data_dir, &project_id)
                .map_err(internal)?
        };
        if let Some(other) = recorded
            .iter()
            .filter_map(|value| value["id"].as_str())
            .find(|other| active.contains_key(*other))
        {
            return Err(conflict(format!(
                "exploration {other} of this project is still running; wait for it or cancel it"
            )));
        }
        if active.len() >= crate::active_run_limit() {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "four runs are already active".into(),
            ));
        }
        let metadata = json!({
            "kind": "exploration",
            "provider": provider,
            "model": model,
            "areas": areas,
            "repositories": selected.iter().map(|r| r.repository_id.clone()).collect::<Vec<_>>(),
        });
        state
            .store
            .lock()
            .map_err(internal)?
            .create_run(&id, &project_id, metadata)
            .map_err(internal)?;
        if let Err(error) = save(&state, &mut document) {
            let _ = state.finish(
                &id,
                luuna_domain::RunState::Failed,
                json!({"reason": "cannot record the exploration file"}),
            );
            return Err(internal(error));
        }
        active.insert(id.clone(), sender);
    }
    let _ = state.store.lock().map_err(internal)?.record_project_event(
        &project_id,
        "exploration.started",
        json!({
            "exploration_id": id,
            "areas": areas,
            "repositories": document.repositories.iter().map(|r| r["repository_id"].clone()).collect::<Vec<_>>(),
        }),
    );
    let body = view(&state, &document)?;
    state.spawn_supervised(
        id.clone(),
        crate::explore_session::worker(
            state.clone(),
            crate::explore_session::Job {
                document,
                roots,
                known_checks,
                confirmed,
                concurrency,
            },
            receiver,
        ),
    );
    Ok((StatusCode::ACCEPTED, Json(body)))
}

/// `GET /api/v1/projects/{id}/explorations`: newest first.
pub async fn list(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
) -> Result<Json<Vec<Value>>, ApiError> {
    require_project(&state, &project_id)?;
    documents(&state, &project_id)?
        .iter()
        .map(|document| view(&state, document))
        .collect::<Result<Vec<_>, _>>()
        .map(Json)
}

/// `GET /api/v1/projects/{id}/explorations/{exploration_id}`.
pub async fn show(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let document = find(&state, &project_id, &id)?;
    Ok(Json(view(&state, &document)?))
}

/// `GET /api/v1/projects/{id}/explorations/{exploration_id}/proposals`.
pub async fn proposals(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let document = find(&state, &project_id, &id)?;
    serde_json::to_value(&document.proposals)
        .map(Json)
        .map_err(internal)
}

/// `POST /api/v1/projects/{id}/explorations/{exploration_id}/cancel`: stop
/// the worker; a settled exploration answers with its state, as a repeated
/// cancel of a run does.
pub async fn cancel(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let document = find(&state, &project_id, &id)?;
    if recover(&state.active)
        .get(&id)
        .is_some_and(|sender| sender.send(true).is_ok())
    {
        return Ok((StatusCode::ACCEPTED, Json(view(&state, &document)?)));
    }
    let document = find(&state, &project_id, &id)?;
    Ok((StatusCode::OK, Json(view(&state, &document)?)))
}

/// Decisions on proposals are serialized across their side effect, so a
/// repeated or concurrent decision never records a second discovery, memory
/// or ticket.
static DECISIONS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecideProposal {
    /// The developer's explicit human name (ADR 0054 decision 2).
    pub by: String,
    pub reason: Option<String>,
}

/// The exploration and proposal a decision is about, once both exist and the
/// exploration completed.
fn decidable(
    state: &AppState,
    project_id: &str,
    id: &str,
    proposal_id: &str,
) -> Result<(Document, usize), ApiError> {
    let document = find(state, project_id, id)?;
    let current = view(state, &document)?["state"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if current != "completed" {
        return Err(conflict(format!(
            "exploration {id} is {current}; only a completed exploration's proposals can be decided"
        )));
    }
    let index = document
        .proposals
        .iter()
        .position(|p| p.id == proposal_id)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "proposal not found".into()))?;
    Ok((document, index))
}

fn human(body: &DecideProposal) -> Result<crate::roots::HumanActor, ApiError> {
    let actor = crate::roots::HumanActor::local_user(&body.by)?;
    if let Some(reason) = &body.reason {
        if reason.len() > 1000 || reason.chars().any(|c| c.is_control() && c != '\n') {
            return Err(unprocessable(
                "reason must be at most 1000 bytes without control characters",
            ));
        }
    }
    Ok(actor)
}

/// A decision already recorded: the same one is returned as it is, the
/// opposite one is refused.
fn repeated(proposal: &schema::Proposal, decision: &str) -> Result<Option<Value>, ApiError> {
    match &proposal.decision {
        None => Ok(None),
        Some(recorded) if recorded.decision == decision => {
            serde_json::to_value(proposal).map(Some).map_err(internal)
        }
        Some(recorded) => Err(conflict(format!(
            "proposal {} was already {} by {}",
            proposal.id, recorded.decision, recorded.by
        ))),
    }
}

fn record_decision(
    state: &AppState,
    mut document: Document,
    index: usize,
    decision: schema::Decision,
) -> Result<Value, ApiError> {
    let proposal = &mut document.proposals[index];
    proposal.status = decision.decision.clone();
    proposal.decision = Some(decision.clone());
    let proposal = proposal.clone();
    save(state, &mut document).map_err(internal)?;
    let kind = if decision.decision == "accepted" {
        "exploration.proposal_accepted"
    } else {
        "exploration.proposal_rejected"
    };
    let _ = state.store.lock().map_err(internal)?.record_project_event(
        &document.project_id,
        kind,
        json!({
            "exploration_id": document.id,
            "proposal_id": proposal.id,
            "kind": proposal.kind,
            "repository_id": proposal.repository_id,
            "by": decision.by,
            "result": decision.result,
        }),
    );
    serde_json::to_value(&proposal).map_err(internal)
}

/// `POST …/explorations/{exploration_id}/proposals/{proposal_id}/reject`.
pub async fn reject(
    State(state): State<AppState>,
    Path((project_id, id, proposal_id)): Path<(String, String, String)>,
    Json(body): Json<DecideProposal>,
) -> Result<Json<Value>, ApiError> {
    let actor = human(&body)?;
    let _decisions = DECISIONS.lock().await;
    let (document, index) = decidable(&state, &project_id, &id, &proposal_id)?;
    if let Some(stored) = repeated(&document.proposals[index], "rejected")? {
        return Ok(Json(stored));
    }
    let decision = schema::Decision {
        decision: "rejected".into(),
        by: actor.as_str().to_owned(),
        at: now(),
        reason: body.reason,
        result: None,
    };
    record_decision(&state, document, index, decision).map(Json)
}

/// `POST …/explorations/{exploration_id}/proposals/{proposal_id}/accept`:
/// a check becomes a discovery proposal of the next manifest revision
/// (never a confirmation), a memory an ordinary project memory and a ticket
/// an ordinary ticket, each under an idempotency key derived from the
/// proposal, so a retry replays rather than repeats.
pub async fn accept(
    State(state): State<AppState>,
    Path((project_id, id, proposal_id)): Path<(String, String, String)>,
    Json(body): Json<DecideProposal>,
) -> Result<Json<Value>, ApiError> {
    let actor = human(&body)?;
    let _decisions = DECISIONS.lock().await;
    let (document, index) = decidable(&state, &project_id, &id, &proposal_id)?;
    let proposal = document.proposals[index].clone();
    if let Some(stored) = repeated(&proposal, "accepted")? {
        return Ok(Json(stored));
    }
    let result = match proposal.kind.as_str() {
        "check" => accept_check(&state, &document, &proposal, actor.as_str())?,
        "memory" => {
            let body = proposal
                .memory
                .as_ref()
                .ok_or_else(|| internal("a memory proposal has no body"))?;
            let provenance = schema::memory_provenance(&document.id, &proposal);
            let key = schema::delivery_key(
                &document.id,
                &proposal.id,
                &[body.content.as_str(), provenance.as_str()],
            );
            let Json(record) = crate::integrations::create_memory(
                State(state.clone()),
                Path(project_id.clone()),
                Json(crate::integrations::CreateMemory {
                    idempotency_key: key,
                    scope: "project".into(),
                    content: body.content.clone(),
                    provenance,
                }),
            )
            .await?;
            json!({"memory_id": record.id, "hash": record.hash})
        }
        "ticket" => {
            let body = proposal
                .ticket
                .as_ref()
                .ok_or_else(|| internal("a ticket proposal has no body"))?;
            let criteria = body.acceptance_criteria.join("\n");
            let key = schema::delivery_key(
                &document.id,
                &proposal.id,
                &[body.title.as_str(), body.intent.as_str(), criteria.as_str()],
            );
            let (_, Json(ticket)) = crate::writer::create_ticket(
                State(state.clone()),
                Path(project_id.clone()),
                Json(crate::writer::CreateTicket {
                    idempotency_key: key,
                    title: body.title.clone(),
                    intent: body.intent.clone(),
                    acceptance_criteria: body.acceptance_criteria.clone(),
                    repository_ids: vec![proposal.repository_id.clone()],
                    purpose: Default::default(),
                    ticket_type: Default::default(),
                    priority: luuna_domain::DEFAULT_TICKET_PRIORITY,
                    labels: Vec::new(),
                }),
            )
            .await?;
            json!({"ticket_id": ticket.id})
        }
        other => return Err(internal(format!("unknown proposal kind {other}"))),
    };
    // The document is read again: nothing but decisions changes a completed
    // exploration, and decisions are serialized.
    let (document, index) = decidable(&state, &project_id, &id, &proposal_id)?;
    let decision = schema::Decision {
        decision: "accepted".into(),
        by: actor.as_str().to_owned(),
        at: now(),
        reason: body.reason,
        result: Some(result),
    };
    record_decision(&state, document, index, decision).map(Json)
}

/// Record an accepted check recipe as a new discovery proposal (ADR 0057's
/// `discovery.proposed` path): the next manifest revision with the recipe
/// added to its repository. It confirms nothing; the developer confirms the
/// proposed manifest through `PUT …/manifest` as for any discovery.
fn accept_check(
    state: &AppState,
    document: &Document,
    proposal: &schema::Proposal,
    actor: &str,
) -> Result<Value, ApiError> {
    use luuna_domain::{
        Confidence, Discovery, ExecutionProfile, ProposedCheck, RepositoryDiscovery,
        RepositoryManifest, SCHEMA_VERSION,
    };
    let body = proposal
        .check
        .as_ref()
        .ok_or_else(|| internal("a check proposal has no body"))?;
    let discovery_id = format!(
        "explore-{}-{}",
        document
            .id
            .strip_prefix("exploration-")
            .unwrap_or(&document.id),
        proposal.id
    );
    let mut store = state.store.lock().map_err(internal)?;
    let project = store
        .get_project(&document.project_id)
        .map_err(internal)?
        .ok_or_else(project_not_found)?;
    // Recorded by an earlier delivery whose decision was not saved (a failed
    // save, a stopped runtime). It is looked up by its deterministic id, not
    // as the latest discovery: another acceptance may have recorded a newer
    // one, whose manifest already carries this recipe.
    if store
        .discovery(&document.project_id, &discovery_id)
        .map_err(internal)?
        .is_some()
    {
        return Ok(json!({"discovery_id": discovery_id}));
    }
    let latest = store
        .latest_discovery(&document.project_id)
        .map_err(internal)?;
    let confirmed = store
        .current_manifest(&document.project_id)
        .map_err(internal)?;
    let revision = project.revision + 1;
    // Accepted recipes accumulate: a discovery an earlier acceptance recorded
    // on the current confirmed revision is the base for the next one.
    let accumulated = latest
        .as_ref()
        .filter(|d| d.id.starts_with("explore-") && d.proposed_manifest.revision == revision);
    let mut manifest = match (accumulated, &confirmed, &latest) {
        (Some(discovery), _, _) => discovery.proposed_manifest.clone(),
        (None, Some(record), _) => record.manifest.clone(),
        (None, None, Some(discovery)) => discovery.proposed_manifest.clone(),
        (None, None, None) => {
            return Err(conflict(
                "the project has no confirmed manifest or discovery to add the check to; run discovery first",
            ))
        }
    };
    manifest.revision = revision;
    let registrations = store.repositories(&document.project_id).map_err(internal)?;
    let registration = registrations
        .iter()
        .find(|r| r.repository_id == proposal.repository_id)
        .ok_or_else(|| {
            conflict(format!(
                "repository {} is no longer registered",
                proposal.repository_id
            ))
        })?;
    if !manifest
        .repositories
        .iter()
        .any(|r| r.id == proposal.repository_id)
    {
        manifest.repositories.push(RepositoryManifest {
            id: proposal.repository_id.clone(),
            remote: format!("local:{}", proposal.repository_id),
            default_branch: registration
                .observation
                .branch
                .clone()
                .unwrap_or_else(|| "main".into()),
            profiles: Vec::new(),
            execution: ExecutionProfile::Native,
            checks: Vec::new(),
        });
    }
    let repository = manifest
        .repositories
        .iter_mut()
        .find(|r| r.id == proposal.repository_id)
        .expect("the repository was just ensured");
    if let Some(same) = repository.checks.iter().find(|check| {
        check.executable == body.executable && check.args == body.args && check.cwd == body.cwd
    }) {
        return Err(conflict(format!(
            "the manifest already runs this recipe as check {}",
            same.id
        )));
    }
    if !repository.profiles.contains(&body.profile) {
        repository.profiles.push(body.profile.clone());
    }
    let mut check = body.manifest_check();
    let taken: Vec<String> = repository.checks.iter().map(|c| c.id.clone()).collect();
    check.id = schema::free_check_id(&check.id, &taken);
    repository.checks.push(check.clone());
    let mut evidence: Vec<String> = proposal.evidence.iter().map(|e| e.describe()).collect();
    evidence.push(format!(
        "accepted from exploration {} proposal {} by {actor}",
        document.id, proposal.id
    ));
    let proposed = ProposedCheck {
        check,
        evidence,
        confidence: Confidence::Inferred,
        capability: None,
        missing_tools: Vec::new(),
    };
    let mut repositories: Vec<RepositoryDiscovery> = latest
        .as_ref()
        .map(|d| d.repositories.clone())
        .unwrap_or_default();
    if !repositories
        .iter()
        .any(|r| r.repository_id == proposal.repository_id)
    {
        repositories.push(RepositoryDiscovery {
            repository_id: proposal.repository_id.clone(),
            observation: registration.observation.clone(),
            profiles: repository.profiles.clone(),
            evidence: Vec::new(),
            proposed_checks: Vec::new(),
        });
    }
    if let Some(entry) = repositories
        .iter_mut()
        .find(|r| r.repository_id == proposal.repository_id)
    {
        entry.proposed_checks.push(proposed);
    }
    let manifest_problems = match manifest.validate() {
        Ok(()) => Vec::new(),
        Err(error) => vec![error.to_string()],
    };
    let discovery = Discovery {
        schema_version: SCHEMA_VERSION.into(),
        id: discovery_id.clone(),
        project_id: document.project_id.clone(),
        created_at: now(),
        repositories,
        proposed_manifest: manifest,
        manifest_problems,
        questions: latest
            .as_ref()
            .map(|d| d.questions.clone())
            .unwrap_or_default(),
        host_capabilities: latest.and_then(|d| d.host_capabilities),
    };
    match store.record_discovery(&discovery) {
        Ok(()) => {}
        // A retry whose first delivery recorded the discovery.
        Err(error) if error.to_string().contains("UNIQUE constraint failed") => {}
        Err(error) => return Err(crate::projects::storage_error(error)),
    }
    Ok(json!({"discovery_id": discovery_id}))
}
