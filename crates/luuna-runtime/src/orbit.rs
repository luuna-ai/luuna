//! Orbit (ADR 0036): a project's registered repositories seen together. Status
//! is read-only; exec, recipe runs and sync are the developer's own commands in
//! their checkouts, run through the supervised executor or the hardened Git
//! environment. Their results are returned and summarized as project events but
//! are never evidence: nothing here records a `CheckResult` or satisfies a gate.
//! The sandbox route computes the plan `luuna-sbx` applies. Tidy (ADR 0079)
//! is the one Orbit route that changes a checkout, and only by saving the
//! developer's changes in a named stash or ignoring untracked output locally.
use crate::{internal, projects::storage_error, ApiError, AppState};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use chrono::{SecondsFormat, Utc};
use luuna_domain::{valid_project_id, CheckStatus, DirtyState, ManifestCheck};
use luuna_executor::CommandSpec;
use luuna_git::{GitError, Upstream};
use luuna_sandbox::{Network, SandboxPlan};
use luuna_storage::RepositoryRegistration;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeSet,
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{watch, Semaphore};

/// The runtime's four-run limit also bounds parallel Orbit commands.
const MAX_PARALLEL: usize = 4;
const DEFAULT_TIMEOUT_SECONDS: u64 = 300;
const MAX_TIMEOUT_SECONDS: u64 = 3600;
const MAX_ARGS: usize = 64;
const MAX_ARG_BYTES: usize = 4096;
const FETCH_TIMEOUT: Duration = Duration::from_secs(120);
const CLONE_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, Serialize)]
pub struct OrbitRepository {
    pub repository_id: String,
    pub local_path: String,
    /// The registered checkout exists on this machine.
    pub present: bool,
    pub branch: Option<String>,
    pub head_commit: Option<String>,
    pub upstream: Option<Upstream>,
    pub dirty: Option<DirtyState>,
    /// Redacted origin URL recorded at registration.
    pub remote: Option<String>,
    /// Confirmed manifest recipe ids this repository can run.
    pub recipes: Vec<String>,
    /// Why the checkout could not be observed, when it could not.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OrbitView {
    pub project_id: String,
    pub name: String,
    pub observed_at: String,
    pub manifest_revision: Option<u64>,
    pub repositories: Vec<OrbitRepository>,
    /// Every recipe id any repository defines, sorted.
    pub recipes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrbitStatus {
    Succeeded,
    Failed,
    Blocked,
    Cancelled,
    Skipped,
}

#[derive(Debug, Clone, Serialize)]
pub struct OrbitResult {
    pub repository_id: String,
    pub status: OrbitStatus,
    /// Sync only: `cloned`, `fetched` or `unchanged`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    pub exit_code: Option<i32>,
    pub reason: Option<String>,
    pub command: Vec<String>,
    pub stdout_excerpt: String,
    pub stderr_excerpt: String,
    pub started_at: String,
    pub finished_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OrbitExecution {
    pub id: String,
    pub project_id: String,
    /// `exec`, `recipe` or `sync`.
    pub kind: String,
    /// The command (exec), the recipe id (recipe) or `sync`.
    pub command: Vec<String>,
    pub started_at: String,
    pub finished_at: String,
    pub results: Vec<OrbitResult>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrbitExec {
    pub executable: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Repository ids; empty or omitted selects every registered repository.
    #[serde(default)]
    pub repositories: Vec<String>,
    /// Working directory relative to each repository root (default `.`).
    pub cwd: Option<String>,
    pub timeout_seconds: Option<u64>,
    #[serde(default)]
    pub parallel: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrbitRun {
    pub recipe: String,
    #[serde(default)]
    pub repositories: Vec<String>,
    #[serde(default)]
    pub parallel: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrbitSync {
    #[serde(default)]
    pub repositories: Vec<String>,
    /// Fetch present checkouts (default true); missing ones are always cloned.
    pub fetch: Option<bool>,
}

/// What `POST .../orbit/tidy` does in each repository (ADR 0079).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TidyAction {
    /// Show what blocks a run and what each action would do; change nothing.
    #[default]
    Preview,
    /// Save every change outside `.luuna/` in a named stash.
    Stash,
    /// Ignore untracked paths in this checkout's `info/exclude` only.
    IgnoreUntracked,
    /// Bring back the newest tidy stash.
    Restore,
}

impl TidyAction {
    fn name(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::Stash => "stash",
            Self::IgnoreUntracked => "ignore-untracked",
            Self::Restore => "restore",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrbitTidy {
    #[serde(default)]
    pub repositories: Vec<String>,
    #[serde(default)]
    pub action: TidyAction,
}

#[derive(Deserialize)]
pub struct SandboxQuery {
    pub network: Option<String>,
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn unprocessable(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::UNPROCESSABLE_ENTITY, message.into())
}

fn not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "project not found".into())
}

/// The project's name, registrations and confirmed manifest checks per repository.
struct Orbit {
    name: String,
    registrations: Vec<RepositoryRegistration>,
    manifest_revision: Option<u64>,
    checks: Vec<(String, Vec<ManifestCheck>)>,
    /// Holds the project's in-flight count until the operation ends.
    _in_flight: InFlight,
}

/// One Orbit operation counted against its project while it may use the
/// project's checkouts; project removal waits while any is counted.
pub(crate) struct InFlight {
    counts: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, usize>>>,
    project: String,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut counts = self
            .counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = counts.get_mut(&self.project) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.project);
            }
        }
    }
}

