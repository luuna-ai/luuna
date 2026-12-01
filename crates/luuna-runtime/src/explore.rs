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
    for document in documents(state, project_id)? {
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
        if let Some(existing) = documents(&state, &project_id)?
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
    for document in documents(&state, &project_id)? {
        if owned(&state, &document.id) {
            return Err(conflict(format!(
                "exploration {} of this project is still running; wait for it or cancel it",
                document.id
            )));
        }
    }
    if recover(&state.active).len() >= 4 {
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
        .min(MAX_CONCURRENT_EXPLORERS)
        .max(1) as usize;
    let (sender, receiver) = watch::channel(false);
    {
        // The run, its file and its worker registration are made together
        // under the active map's lock, so a concurrent start of this project
        // sees this one and a reader never sees an unowned queued file.
        let mut active = state.active.lock().map_err(internal)?;
        let recorded = {
            let _store = state.store.lock().map_err(internal)?;
            luuna_storage::list_exploration_files(&state.config.data_dir, &project_id)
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
        if active.len() >= 4 {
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