/// Whether an Orbit operation of the project is in flight. Call with the store
/// lock held, so no operation starts between this check and what follows.
pub(crate) fn in_flight(state: &AppState, project: &str) -> bool {
    state
        .orbit_in_flight
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains_key(project)
}

impl Orbit {
    fn load(state: &AppState, id: &str) -> Result<Self, ApiError> {
        if !valid_project_id(id) {
            return Err(not_found());
        }
        let store = state.store.lock().map_err(internal)?;
        let project = store
            .get_project(id)
            .map_err(internal)?
            .ok_or_else(not_found)?;
        let registrations = store.repositories(id).map_err(internal)?;
        let manifest = store.current_manifest(id).map_err(storage_error)?;
        // Counted while the store lock is held, so removal sees it.
        *state
            .orbit_in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(id.to_owned())
            .or_default() += 1;
        let in_flight = InFlight {
            counts: state.orbit_in_flight.clone(),
            project: id.to_owned(),
        };
        let checks = manifest
            .as_ref()
            .map(|m| {
                m.manifest
                    .repositories
                    .iter()
                    .map(|r| (r.id.clone(), r.checks.clone()))
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            name: project.name,
            registrations,
            manifest_revision: manifest.map(|m| m.revision),
            checks,
            _in_flight: in_flight,
        })
    }

    fn checks_of(&self, repository_id: &str) -> &[ManifestCheck] {
        self.checks
            .iter()
            .find(|(id, _)| id == repository_id)
            .map(|(_, checks)| checks.as_slice())
            .unwrap_or_default()
    }

    /// The registrations named by `ids` (all when empty); unknown ids are refused.
    fn select(&self, ids: &[String]) -> Result<Vec<RepositoryRegistration>, ApiError> {
        if ids.is_empty() {
            return Ok(self.registrations.clone());
        }
        let wanted: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
        if wanted.len() != ids.len() {
            return Err(unprocessable("repositories must not repeat"));
        }
        let known: BTreeSet<&str> = self
            .registrations
            .iter()
            .map(|r| r.repository_id.as_str())
            .collect();
        if let Some(unknown) = wanted.iter().find(|id| !known.contains(**id)) {
            return Err(unprocessable(format!(
                "repository {unknown} is not registered in this project"
            )));
        }
        Ok(self
            .registrations
            .iter()
            .filter(|r| wanted.contains(r.repository_id.as_str()))
            .cloned()
            .collect())
    }
}

fn present(registration: &RepositoryRegistration) -> bool {
    FsPath::new(&registration.local_path).is_dir()
}

async fn observe(
    state: &AppState,
    orbit: &Orbit,
    registration: RepositoryRegistration,
) -> OrbitRepository {
    let recipes = orbit
        .checks_of(&registration.repository_id)
        .iter()
        .map(|c| c.id.clone())
        .collect();
    let mut repository = OrbitRepository {
        repository_id: registration.repository_id.clone(),
        local_path: registration.local_path.clone(),
        present: present(&registration),
        branch: None,
        head_commit: None,
        upstream: None,
        dirty: None,
        remote: registration.observation.identity.remote.clone(),
        recipes,
        error: None,
    };
    if !repository.present {
        repository.error =
            Some("the registered checkout is missing on this machine; orbit sync clones it".into());
        return repository;
    }
    let root = PathBuf::from(&registration.local_path);
    match state.git.inspect(&root).await {
        Ok(observation) => {
            if let Err(error) = registration
                .observation
                .identity
                .matches(&observation.identity)
            {
                repository.error = Some(format!(
                    "repository identity changed since registration ({error}); rebind it with POST /api/v1/projects/{{id}}/repositories/{}/rebind",
                    registration.repository_id
                ));
            }
            repository.branch = observation.branch;
            repository.head_commit = Some(observation.head_commit);
            repository.dirty = Some(observation.dirty);
            repository.upstream = state.git.upstream(&root).await.ok().flatten();
        }
        Err(error) => repository.error = Some(error.to_string()),
    }
    repository
}

/// `GET /api/v1/projects/{id}/orbit`
pub async fn status(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<OrbitView>, ApiError> {
    let orbit = Arc::new(Orbit::load(&state, &id)?);
    let mut tasks = tokio::task::JoinSet::new();
    for (index, registration) in orbit.registrations.iter().cloned().enumerate() {
        let (state, orbit) = (state.clone(), orbit.clone());
        tasks.spawn(async move { (index, observe(&state, &orbit, registration).await) });
    }
    let mut repositories: Vec<(usize, OrbitRepository)> = Vec::new();
    while let Some(joined) = tasks.join_next().await {
        repositories.push(joined.map_err(internal)?);
    }
    repositories.sort_by_key(|(index, _)| *index);
    let recipes: BTreeSet<String> = orbit
        .checks
        .iter()
        .flat_map(|(_, checks)| checks.iter().map(|c| c.id.clone()))
        .collect();
    Ok(Json(OrbitView {
        project_id: id,
        name: orbit.name.clone(),
        observed_at: now(),
        manifest_revision: orbit.manifest_revision,
        repositories: repositories.into_iter().map(|(_, r)| r).collect(),
        recipes: recipes.into_iter().collect(),
    }))
}

fn validate_command(executable: &str, args: &[String]) -> Result<(), ApiError> {
    if executable.trim().is_empty() || executable.len() > 1024 || executable.contains('\0') {
        return Err(unprocessable(
            "executable must be a command name or repository-relative path of 1..1024 bytes",
        ));
    }
    if args.len() > MAX_ARGS
        || args
            .iter()
            .any(|a| a.len() > MAX_ARG_BYTES || a.contains('\0'))
    {
        return Err(unprocessable(format!(
            "at most {MAX_ARGS} arguments of at most {MAX_ARG_BYTES} bytes each"
        )));
    }
    Ok(())
}

fn skipped(repository_id: &str, command: &[String], reason: impl Into<String>) -> OrbitResult {
    let at = now();
    OrbitResult {
        repository_id: repository_id.to_owned(),
        status: OrbitStatus::Skipped,
        action: None,
        exit_code: None,
        reason: Some(reason.into()),
        command: command.to_vec(),
        stdout_excerpt: String::new(),
        stderr_excerpt: String::new(),
        started_at: at.clone(),
        finished_at: at,
    }
}

/// One supervised command in one checkout. The exit code decides: Orbit runs
/// are developer commands, so an exit-0 run with no recognised tests is a
/// success here, not the blocked empty suite a baseline would record.
async fn execute(state: &AppState, repository_id: String, spec: CommandSpec) -> OrbitResult {
    let started_at = now();
    let command: Vec<String> = std::iter::once(spec.executable.clone())
        .chain(spec.args.iter().cloned())
        .collect();
    if let Err(error) = std::fs::create_dir_all(&spec.artifact_dir) {
        return OrbitResult {
            status: OrbitStatus::Blocked,
            reason: Some(format!("cannot create the artifact directory: {error}")),
            ..skipped(&repository_id, &command, "")
        };
    }
    let (_stop, cancel) = watch::channel(false);
    match state.executor.execute(&spec, cancel, None).await {
        Ok(execution) => OrbitResult {
            repository_id,
            status: match (execution.exit_code, execution.status) {
                (Some(0), _) => OrbitStatus::Succeeded,
                (Some(_), _) => OrbitStatus::Failed,
                (None, CheckStatus::Cancelled | CheckStatus::Interrupted) => OrbitStatus::Cancelled,
                (None, CheckStatus::Failed) => OrbitStatus::Failed,
                (None, _) => OrbitStatus::Blocked,
            },
            action: None,
            exit_code: execution.exit_code,
            reason: execution.reason,
            command,
            stdout_excerpt: execution.stdout_excerpt,
            stderr_excerpt: execution.stderr_excerpt,
            started_at,
            finished_at: now(),
        },
        Err(error) => OrbitResult {
            status: OrbitStatus::Blocked,
            reason: Some(error.to_string()),
            started_at,
            ..skipped(&repository_id, &command, "")
        },
    }
}

/// Run `jobs` sequentially or up to [`MAX_PARALLEL`] at once, keeping order.
async fn run_all(
    state: &AppState,
    jobs: Vec<Result<(String, CommandSpec), OrbitResult>>,
    parallel: bool,
) -> Result<Vec<OrbitResult>, ApiError> {
    let gate = Arc::new(Semaphore::new(if parallel { MAX_PARALLEL } else { 1 }));
    let mut tasks = tokio::task::JoinSet::new();
    let mut results: Vec<(usize, OrbitResult)> = Vec::new();
    for (index, job) in jobs.into_iter().enumerate() {
        match job {
            Err(result) => results.push((index, result)),
            Ok((repository_id, spec)) => {
                let (state, gate) = (state.clone(), gate.clone());
                tasks.spawn(async move {
                    let _permit = gate.acquire_owned().await;
                    (index, execute(&state, repository_id, spec).await)
                });
            }
        }
    }
    while let Some(joined) = tasks.join_next().await {
        results.push(joined.map_err(internal)?);
    }
    results.sort_by_key(|(index, _)| *index);
    Ok(results.into_iter().map(|(_, r)| r).collect())
}

fn record(
    state: &AppState,
    project_id: &str,
    event: &str,
    execution: &OrbitExecution,
) -> Result<(), ApiError> {
    let outcomes: Vec<_> = execution
        .results
        .iter()
        .map(|r| json!({"repository_id": r.repository_id, "status": r.status, "action": r.action, "exit_code": r.exit_code}))
        .collect();
    state
        .store
        .lock()
        .map_err(internal)?
        .record_project_event(project_id, event, json!({"id": execution.id, "kind": execution.kind, "command": execution.command, "results": outcomes}))
        .map_err(internal)?;
    Ok(())
}

/// Record `orbit.started` for an exec or recipe run before any command runs
/// or creates its artifacts under `orbit/<execution>/`. The closing event is
/// recorded only once every command has ended, so after a crash this is the
/// only record tying the execution's folder to its project, and a purge
/// (ADR 0087) finds and moves the folder through it.
fn record_start(
    state: &AppState,
    project_id: &str,
    execution_id: &str,
    kind: &str,
    command: &[String],
    jobs: &[Result<(String, CommandSpec), OrbitResult>],
) -> Result<(), ApiError> {
    let repositories: Vec<&str> = jobs
        .iter()
        .filter_map(|job| job.as_ref().ok().map(|(id, _)| id.as_str()))
        .collect();
    state
        .store
        .lock()
        .map_err(internal)?
        .record_project_event(
            project_id,
            "orbit.started",
            json!({"id": execution_id, "kind": kind, "command": command, "repositories": repositories}),
        )
        .map_err(internal)?;
    Ok(())
}

fn artifacts(state: &AppState, execution: &str, repository_id: &str) -> PathBuf {
    state
        .config
        .data_dir
        .join("orbit")
        .join(execution)
        .join(repository_id)
}

/// `POST /api/v1/projects/{id}/orbit/exec`
pub async fn exec(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<OrbitExec>,
) -> Result<Json<OrbitExecution>, ApiError> {
    let orbit = Orbit::load(&state, &id)?;
    validate_command(&request.executable, &request.args)?;
    let timeout = request.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT_SECONDS);
    if !(1..=MAX_TIMEOUT_SECONDS).contains(&timeout) {
        return Err(unprocessable(format!(
            "timeout_seconds must be 1..={MAX_TIMEOUT_SECONDS}"
        )));
    }
    let selected = orbit.select(&request.repositories)?;
    let execution_id = uuid::Uuid::new_v4().to_string();
    let command: Vec<String> = std::iter::once(request.executable.clone())
        .chain(request.args.iter().cloned())
        .collect();
    let started_at = now();
    let jobs = selected
        .iter()
        .map(|registration| {
            if !present(registration) {
                return Err(skipped(
                    &registration.repository_id,
                    &command,
                    "the checkout is missing on this machine; run orbit sync",
                ));
            }
            Ok((
                registration.repository_id.clone(),
                CommandSpec {
                    recipe_id: "orbit-exec".into(),
                    executable: request.executable.clone(),
                    args: request.args.clone(),
                    repository_root: PathBuf::from(&registration.local_path),
                    cwd: request.cwd.clone().unwrap_or_else(|| ".".into()),
                    timeout: Duration::from_secs(timeout),
                    budget: None,
                    capabilities: Vec::new(),
                    artifact_dir: artifacts(&state, &execution_id, &registration.repository_id),
                    environment: Vec::new(),
                },
            ))
        })
        .collect::<Vec<_>>();
    record_start(&state, &id, &execution_id, "exec", &command, &jobs)?;
    let results = run_all(&state, jobs, request.parallel).await?;
    let execution = OrbitExecution {
        id: execution_id,
        project_id: id.clone(),
        kind: "exec".into(),
        command,
        started_at,
        finished_at: now(),
        results,
    };
    record(&state, &id, "orbit.executed", &execution)?;
    Ok(Json(execution))
}

/// `POST /api/v1/projects/{id}/orbit/run`
pub async fn run(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<OrbitRun>,
) -> Result<Json<OrbitExecution>, ApiError> {
    let orbit = Orbit::load(&state, &id)?;
    if orbit.manifest_revision.is_none() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "confirm the project manifest first; recipes come from its confirmed revision".into(),
        ));
    }
    let recipe = request.recipe.trim().to_owned();
    if recipe.is_empty() || recipe.len() > 200 {
        return Err(unprocessable("recipe must be a recipe id of 1..200 bytes"));
    }
    if !orbit
        .checks
        .iter()
        .any(|(_, checks)| checks.iter().any(|c| c.id == recipe))
    {
        return Err(unprocessable(format!(
            "no repository of this project defines the recipe {recipe}"
        )));
    }
    let selected = orbit.select(&request.repositories)?;
    let execution_id = uuid::Uuid::new_v4().to_string();
    let started_at = now();
    let jobs = selected
        .iter()
        .map(|registration| {
            let Some(check) = orbit
                .checks_of(&registration.repository_id)
                .iter()
                .find(|c| c.id == recipe)
            else {
                return Err(skipped(
                    &registration.repository_id,
                    &[],
                    format!("this repository's manifest has no recipe {recipe}"),
                ));
            };
            let command: Vec<String> = std::iter::once(check.executable.clone())
                .chain(check.args.iter().cloned())
                .collect();
            if !present(registration) {
                return Err(skipped(
                    &registration.repository_id,
                    &command,
                    "the checkout is missing on this machine; run orbit sync",
                ));
            }
            Ok((
                registration.repository_id.clone(),
                crate::baselines::recipe_spec(
                    &registration.local_path,
                    check,
                    &artifacts(&state, &execution_id, &registration.repository_id),
                ),
            ))
        })
        .collect::<Vec<_>>();
    record_start(
        &state,
        &id,
        &execution_id,
        "recipe",
        std::slice::from_ref(&recipe),
        &jobs,
    )?;
    let results = run_all(&state, jobs, request.parallel).await?;
    let execution = OrbitExecution {
        id: execution_id,
        project_id: id.clone(),
        kind: "recipe".into(),
        command: vec![recipe],
        started_at,
        finished_at: now(),
        results,
    };
    record(&state, &id, "orbit.recipe_ran", &execution)?;
    Ok(Json(execution))
}

fn sync_result(
    repository_id: &str,
    status: OrbitStatus,
    action: Option<&str>,
    reason: Option<String>,
    started_at: String,
) -> OrbitResult {
    OrbitResult {
        repository_id: repository_id.to_owned(),
        status,
        action: action.map(ToOwned::to_owned),
        exit_code: None,
        reason,
        command: Vec::new(),
        stdout_excerpt: String::new(),
        stderr_excerpt: String::new(),
        started_at,
        finished_at: now(),
    }
}

async fn sync_one(
    state: &AppState,
    registration: &RepositoryRegistration,
    fetch: bool,
) -> OrbitResult {
    let started_at = now();
    let id = registration.repository_id.as_str();
    let root = PathBuf::from(&registration.local_path);
    if present(registration) {
        if !fetch {
            return sync_result(
                id,
                OrbitStatus::Skipped,
                Some("unchanged"),
                Some("present; fetch not requested".into()),
                started_at,
            );
        }
        if registration.observation.identity.remote.is_none() {
            return sync_result(
                id,
                OrbitStatus::Skipped,
                Some("unchanged"),
                Some("no origin remote to fetch from".into()),
                started_at,
            );
        }
        return match state.git.fetch_origin(&root, FETCH_TIMEOUT).await {
            Ok(summary) => sync_result(
                id,
                OrbitStatus::Succeeded,
                Some("fetched"),
                (!summary.is_empty()).then_some(summary),
                started_at,
            ),
            Err(error) => sync_result(
                id,
                OrbitStatus::Failed,
                None,
                Some(error.to_string()),
                started_at,
            ),
        };
    }
    let Some(remote) = registration.observation.identity.remote.clone() else {
        return sync_result(
            id,
            OrbitStatus::Failed,
            None,
            Some("the checkout is missing and the registration has no remote to clone from".into()),
            started_at,
        );
    };
    if let Err(error) = state
        .git
        .clone_repository(&remote, &root, CLONE_TIMEOUT)
        .await
    {
        return sync_result(
            id,
            OrbitStatus::Failed,
            None,
            Some(error.to_string()),
            started_at,
        );
    }
    // The clone is only the registered repository if its roots contain the
    // registered ones; otherwise it is left for the developer to inspect.
    match state.git.inspect(&root).await {
        Ok(observation) => match registration.observation.identity.matches(&observation.identity) {
            Ok(()) => sync_result(id, OrbitStatus::Succeeded, Some("cloned"), Some(format!("cloned {remote}")), started_at),
            Err(error) => sync_result(id, OrbitStatus::Failed, Some("cloned"), Some(format!("cloned {remote}, but it is not the registered repository ({error}); the clone was left at {} for you to inspect", registration.local_path)), started_at),
        },
        Err(GitError::Unborn) => sync_result(id, OrbitStatus::Failed, Some("cloned"), Some("cloned an empty repository; its identity cannot be verified".into()), started_at),
        Err(error) => sync_result(id, OrbitStatus::Failed, Some("cloned"), Some(format!("cloned, but inspection failed: {error}")), started_at),
    }
}

/// `POST /api/v1/projects/{id}/orbit/sync`
pub async fn sync(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<OrbitSync>,
) -> Result<Json<OrbitExecution>, ApiError> {
    let orbit = Orbit::load(&state, &id)?;
    let selected = orbit.select(&request.repositories)?;
    let started_at = now();
    let mut results = Vec::new();
    for registration in &selected {
        results.push(sync_one(&state, registration, request.fetch.unwrap_or(true)).await);
    }
    let execution = OrbitExecution {
        id: uuid::Uuid::new_v4().to_string(),
        project_id: id.clone(),
        kind: "sync".into(),
        command: vec!["sync".into()],
        started_at,
        finished_at: now(),
        results,
    };
    record(&state, &id, "orbit.synced", &execution)?;
    Ok(Json(execution))
}

/// Preview lines shown per repository; the rest is counted.
const TIDY_PREVIEW_LINES: usize = 40;

fn change_summary(dirty: &DirtyState) -> String {
    let mut parts = Vec::new();
    for (count, what) in [
        (dirty.staged, "staged"),
        (dirty.unstaged, "unstaged"),
        (dirty.untracked, "untracked"),
        (dirty.conflicted, "conflicted"),
    ] {
        if count > 0 {
            parts.push(format!("{count} {what}"));
        }
    }
    let total = dirty.staged + dirty.unstaged + dirty.untracked + dirty.conflicted;
    format!(
        "{total} change{} ({})",
        if total == 1 { "" } else { "s" },
        parts.join(", ")
    )
}

fn preview_excerpt(lines: &[String]) -> String {
    let mut shown: Vec<String> = lines.iter().take(TIDY_PREVIEW_LINES).cloned().collect();
    if lines.len() > TIDY_PREVIEW_LINES {
        shown.push(format!("… and {} more", lines.len() - TIDY_PREVIEW_LINES));
    }
    shown.join("\n")
}

async fn tidy_one(
    state: &AppState,
    registration: &RepositoryRegistration,
    action: TidyAction,
    label: &str,
) -> OrbitResult {
    let started_at = now();
    let id = registration.repository_id.as_str();
    let result = |status, action: Option<&str>, reason: String, excerpt: String| {
        let mut result = sync_result(id, status, action, Some(reason), started_at.clone());
        result.stdout_excerpt = excerpt;
        result
    };
    if !present(registration) {
        return result(
            OrbitStatus::Skipped,
            None,
            "the registered checkout is missing on this machine; orbit sync clones it".into(),
            String::new(),
        );
    }
    let root = PathBuf::from(&registration.local_path);
    // Only the registered repository is ever changed.
    match state.git.inspect(&root).await {
        Ok(observation) => {
            if let Err(error) = registration
                .observation
                .identity
                .matches(&observation.identity)
            {
                return result(
                    OrbitStatus::Blocked,
                    None,
                    format!("repository identity changed since registration ({error}); nothing was changed"),
                    String::new(),
                );
            }
        }
        Err(error) => {
            return result(OrbitStatus::Failed, None, error.to_string(), String::new());
        }
    }
    let tidy = match state.git.tidy_state(&root).await {
        Ok(tidy) => tidy,
        Err(error) => return result(OrbitStatus::Failed, None, error.to_string(), String::new()),
    };
    let store_note = if tidy.store_changes > 0 {
        format!(
            " Luuna's own .luuna/ changes ({} path(s)) never block a run and are left as they are.",
            tidy.store_changes
        )
    } else {
        String::new()
    };
    let excerpt = preview_excerpt(&tidy.status);
    if action == TidyAction::Restore {
        let stashes = match state.git.tidy_stashes(&root).await {
            Ok(stashes) => stashes,
            Err(error) => {
                return result(OrbitStatus::Failed, None, error.to_string(), String::new())
            }
        };
        let Some(newest) = stashes.first() else {
            return result(
                OrbitStatus::Skipped,
                Some("unchanged"),
                "no stash made by lu repos tidy in this checkout".into(),
                String::new(),
            );
        };
        if let Some(operation) = tidy.in_progress {
            return result(
                OrbitStatus::Blocked,
                None,
                format!(
                    "{operation} is in progress; finish or abort it, then restore. {} is kept",
                    newest.subject
                ),
                excerpt,
            );
        }
        return match state.git.restore_tidy_stash(&root, newest).await {
            Ok(()) => result(
                OrbitStatus::Succeeded,
                Some("restored"),
                format!(
                    "restored {} ({}){}",
                    newest.subject,
                    &newest.commit[..newest.commit.len().min(12)],
                    if stashes.len() > 1 {
                        format!("; {} older tidy stash(es) remain", stashes.len() - 1)
                    } else {
                        String::new()
                    }
                ),
                String::new(),
            ),
            Err(error) => result(
                OrbitStatus::Failed,
                None,
                format!(
                    "{error}. The stash is kept: commit or stash what is in the way, then restore again (or git stash apply {})",
                    newest.commit
                ),
                excerpt,
            ),
        };
    }
    if let Some(operation) = tidy.in_progress {
        return result(
            OrbitStatus::Blocked,
            None,
            format!("{operation} is in progress; finish or abort it before a run. Nothing was changed.{store_note}"),
            excerpt,
        );
    }
    if tidy.dirty.conflicted > 0 {
        return result(
            OrbitStatus::Blocked,
            None,
            format!(
                "{} conflicted path(s); resolve them first. Nothing was changed.{store_note}",
                tidy.dirty.conflicted
            ),
            excerpt,
        );
    }
    if tidy.dirty.is_clean() {
        return result(
            OrbitStatus::Succeeded,
            Some("ready"),
            format!("nothing blocks a run.{store_note}")
                .trim_start()
                .to_owned(),
            String::new(),
        );
    }
    let summary = change_summary(&tidy.dirty);
    let tracked = tidy.dirty.staged + tidy.dirty.unstaged;
    match action {
        TidyAction::Preview => {
            let mut options =
                vec!["--stash saves them in a named stash (--restore brings them back)".to_owned()];
            if tidy.dirty.untracked > 0 && tracked == 0 {
                options.insert(
                    0,
                    "--ignore-untracked ignores them in this checkout only".to_owned(),
                );
            }
            result(
                OrbitStatus::Succeeded,
                Some("needs tidy"),
                format!("{summary} block a run: {}.{store_note}", options.join("; ")),
                excerpt,
            )
        }
        TidyAction::Stash => match state.git.stash_for_tidy(&root, label).await {
            Ok(stash) => {
                let left = state.git.code_changes(&root).await.ok();
                let short = stash
                    .as_deref()
                    .map(|c| c[..c.len().min(12)].to_owned())
                    .unwrap_or_default();
                match left.filter(|d| !d.is_clean()) {
                    Some(left) => result(
                        OrbitStatus::Failed,
                        stash.is_some().then_some("stashed"),
                        format!(
                            "stashed {summary} as {TIDY} {label} {short}, but {} remain; see git status",
                            change_summary(&left),
                            TIDY = luuna_git::TIDY_STASH_PREFIX
                        ),
                        excerpt,
                    ),
                    None => result(
                        OrbitStatus::Succeeded,
                        Some("stashed"),
                        format!(
                            "saved {summary} as \"{} {label}\" ({short}); bring them back with lu repos tidy --restore.{store_note}",
                            luuna_git::TIDY_STASH_PREFIX
                        ),
                        excerpt,
                    ),
                }
            }
            Err(error) => result(
                OrbitStatus::Failed,
                None,
                format!("{error}; nothing was stashed"),
                excerpt,
            ),
        },
        TidyAction::IgnoreUntracked => {
            if tracked > 0 {
                return result(
                    OrbitStatus::Blocked,
                    None,
                    format!("{summary}: changes to tracked files cannot be ignored; commit them or use --stash. Nothing was changed.{store_note}"),
                    excerpt,
                );
            }
            let paths = match state.git.untracked_paths(&root).await {
                Ok(paths) => paths,
                Err(error) => return result(OrbitStatus::Failed, None, error.to_string(), excerpt),
            };
            match state.git.ignore_locally(&root, &paths, label).await {
                Ok(file) => result(
                    OrbitStatus::Succeeded,
                    Some("ignored"),
                    format!(
                        "ignored {} untracked path(s) in {} (this checkout only, never committed; delete the lines to undo).{store_note}",
                        paths.len(),
                        file.display()
                    ),
                    paths.join("\n"),
                ),
                Err(error) => result(OrbitStatus::Failed, None, error.to_string(), excerpt),
            }
        }
        TidyAction::Restore => unreachable!("handled above"),
    }
}

/// `POST /api/v1/projects/{id}/orbit/tidy` (ADR 0079): get each checkout
/// ready for a run without discarding anything. `preview` changes nothing;
/// `stash`, `ignore_untracked` and `restore` are refused while a baseline or
/// workflow of the project may be using its checkouts.
pub async fn tidy(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<OrbitTidy>,
) -> Result<Json<OrbitExecution>, ApiError> {
    let orbit = Orbit::load(&state, &id)?;
    let selected = orbit.select(&request.repositories)?;
    if request.action != TidyAction::Preview {
        let active = state
            .store
            .lock()
            .map_err(internal)?
            .active_checkout_runs(&id)
            .map_err(internal)?;
        if let Some(run) = active.first() {
            return Err(ApiError(
                StatusCode::CONFLICT,
                format!("run {run} may be using this project's checkouts; tidy changes nothing until it ends (lu run cancel {run} stops it)"),
            ));
        }
    }
    let label = Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string();
    let started_at = now();
    let mut results = Vec::new();
    for registration in &selected {
        results.push(tidy_one(&state, registration, request.action, &label).await);
    }
    let execution = OrbitExecution {
        id: uuid::Uuid::new_v4().to_string(),
        project_id: id.clone(),
        kind: "tidy".into(),
        command: vec![request.action.name().into()],
        started_at,
        finished_at: now(),
        results,
    };
    if request.action != TidyAction::Preview {
        record(&state, &id, "orbit.tidied", &execution)?;
    }
    Ok(Json(execution))
}

/// `GET /api/v1/projects/{id}/orbit/sandbox?network=open|none`: what a sandbox
/// for this project may reach. Only present, registered checkouts are listed;
/// the home lives in the runtime's data directory and is created here.
pub async fn sandbox(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<SandboxQuery>,
) -> Result<Json<SandboxPlan>, ApiError> {
    let orbit = Orbit::load(&state, &id)?;
    let requested = match query.network.as_deref() {
        None => Network::Open,
        Some(value) => {
            Network::parse(value).ok_or_else(|| unprocessable("network must be open or none"))?
        }
    };
    // A repository's `network = "none"` (ADR 0071) cuts the network whatever
    // the request asks; nothing here can open it again.
    let settings = crate::repo_config::read_all(&state, &id).unwrap_or_default();
    let network = match crate::repo_config::effective(&settings).network {
        crate::repo_config::Network::None => Network::None,
        crate::repo_config::Network::Open => requested,
    };
    let repositories: Vec<(String, PathBuf)> = orbit
        .registrations
        .iter()
        .filter(|r| present(r))
        .filter_map(|r| {
            std::fs::canonicalize(&r.local_path).ok().map(|p| {
                (
                    r.repository_id.clone(),
                    PathBuf::from(luuna_sandbox::display(&p)),
                )
            })
        })
        .collect();
    let data_dir = std::fs::canonicalize(&state.config.data_dir)
        .map(|p| PathBuf::from(luuna_sandbox::display(&p)))
        .map_err(internal)?;
    // Registration already refuses a checkout overlapping the data directory;
    // the plan re-checks it because the sandbox would otherwise expose it.
    if repositories
        .iter()
        .any(|(_, path)| path.starts_with(&data_dir) || data_dir.starts_with(path))
    {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "a repository overlaps the runtime data directory and cannot be sandboxed".into(),
        ));
    }
    let sandbox_dir = data_dir.join("sandboxes").join(&id);
    std::fs::create_dir_all(sandbox_dir.join("home")).map_err(internal)?;
    Ok(Json(luuna_sandbox::plan(
        &id,
        &repositories,
        &sandbox_dir,
        network,
        luuna_sandbox::host_backend(),
    )))
}

/// `?repository=<id>` for the Git tab's reads; the first registration when omitted.
#[derive(Deserialize)]
pub struct GitQuery {
    pub repository: Option<String>,
    pub path: Option<String>,
    #[serde(default)]
    pub staged: bool,
}

/// One Git tab action (ADR 0096). `action` names it; the other fields are its arguments.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitRequest {
    pub repository: Option<String>,
    pub action: String,
    #[serde(default)]
    pub paths: Vec<String>,
    pub message: Option<String>,
    pub branch: Option<String>,
}

impl GitRequest {
    fn action(&self) -> Result<luuna_git::GitAction, ApiError> {
        use luuna_git::GitAction;
        let required = |value: &Option<String>, what: &str| {
            value
                .clone()
                .ok_or_else(|| unprocessable(format!("{} needs {what}", self.action)))
        };
        let action = match self.action.as_str() {
            "stage" => GitAction::Stage {
                paths: self.paths.clone(),
            },
            "unstage" => GitAction::Unstage {
                paths: self.paths.clone(),
            },
            "commit" => GitAction::Commit {
                message: required(&self.message, "a message")?,
            },
            "switch" => GitAction::Switch {
                branch: required(&self.branch, "a branch")?,
            },
            "create_branch" => GitAction::CreateBranch {
                branch: required(&self.branch, "a branch")?,
            },
            "fetch" => GitAction::Fetch,
            "pull" => GitAction::Pull,
            "push" => GitAction::Push,
            "stash" => GitAction::Stash {
                message: self.message.clone(),
            },
            "stash_pop" => GitAction::StashPop,
            other => {
                return Err(unprocessable(format!(
                    "unknown Git action {other:?}; use stage, unstage, commit, switch, create_branch, fetch, pull, push, stash or stash_pop"
                )))
            }
        };
        action.validate().map_err(unprocessable)?;
        Ok(action)
    }
}

/// What the Git tab shows: the chosen checkout's panel, or why it cannot be read.
#[derive(Debug, Serialize)]
pub struct GitView {
    pub project_id: String,
    pub repository_id: String,
    pub local_path: String,
    /// Every registered repository id, for the tab's repository picker.
    pub repositories: Vec<String>,
    pub observed_at: String,
    pub panel: Option<luuna_git::GitPanel>,
    pub error: Option<String>,
    /// The action's summary (POST only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

/// The one registration a Git tab request names, checked to still be the
/// registered repository before anything reads or changes it.
async fn git_target(
    state: &AppState,
    orbit: &Orbit,
    repository: Option<&str>,
) -> Result<(RepositoryRegistration, Result<PathBuf, String>), ApiError> {
    let registration = match repository {
        Some(id) => orbit.select(&[id.to_owned()])?.remove(0),
        None => orbit
            .registrations
            .first()
            .cloned()
            .ok_or_else(|| unprocessable("this project has no registered repository yet"))?,
    };
    if !present(&registration) {
        let problem =
            "the registered checkout is missing on this machine; orbit sync clones it".to_owned();
        return Ok((registration, Err(problem)));
    }
    let root = PathBuf::from(&registration.local_path);
    let checked = match state.git.inspect(&root).await {
        Ok(observation) => registration
            .observation
            .identity
            .matches(&observation.identity)
            .map(|_| root)
            .map_err(|error| format!("repository identity changed since registration ({error}); rebind it before using Git here")),
        Err(error) => Err(error.to_string()),
    };
    Ok((registration, checked))
}

async fn git_view(
    state: &AppState,
    id: &str,
    orbit: &Orbit,
    registration: RepositoryRegistration,
    root: Result<PathBuf, String>,
    result: Option<String>,
) -> GitView {
    let (panel, error) = match root {
        Ok(root) => match state.git.panel(&root).await {
            Ok(panel) => (Some(panel), None),
            Err(error) => (None, Some(error.to_string())),
        },
        Err(problem) => (None, Some(problem)),
    };
    GitView {
        project_id: id.to_owned(),
        repository_id: registration.repository_id,
        local_path: registration.local_path,
        repositories: orbit
            .registrations
            .iter()
            .map(|r| r.repository_id.clone())
            .collect(),
        observed_at: now(),
        panel,
        error,
        result,
    }
}

/// `GET /api/v1/projects/{id}/orbit/git?repository=<id>`: the Git tab (ADR 0096). Read-only.
pub async fn git_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<GitQuery>,
) -> Result<Json<GitView>, ApiError> {
    let orbit = Orbit::load(&state, &id)?;
    let (registration, root) = git_target(&state, &orbit, query.repository.as_deref()).await?;
    Ok(Json(
        git_view(&state, &id, &orbit, registration, root, None).await,
    ))
}

/// `GET /api/v1/projects/{id}/orbit/git/diff?repository=<id>&path=<path>&staged=true`:
/// one path's diff, as text. Read-only.
pub async fn git_diff(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<GitQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let orbit = Orbit::load(&state, &id)?;
    let path = query
        .path
        .clone()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| unprocessable("name the path to diff"))?;
    let (registration, root) = git_target(&state, &orbit, query.repository.as_deref()).await?;
    let root = root.map_err(|problem| ApiError(StatusCode::CONFLICT, problem))?;
    let diff = state
        .git
        .panel_diff(&root, &path, query.staged)
        .await
        .map_err(|error| ApiError(StatusCode::CONFLICT, error.to_string()))?;
    Ok(Json(json!({
        "project_id": id,
        "repository_id": registration.repository_id,
        "path": path,
        "staged": query.staged,
        "diff": diff,
    })))
}

/// `POST /api/v1/projects/{id}/orbit/git`: one Git action in one registered
/// checkout (ADR 0096), recorded as a project event. Refused while a run may be
/// using the project's checkouts. Returns the panel as it is afterwards.
pub async fn git_act(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<GitRequest>,
) -> Result<Json<GitView>, ApiError> {
    let action = request.action()?;
    let orbit = Orbit::load(&state, &id)?;
    let active = state
        .store
        .lock()
        .map_err(internal)?
        .active_checkout_runs(&id)
        .map_err(internal)?;
    if let Some(run) = active.first() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!("run {run} may be using this project's checkouts; Git actions wait until it ends (lu run cancel {run} stops it)"),
        ));
    }
    let (registration, root) = git_target(&state, &orbit, request.repository.as_deref()).await?;
    let root = root.map_err(|problem| ApiError(StatusCode::CONFLICT, problem))?;
    let outcome = state.git.panel_act(&root, &action).await;
    let (status, summary) = match &outcome {
        Ok(summary) => ("succeeded", summary.clone()),
        Err(error) => ("failed", error.to_string()),
    };
    state
        .store
        .lock()
        .map_err(internal)?
        .record_project_event(
            &id,
            "orbit.git",
            json!({"repository_id": registration.repository_id, "action": action.name(), "status": status, "paths": request.paths.len()}),
        )
        .map_err(internal)?;
    if outcome.is_err() {
        return Err(ApiError(StatusCode::CONFLICT, summary));
    }
    let root = Ok(root);
    Ok(Json(
        git_view(&state, &id, &orbit, registration, root, Some(summary)).await,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_in_flight_count_is_released_when_each_operation_ends() {
        let counts = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        counts.lock().unwrap().insert("app".to_string(), 2);
        let first = InFlight {
            counts: counts.clone(),
            project: "app".into(),
        };
        let second = InFlight {
            counts: counts.clone(),
            project: "app".into(),
        };
        drop(first);
        assert_eq!(counts.lock().unwrap().get("app"), Some(&1));
        drop(second);
        assert!(counts.lock().unwrap().is_empty());
    }
}
