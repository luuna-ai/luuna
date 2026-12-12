//! M2b: run a repository's confirmed check recipes as a supervised baseline and
//! persist deterministic evidence bound to the manifest, commit, tree and host.
//! A baseline is a run: it shares creation, events, replay, SSE, cancellation
//! and restart interruption with every other run the runtime owns. A checkout
//! with changes outside `.luuna/` is not its commit, so its checks run in a
//! temporary Luuna-owned worktree at HEAD and the checkout is never touched
//! (ADR 0084).
use crate::{internal, not_found, ApiError, AppState};
use axum::{
    extract::{Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{SecondsFormat, Utc};
use luuna_domain::{
    valid_project_id, BaselineEvidence, BaselineIdentity, BaselineStatus, CheckResult, CheckStatus,
    DirtyState, ExecutionProfile, ManifestCheck, RunState, SCHEMA_VERSION,
};
use luuna_executor::{
    artifact_hashes, artifact_id, reconcile_process_group, CommandSpec, Executor,
    GroupReconciliation, Probe, ProcessGroup, Progress,
};
use luuna_storage::{ManifestRecord, RepositoryRegistration, RunRecord, Store};
use serde::Deserialize;
use serde_json::json;
use std::{path::PathBuf, time::Duration};
use tokio::sync::{mpsc, watch};

/// Output events per check kept in the durable stream; artifacts hold everything.
const MAX_OUTPUT_EVENTS: usize = 200;
const MAX_ARTIFACT_RESPONSE: usize = 16 * 1024 * 1024;
/// Dirty paths named in a blocked baseline's reason; the event keeps the full recorded list.
const NAMED_DIRTY_PATHS: usize = 5;
/// The private folder that holds baselines' temporary worktrees, apart from
/// writer worktrees: nothing in it outlives its run (ADR 0084).
const BASELINE_WORKTREES: &str = "baseline-worktrees";
/// Appended to a worktree baseline that failed or was blocked for a reason
/// other than drift, since the checkout's own files may be what it lacked.
const WORKTREE_NOTE: &str = "the checks ran in a temporary Luuna-owned worktree at the recorded commit because the checkout has changes outside .luuna/, so files Git does not track (installed dependencies, .env files, build caches) and submodule contents were not there; if the checks need them, run lu repos tidy --stash and start the baseline again to run it in the checkout (lu repos tidy --restore brings the changes back)";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartBaseline {
    pub repository_id: String,
    /// Also run recipes the manifest marks optional; they never affect the verdict.
    #[serde(default)]
    pub include_optional: bool,
}

#[derive(Deserialize)]
pub struct ArtifactId {
    pub id: String,
    pub artifact_id: String,
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn project_not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "project not found".into())
}

/// Every baseline of the project, newest first. A blocked baseline that shows
/// no usable testing setup carries the `prerequisite` offer (ADR 0022), and
/// each baseline says where its checks ran as `checkout` (ADR 0084).
pub async fn list_baselines(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    if !valid_project_id(&id) {
        return Err(project_not_found());
    }
    let store = state.store.lock().map_err(internal)?;
    store
        .get_project(&id)
        .map_err(internal)?
        .ok_or_else(project_not_found)?;
    store
        .baselines(&id)
        .map_err(internal)?
        .into_iter()
        .map(|evidence| {
            let prerequisite = evidence.testing_prerequisite();
            let checkout = recorded_checkout(&store, &evidence.run_id);
            let mut view = serde_json::to_value(evidence).map_err(internal)?;
            if let Some(prerequisite) = prerequisite {
                view["prerequisite"] = serde_json::to_value(prerequisite).map_err(internal)?;
            }
            if let Some(checkout) = checkout {
                view["checkout"] = checkout;
            }
            Ok(view)
        })
        .collect::<Result<Vec<_>, ApiError>>()
        .map(Json)
}

/// Where a baseline's checks ran, as its `baseline.started` event recorded
/// it; `None` for a baseline recorded before ADR 0084 or an unreadable stream.
fn recorded_checkout(store: &Store, run_id: &str) -> Option<serde_json::Value> {
    store
        .events_page(run_id, 0, None, 20)
        .ok()?
        .into_iter()
        .find(|event| event.event_type == "baseline.started")?
        .payload
        .get("checkout")
        .cloned()
}

/// The settled baseline's prerequisite offer, recorded durably on the run as
/// `baseline.prerequisite_offered` and returned for the run's final metadata.
fn offer_prerequisite(
    state: &AppState,
    run_id: &str,
    baseline_id: &str,
) -> Option<serde_json::Value> {
    let evidence = state
        .store
        .lock()
        .ok()?
        .get_baseline(baseline_id)
        .ok()
        .flatten()?;
    let prerequisite = serde_json::to_value(evidence.testing_prerequisite()?).ok()?;
    let _ = state.event(
        run_id,
        "baseline.prerequisite_offered",
        prerequisite.clone(),
    );
    Some(prerequisite)
}

pub async fn start_baseline(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<StartBaseline>,
) -> Result<(StatusCode, Json<RunRecord>), ApiError> {
    if !valid_project_id(&id) {
        return Err(project_not_found());
    }
    let (manifest, registration) = {
        let store = state.store.lock().map_err(internal)?;
        store
            .get_project(&id)
            .map_err(internal)?
            .ok_or_else(project_not_found)?;
        let manifest = store
            .current_manifest(&id)
            .map_err(internal)?
            .ok_or(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "confirm a manifest before running a baseline".into(),
            ))?;
        let registration = store
            .repositories(&id)
            .map_err(internal)?
            .into_iter()
            .find(|r| r.repository_id == request.repository_id)
            .ok_or(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "repository is not registered in this project".into(),
            ))?;
        (manifest, registration)
    };
    let repository = manifest
        .manifest
        .repositories
        .iter()
        .find(|r| r.id == request.repository_id)
        .cloned()
        .ok_or(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "repository is not part of the confirmed manifest".into(),
        ))?;
    let recipes: Vec<ManifestCheck> = repository
        .checks
        .iter()
        .filter(|c| c.required || request.include_optional)
        .cloned()
        .collect();
    let required: Vec<String> = repository
        .checks
        .iter()
        .filter(|c| c.required)
        .map(|c| c.id.clone())
        .collect();
    let run_id = uuid::Uuid::new_v4().to_string();
    let (tx, rx) = watch::channel(false);
    let mut active = state.active.lock().map_err(internal)?;
    // One baseline per repository at a time: two would run the same recipes in
    // the same developer checkout and contend for its files, caches and ports.
    // Decided under the active-run lock, before this run exists.
    {
        let store = state.store.lock().map_err(internal)?;
        for active_id in active.keys() {
            let Some(other) = store.get_run(active_id).map_err(internal)? else {
                continue;
            };
            if !other.state.is_terminal()
                && other.metadata["kind"] == "baseline"
                && other.metadata["project_id"] == id.as_str()
                && other.metadata["repository_id"] == request.repository_id.as_str()
            {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    format!(
                        "baseline run {} is already running for repository {}; wait for it to settle or cancel it",
                        other.id, request.repository_id
                    ),
                ));
            }
        }
    }
    if active.len() >= crate::active_run_limit() {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "four runs are already active".into(),
        ));
    }
    let metadata = json!({
        "kind": "baseline",
        "project_id": id,
        "repository_id": request.repository_id,
        "manifest_revision": manifest.revision,
        "manifest_hash": manifest.hash,
        "recipes": recipes.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
        "required_checks": required,
        "include_optional": request.include_optional,
    });
    let run = state
        .store
        .lock()
        .map_err(internal)?
        .create_run(&run_id, &id, metadata)
        .map_err(internal)?;
    active.insert(run_id.clone(), tx);
    drop(active);
    let job = BaselineJob {
        run_id: run_id.clone(),
        project_id: id,
        manifest,
        registration,
        execution: repository.execution,
        recipes,
        required,
    };
    state.spawn_supervised(run_id, baseline_worker(state.clone(), job, rx));
    Ok((StatusCode::ACCEPTED, Json(run)))
}

struct BaselineJob {
    run_id: String,
    project_id: String,
    manifest: ManifestRecord,
    registration: RepositoryRegistration,
    execution: ExecutionProfile,
    recipes: Vec<ManifestCheck>,
    required: Vec<String>,
}

/// A recipe's command in `root`: the registered checkout, or the baseline's
/// temporary worktree when the checkout has changes (ADR 0084).
fn spec_for(
    root: &std::path::Path,
    recipe: &ManifestCheck,
    artifact_dir: &std::path::Path,
) -> CommandSpec {
    let mut spec = recipe_spec(&root.to_string_lossy(), recipe, artifact_dir);
    spec.repository_root = root.to_path_buf();
    spec
}

pub(crate) fn recipe_spec(
    local_path: &str,
    recipe: &ManifestCheck,
    artifact_dir: &std::path::Path,
) -> CommandSpec {
    CommandSpec {
        recipe_id: recipe.id.clone(),
        executable: recipe.executable.clone(),
        args: recipe.args.clone(),
        repository_root: PathBuf::from(local_path),
        cwd: recipe.cwd.clone(),
        timeout: Duration::from_secs(recipe.timeout_seconds),
        budget: None,
        capabilities: recipe.capabilities.clone(),
        artifact_dir: artifact_dir.to_path_buf(),
        environment: Vec::new(),
    }
}

/// Relay one check's executor progress into the run's durable events: the
/// started process group (restart recovery reaps its survivors after a hard
/// kill), any descendants reaped once it settled and, when `output` is set,
/// the first `MAX_OUTPUT_EVENTS` output chunks. The relay ends when the
/// executor drops its sender.
pub(crate) fn relay_progress(
    state: &AppState,
    run_id: &str,
    recipe_id: &str,
    output: bool,
) -> (mpsc::Sender<Progress>, tokio::task::JoinHandle<()>) {
    // Display progress is bounded and never backpressures the child's pipes.
    let (progress, mut updates) = mpsc::channel::<Progress>(luuna_executor::PROGRESS_CAPACITY);
    let relay_state = state.clone();
    let relay_run = run_id.to_owned();
    let relay_recipe = recipe_id.to_owned();
    let relay = crate::dispatch::worker(async move {
        let mut emitted = 0usize;
        while let Some(update) = updates.recv().await {
            match update {
                Progress::Started {
                    pid,
                    command,
                    group,
                } => {
                    let _ = relay_state.event(
                        &relay_run,
                        "check.spawned",
                        json!({"recipe_id": relay_recipe, "pid": pid, "command": command, "process_group": group}),
                    );
                }
                Progress::Output { stream, chunk } => {
                    if output && emitted < MAX_OUTPUT_EVENTS {
                        emitted += 1;
                        let _ = relay_state.event(
                            &relay_run,
                            "check.output",
                            json!({"recipe_id": relay_recipe, "stream": stream, "chunk": chunk, "truncated_stream": emitted == MAX_OUTPUT_EVENTS, "display_only": true}),
                        );
                    }
                }
                Progress::Reaped { descendants } => {
                    let _ = relay_state.event(
                        &relay_run,
                        "check.reaped",
                        json!({"recipe_id": relay_recipe, "descendants": descendants}),
                    );
                }
            }
        }
    });
    (progress, relay)
}

/// Startup recovery, before any work is accepted. A runtime that died while
/// a check ran could not stop the check's descendants: Linux kills only the
/// direct child with it, macOS not even that, and Windows only when the
/// check's job object held the tree. Every process group recorded for a run
/// this restart is about to interrupt is reconciled: verified survivors are
/// terminated and named in `check.orphans_reaped`, and processes that may
/// belong to the group but cannot be verified are left alone and named in
/// `check.orphans_unverified`, so a resumed validation never runs beside them
/// unknowingly. Pi sessions record their tree in the event that starts them
/// and are reconciled the same way, as `pi.orphans_reaped` and
/// `pi.orphans_unverified` (ADR 0090).
pub(crate) fn reap_orphaned_checks(store: &mut Store) -> luuna_storage::Result<()> {
    for (run_id, event) in store.recovery_check_events()? {
        // A Pi session's tree is reconciled the same way (ADR 0090); its
        // outcome is named for Pi, with the event that recorded it.
        let (reaped, unverified, subject) = if event.event_type == "check.spawned" {
            (
                "check.orphans_reaped",
                "check.orphans_unverified",
                json!({"recipe_id": event.payload["recipe_id"]}),
            )
        } else {
            (
                "pi.orphans_reaped",
                "pi.orphans_unverified",
                json!({"started_by": event.event_type}),
            )
        };
        let Ok(group) =
            serde_json::from_value::<ProcessGroup>(event.payload["process_group"].clone())
        else {
            eprintln!("luuna-runtime: skipped malformed process ownership for run {run_id}");
            continue;
        };
        match reconcile_process_group(&group) {
            GroupReconciliation::Gone => {}
            GroupReconciliation::Reaped(processes) => {
                let mut payload = subject;
                payload["pgid"] = json!(group.pgid);
                payload["processes"] = json!(processes);
                store.append_event(&run_id, reaped, payload)?;
            }
            GroupReconciliation::Unverified { processes, reason } => {
                let mut payload = subject;
                payload["pgid"] = json!(group.pgid);
                payload["processes"] = json!(processes);
                payload["reason"] = json!(reason);
                store.append_event(&run_id, unverified, payload)?;
            }
        }
    }
    Ok(())
}

/// Why a checkout that is not an exact commit blocks a baseline, naming the
/// paths and the `lu repos tidy` action that clears it (ADR 0079). Untracked
/// files alone are often output an earlier check wrote; Git-ignored files
/// never count, so ignoring them resolves the block. `.luuna/` never counts.
fn dirty_checkout_reason(dirty: &DirtyState) -> String {
    let named = named_paths(dirty);
    if dirty.staged + dirty.unstaged + dirty.conflicted == 0 {
        return format!(
            "checkout is not at an exact commit: {} untracked path(s) ({named}); untracked files block a baseline even when an earlier check wrote them (build output, caches, reports): add them to .gitignore, since Git-ignored files never block a baseline, or run lu repos tidy --ignore-untracked to ignore them in this checkout only",
            dirty.untracked
        );
    }
    format!(
        "checkout is not at an exact commit: {} staged, {} unstaged, {} untracked and {} conflicted paths ({named}); commit your changes, or run lu repos tidy --stash to set them aside in a named stash (lu repos tidy --restore brings them back)",
        dirty.staged, dirty.unstaged, dirty.untracked, dirty.conflicted
    )
}

/// The first recorded dirty paths, for a reason; the event keeps them all.
fn named_paths(dirty: &DirtyState) -> String {
    let mut named = dirty
        .paths
        .iter()
        .take(NAMED_DIRTY_PATHS)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let more = dirty.paths.len().saturating_sub(NAMED_DIRTY_PATHS);
    if more > 0 || dirty.truncated {
        named.push_str(", and more");
    }
    named
}

/// Where a baseline's temporary worktree lives: a private folder per run,
/// apart from writer worktrees, which restart recovery empties (ADR 0084).
fn baseline_worktree_path(state: &AppState, run_id: &str, repository_id: &str) -> PathBuf {
    state
        .config
        .data_dir
        .join(BASELINE_WORKTREES)
        .join(run_id)
        .join(repository_id)
}

/// Create a baseline's detached worktree at `commit` with the writer's own
/// creation (filters disabled, absolute gitfile, no submodules, binding and
/// HEAD verified). On failure whatever was created is removed as far as it
/// can be, and the error is returned for the blocked reason.
async fn create_baseline_worktree(
    state: &AppState,
    root: &std::path::Path,
    worktree: &std::path::Path,
    commit: &str,
) -> Result<(), String> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let created = match worktree.parent().map(|run_dir| builder.create(run_dir)) {
        Some(Ok(())) => state
            .git
            .add_detached_worktree(root, worktree, commit)
            .await
            .map_err(|error| error.to_string()),
        Some(Err(error)) => Err(format!("cannot create its private folder: {error}")),
        None => Err("the worktree path has no parent folder".to_owned()),
    };
    if created.is_err() {
        let _ = remove_baseline_worktree(state, root, worktree).await;
    }
    created
}

/// Remove a baseline's temporary worktree: through Git first, then, when Git
/// cannot, by removing the files and Git's record of them directly. The
/// run's folder goes too once it is empty.
async fn remove_baseline_worktree(
    state: &AppState,
    root: &std::path::Path,
    worktree: &std::path::Path,
) -> Result<(), String> {
    let removed = match state.git.remove_worktree(root, worktree).await {
        // Anything Git left behind goes too; nothing left is nothing to do.
        Ok(()) => remove_owned_worktree(worktree),
        Err(git) => remove_owned_worktree(worktree).map_err(|error| format!("{git}; {error}")),
    };
    if let Some(run_dir) = worktree.parent() {
        let _ = std::fs::remove_dir(run_dir);
    }
    removed
}

/// Remove one entry of the baseline worktree folder without Git. A file or a
/// symbolic link is removed itself and never followed. A real directory is
/// removed with, when its gitfile and Git's administrative entry name each
/// other (`luuna_git::worktree_binding`), that entry, so Git no longer lists
/// the worktree; an entry that cannot be verified is left for `git worktree
/// prune`.
pub(crate) fn remove_owned_worktree(worktree: &std::path::Path) -> Result<(), String> {
    use std::io::ErrorKind;
    let gone = |error: &std::io::Error| {
        matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
    };
    let metadata = match std::fs::symlink_metadata(worktree) {
        Ok(metadata) => metadata,
        Err(error) if gone(&error) => return Ok(()),
        Err(error) => return Err(format!("cannot read the worktree folder: {error}")),
    };
    if !metadata.is_dir() {
        return std::fs::remove_file(worktree)
            .or_else(|_| std::fs::remove_dir(worktree))
            .map_err(|error| format!("cannot remove the worktree entry: {error}"));
    }
    let binding = luuna_git::worktree_binding(worktree).ok();
    match std::fs::remove_dir_all(worktree) {
        Err(error) if !gone(&error) => {
            return Err(format!("cannot remove the worktree's files: {error}"));
        }
        _ => {}
    }
    if let Some(binding) = binding {
        match std::fs::remove_dir_all(&binding.git_dir) {
            Err(error) if !gone(&error) => {
                return Err(format!(
                    "cannot remove Git's record of the worktree: {error}"
                ));
            }
            _ => {}
        }
        // Git removes its `worktrees` folder once the last entry is gone.
        let _ = std::fs::remove_dir(binding.common_dir.join("worktrees"));
    }
    Ok(())
}

/// Startup recovery (ADR 0084), after the owner lock, the orphan reaping and
/// the interruption of active runs, before any work is admitted. A runtime
/// that stopped before a baseline settled can leave its temporary worktree,
/// and nothing in the baseline worktree folder outlives its run, so all of it
/// is removed; the run, when it exists, records `baseline.worktree.removed`
/// or `baseline.worktree.cleanup_failed`. Writer worktrees are never touched,
/// and nothing here fails startup.
pub(crate) fn remove_stale_baseline_worktrees(data_dir: &std::path::Path, store: &mut Store) {
    let folder = data_dir.join(BASELINE_WORKTREES);
    if !std::fs::symlink_metadata(&folder).is_ok_and(|metadata| metadata.is_dir()) {
        return;
    }
    let runs = match std::fs::read_dir(&folder) {
        Ok(runs) => runs,
        Err(error) => {
            eprintln!("luuna-runtime: cannot read the baseline worktree folder: {error}");
            return;
        }
    };
    for run in runs.flatten() {
        let run_dir = run.path();
        let run_id = run.file_name().to_string_lossy().into_owned();
        if !run.file_type().is_ok_and(|kind| kind.is_dir()) {
            if let Err(error) = remove_owned_worktree(&run_dir) {
                eprintln!("luuna-runtime: cannot remove a stray baseline worktree entry: {error}");
            }
            continue;
        }
        let worktrees = match std::fs::read_dir(&run_dir) {
            Ok(worktrees) => worktrees.flatten().collect::<Vec<_>>(),
            Err(error) => {
                eprintln!(
                    "luuna-runtime: cannot read the baseline worktrees of run {run_id}: {error}"
                );
                continue;
            }
        };
        let recorded = store.get_run(&run_id).ok().flatten().is_some();
        for worktree in worktrees {
            let path = worktree.path();
            let repository_id = worktree.file_name().to_string_lossy().into_owned();
            let path_text = path.to_string_lossy().into_owned();
            let (kind, payload) = match remove_owned_worktree(&path) {
                Ok(()) => (
                    "baseline.worktree.removed",
                    json!({"repository_id": repository_id, "path": path_text, "by": "restart"}),
                ),
                Err(reason) => {
                    eprintln!(
                        "luuna-runtime: cannot remove the baseline worktree of run {run_id}: {reason}"
                    );
                    (
                        "baseline.worktree.cleanup_failed",
                        json!({"repository_id": repository_id, "path": path_text, "by": "restart", "reason": reason}),
                    )
                }
            };
            if recorded {
                if let Err(error) = store.append_event(&run_id, kind, payload) {
                    eprintln!("luuna-runtime: cannot record {kind} on run {run_id}: {error}");
                }
            }
        }
        let _ = std::fs::remove_dir(&run_dir);
    }
}

/// Remove a baseline's temporary worktree before its run settles, and record
/// the outcome on the run. A worktree that cannot be removed is left for
/// restart recovery.
async fn release_baseline_worktree(
    state: &AppState,
    job: &BaselineJob,
    root: &std::path::Path,
    worktree: Option<&std::path::Path>,
) {
    let Some(worktree) = worktree else {
        return;
    };
    let path = worktree.to_string_lossy();
    let repository_id = &job.registration.repository_id;
    let _ = match remove_baseline_worktree(state, root, worktree).await {
        Ok(()) => state.event(
            &job.run_id,
            "baseline.worktree.removed",
            json!({"repository_id": repository_id, "path": path, "by": "baseline"}),
        ),
        Err(error) => state.event(
            &job.run_id,
            "baseline.worktree.cleanup_failed",
            json!({"repository_id": repository_id, "path": path, "by": "baseline", "reason": format!("{error}; restart recovery removes it")}),
        ),
    };
}

/// Whether a worktree baseline's pass is still evidence for the recorded
/// commit once its checks finished: the worktree is still bound to the
/// registered repository, at that commit, with that tree and no tracked
/// change, and the registered repository keeps its identity. The developer's
/// own HEAD and files are theirs to change meanwhile, and untracked output
/// in the worktree is discarded with it.
async fn worktree_drift(
    state: &AppState,
    job: &BaselineJob,
    root: &std::path::Path,
    worktree: &std::path::Path,
    identity: &BaselineIdentity,
) -> Option<String> {
    if let Err(error) = state.git.verify_worktree_binding(root, worktree).await {
        return Some(format!(
            "the worktree's repository metadata changed while checks ran: {error}"
        ));
    }
    match state.git.head_commit(worktree).await {
        Err(error) => {
            return Some(format!(
                "the worktree could not be re-inspected after the checks: {error}"
            ))
        }
        Ok(after) if after != identity.commit => {
            return Some(format!(
                "HEAD moved from {} to {after} while checks ran",
                identity.commit
            ))
        }
        Ok(_) => {}
    }
    if let Err(error) = state
        .git
        .verify_candidate(worktree, &identity.commit, &identity.tree)
        .await
    {
        let paths = state
            .git
            .tracked_changes(worktree)
            .await
            .unwrap_or_default();
        if paths.is_empty() {
            return Some(format!(
                "tracked files were modified while checks ran: {error}"
            ));
        }
        let mut named = paths
            .iter()
            .take(NAMED_DIRTY_PATHS)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if paths.len() > NAMED_DIRTY_PATHS {
            named.push_str(", and more");
        }
        return Some(format!(
            "tracked files were modified while checks ran: {} path(s) ({named})",
            paths.len()
        ));
    }
    match state.git.inspect(root).await {
        Ok(after) => job
            .registration
            .observation
            .identity
            .matches(&after.identity)
            .err()
            .map(|error| {
                crate::projects::identity_changed(
                    &job.manifest.manifest.id,
                    &job.registration.repository_id,
                    error,
                )
                .1
            }),
        Err(error) => Some(format!(
            "repository could not be re-inspected after the checks: {error}"
        )),
    }
}

/// Settle a baseline the worker is finishing or can no longer complete. A
/// failed write is retried once, so a transient storage error does not leave
/// the record `running`, where it would withhold implementation and the next
/// baseline until a restart.
async fn settle_baseline(
    state: &AppState,
    baseline_id: &str,
    status: BaselineStatus,
    reason: Option<&str>,
) -> Result<(), String> {
    let attempt = || {
        state
            .store
            .lock()
            .map_err(|_| "store poisoned".to_owned())
            .and_then(|mut store| {
                store
                    .finish_baseline(baseline_id, status, reason)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            })
    };
    match attempt() {
        Ok(()) => Ok(()),
        Err(_) => {
            tokio::time::sleep(Duration::from_millis(100)).await;
            attempt()
        }
    }
}

/// How many times a required check whose result is `Failed` is run again
/// (never `Blocked`, `TimedOut`, `Cancelled` or `Interrupted`). A liquid
/// limit read from `LUUNA_CHECK_RETRIES` (default 1, at most 5) until it moves
/// into project settings.
pub(crate) fn check_retries() -> u32 {
    std::env::var("LUUNA_CHECK_RETRIES")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(1)
        .min(5)
}

/// The artifact identity of one attempt of a recipe: the first keeps the
/// recipe's own name, a retry adds `.r<n>` so no execution overwrites another.
pub(crate) fn attempt_recipe_id(recipe: &str, attempt: u32) -> String {
    if attempt == 0 {
        recipe.to_owned()
    } else {
        format!("{recipe}.r{attempt}")
    }
}

/// The order a baseline runs its recipes in: dependency preparation (`npm
/// install`, `pip install -r`, …) first, then everything else, each group in
/// manifest order. Every later check may need what preparation installs, so a
/// manifest that lists a test before its install still installs first
/// (luuna-aa6d). Probing and the recorded required set keep manifest order.
fn run_order(recipes: &[ManifestCheck]) -> Vec<&ManifestCheck> {
    let mut ordered: Vec<&ManifestCheck> = recipes.iter().collect();
    ordered.sort_by_key(|recipe| {
        !crate::candidates::is_preparation_step(&recipe.id, &recipe.executable, &recipe.args)
    });
    ordered
}

pub(crate) fn artifact_dir(state: &AppState, run_id: &str) -> PathBuf {
    state.config.data_dir.join("artifacts").join(run_id)
}

/// The host's environment fingerprint for required recipes: resolved
/// executables and versions, probed without running any recipe. Baselines
/// record it; scheduling recomputes it so evidence from another host or
/// toolchain never authorizes a writer.
pub(crate) async fn probe_fingerprint(
    state: &AppState,
    local_path: &str,
    recipes: &[ManifestCheck],
    artifact_dir: &std::path::Path,
) -> String {
    let mut parts = Vec::new();
    for recipe in recipes {
        let part = match state
            .executor
            .probe(&recipe_spec(local_path, recipe, artifact_dir))
            .await
        {
            Probe::Resolved { fingerprint, .. } => fingerprint,
            Probe::Unavailable(reason) => format!("unavailable:{}:{reason}", recipe.id),
        };
        if recipe.required {
            parts.push(part);
        }
    }
    Executor::combine_fingerprints(&parts)
}

/// Whether the checkout a baseline runs in is still the commit it started at:
/// HEAD unmoved, no tracked change outside `.luuna/` and the same repository
/// identity. `Err` names what changed; `Ok` carries untracked paths, which a
/// check's own build output and reports create and which do not change the
/// recorded commit or tree. The checkout is only read (luuna-3cad).
async fn changed_checkout(
    state: &AppState,
    job: &BaselineJob,
    root: &std::path::Path,
    head: &str,
) -> Result<Option<DirtyState>, String> {
    const RERUN: &str = "start the baseline again once nothing edits the checkout; while it has changes outside .luuna/, the baseline runs in a temporary Luuna-owned worktree instead";
    let after =
        state.git.inspect(root).await.map_err(|error| {
            format!("repository could not be re-inspected after a check: {error}")
        })?;
    // HEAD must still be where the checks started, or a descendant of it by
    // Luuna's own store commits only: the runtime commits `.luuna/` after a
    // ticket or memory write (ADR 0068), which leaves the code the checks
    // read unchanged (luuna-7ac0). Any other move while checks ran fails.
    if after.head_commit != head
        && !state
            .git
            .store_only_since(root, head, &after.head_commit)
            .await
            .unwrap_or(false)
    {
        return Err(format!(
            "HEAD moved from {head} to {} while checks ran; {RERUN}",
            after.head_commit
        ));
    }
    // `.luuna/` changes made while checks ran leave the code as it was
    // (ADR 0079).
    let code = if after.dirty.is_clean() {
        after.dirty.clone()
    } else {
        state.git.code_changes(root).await.map_err(|error| {
            format!("repository could not be re-inspected after a check: {error}")
        })?
    };
    if code.staged + code.unstaged + code.conflicted > 0 {
        return Err(format!(
            "tracked files were modified while checks ran: {} staged, {} unstaged and {} conflicted paths ({}); {RERUN}",
            code.staged,
            code.unstaged,
            code.conflicted,
            named_paths(&code)
        ));
    }
    if let Err(error) = job
        .registration
        .observation
        .identity
        .matches(&after.identity)
    {
        return Err(crate::projects::identity_changed(
            &job.manifest.manifest.id,
            &job.registration.repository_id,
            error,
        )
        .1);
    }
    Ok((code.untracked > 0).then_some(code))
}

async fn baseline_worker(state: AppState, job: BaselineJob, cancel: watch::Receiver<bool>) {
    let run_id = job.run_id.clone();
    let fail = |state: &AppState, reason: String, baseline_status: Option<BaselineStatus>| {
        let _ = state.finish(
            &run_id,
            RunState::Failed,
            json!({"reason": reason, "baseline_status": baseline_status}),
        );
    };
    // A blocked baseline that shows no usable testing setup settles with the
    // prerequisite offer in its metadata, so the refusal and the next step are
    // one record (A06).
    let fail_blocked = |state: &AppState, reason: String, baseline_id: &str| {
        let prerequisite = offer_prerequisite(state, &run_id, baseline_id);
        let _ = state.finish(
            &run_id,
            RunState::Failed,
            json!({"reason": reason, "baseline_status": BaselineStatus::Blocked, "prerequisite": prerequisite}),
        );
    };
    if *cancel.borrow() {
        let _ = state.finish(
            &job.run_id,
            state.stop_run_state(),
            json!({"reason": state.stop_reason("cancelled before startup")}),
        );
        return;
    }
    let running = (|| -> Result<(), ApiError> {
        let mut store = state.store.lock().map_err(internal)?;
        let run = store
            .get_run(&job.run_id)
            .map_err(internal)?
            .ok_or_else(not_found)?;
        store
            .transition_run(
                &job.run_id,
                run.revision,
                RunState::Running,
                "run.running",
                json!({"kind":"baseline","repository_id":job.registration.repository_id}),
            )
            .map_err(internal)?;
        Ok(())
    })();
    if running.is_err() {
        fail(&state, "cannot persist startup".into(), None);
        return;
    }

    // Fresh read-only observation: identity, exact commit and tree, dirty state.
    let root = PathBuf::from(&job.registration.local_path);
    let observation = match state.git.inspect(&root).await {
        Ok(observation) => observation,
        Err(error) => {
            fail(
                &state,
                format!("repository inspection failed: {error}"),
                None,
            );
            return;
        }
    };
    if let Err(error) = job
        .registration
        .observation
        .identity
        .matches(&observation.identity)
    {
        fail(
            &state,
            crate::projects::identity_changed(
                &job.manifest.manifest.id,
                &job.registration.repository_id,
                error,
            )
            .1,
            None,
        );
        return;
    }
    // The commit the baseline binds to: HEAD walked back past Luuna's own
    // `.luuna/` store commits (ADR 0068, 0077), never past the base the
    // manifest was confirmed at. A new plan bases on the same commit (ADR 0090
    // amendment, luuna-7ac0), so a passing baseline at the current base is
    // the one the implement gate and the approval policy look for. The code
    // the checks read is the same at both commits.
    let head = observation.head_commit.clone();
    let confirmed = job
        .manifest
        .base_commits
        .get(&job.registration.repository_id)
        .filter(|base| !base.is_empty())
        .cloned();
    let stop = match confirmed {
        Some(base) if crate::stores::is_ancestor(&state, &root, &base, &head).await => Some(base),
        // A squash-merged confirmed base stops where a new plan's walk
        // stops, so the baseline binds to that plan's base (luuna-154a).
        Some(base) => match job
            .manifest
            .manifest
            .repositories
            .iter()
            .find(|r| r.id == job.registration.repository_id)
        {
            Some(repository) => {
                crate::stores::squash_merged_base(
                    &state,
                    &root,
                    &head,
                    &repository.default_branch,
                    &base,
                )
                .await
            }
            None => None,
        },
        None => None,
    };
    let commit = crate::stores::store_base(&state, &root, &head, stop.as_deref()).await;
    let tree = match state.git.commit_tree(&root, &commit).await {
        Ok(tree) => tree,
        Err(error) => {
            fail(&state, format!("cannot resolve commit tree: {error}"), None);
            return;
        }
    };
    let identity = BaselineIdentity {
        manifest_hash: job.manifest.hash.clone(),
        repository_id: job.registration.repository_id.clone(),
        commit,
        tree,
    };
    let candidate_hash = match identity.hash() {
        Ok(hash) => hash,
        Err(error) => {
            fail(&state, format!("invalid baseline identity: {error}"), None);
            return;
        }
    };

    // A baseline binds to an exact commit; a dirty checkout is not that commit.
    // Luuna's own `.luuna/` store is not code a check reads, so its changes
    // never count (ADR 0079). The checks of a checkout with other changes run
    // in a temporary Luuna-owned worktree at HEAD instead, and the checkout
    // is never touched (ADR 0084). Refusals are decided before any probe or
    // worktree so nothing repository-controlled runs for a baseline that is
    // refused anyway.
    let code_dirty = if observation.dirty.is_clean() {
        observation.dirty.clone()
    } else {
        match state.git.code_changes(&root).await {
            Ok(dirty) => dirty,
            Err(error) => {
                fail(
                    &state,
                    format!("repository inspection failed: {error}"),
                    None,
                );
                return;
            }
        }
    };
    let mut blocked_reason = if job.execution == ExecutionProfile::Container {
        Some(
            "container execution profile is not implemented; only native execution runs".to_owned(),
        )
    } else if job.required.is_empty() {
        Some("manifest declares no required check for this repository".to_owned())
    } else {
        None
    };
    let mut worktree = None;
    if blocked_reason.is_none() && !code_dirty.is_clean() {
        let path = baseline_worktree_path(&state, &job.run_id, &job.registration.repository_id);
        match create_baseline_worktree(&state, &root, &path, &identity.commit).await {
            Ok(()) => {
                let _ = state.event(
                    &job.run_id,
                    "baseline.worktree.created",
                    json!({"repository_id": identity.repository_id, "path": path.to_string_lossy(), "commit": identity.commit}),
                );
                worktree = Some(path);
            }
            // What genuinely needs the checkout keeps the ADR 0079 refusal.
            Err(error) => {
                blocked_reason = Some(format!(
                    "{}; a temporary Luuna-owned worktree at {} could not be created for the baseline: {error}",
                    dirty_checkout_reason(&code_dirty),
                    identity.commit
                ));
            }
        }
    }
    let checks_root = worktree.clone().unwrap_or_else(|| root.clone());
    let checkout = match (&worktree, &blocked_reason) {
        (Some(_), _) => json!({
            "kind": "luuna_worktree",
            "reason": format!(
                "the checkout has {} staged, {} unstaged, {} untracked and {} conflicted paths outside .luuna/ ({}), so the checks ran in a temporary Luuna-owned worktree at {}; the checkout was not touched",
                code_dirty.staged, code_dirty.unstaged, code_dirty.untracked, code_dirty.conflicted, named_paths(&code_dirty), identity.commit
            ),
            "developer_changes": code_dirty,
        }),
        (None, Some(reason)) => {
            let mut checkout = json!({"kind": "none", "reason": reason});
            if !code_dirty.is_clean() {
                checkout["developer_changes"] = json!(code_dirty);
            }
            checkout
        }
        (None, None) => json!({
            "kind": "developer_checkout",
            "reason": "the checkout had no changes outside .luuna/, so the checks ran in it",
        }),
    };
    let mut checkout = checkout;
    if identity.commit != head {
        checkout["store_commits"] = json!({
            "head": head,
            "reason": format!(
                "HEAD {head} differs from the confirmed base {} only by commits to .luuna/, so the baseline is recorded against the base",
                identity.commit
            ),
        });
    }

    // Probe every recipe, but bind the aggregate to required checks only so
    // optional checks do not change scheduling's environment identity. It is fixed
    // before any command runs. The probes read the registered checkout even
    // when the checks run in a worktree: scheduling recomputes the fingerprint
    // there and requires it to be equal.
    let artifacts = artifact_dir(&state, &job.run_id);
    let mut parts = Vec::new();
    let probed: &[ManifestCheck] = if blocked_reason.is_none() {
        &job.recipes
    } else {
        &[]
    };
    for recipe in probed {
        let part = match state
            .executor
            .probe(&spec_for(&root, recipe, &artifacts))
            .await
        {
            Probe::Resolved { fingerprint, .. } => fingerprint,
            Probe::Unavailable(reason) => format!("unavailable:{}:{reason}", recipe.id),
        };
        if recipe.required {
            parts.push(part);
        }
    }
    let environment_fingerprint = Executor::combine_fingerprints(&parts);
    let baseline_id = uuid::Uuid::new_v4().to_string();
    let evidence = BaselineEvidence {
        id: baseline_id.clone(),
        run_id: job.run_id.clone(),
        project_id: job.project_id.clone(),
        manifest_revision: job.manifest.revision,
        identity: identity.clone(),
        environment_fingerprint: environment_fingerprint.clone(),
        status: BaselineStatus::Running,
        required_checks: job.required.clone(),
        results: Vec::new(),
        started_at: now(),
        finished_at: None,
        reason: None,
    };
    if let Err(error) = state
        .store
        .lock()
        .map_err(|_| "store poisoned".to_owned())
        .and_then(|mut store| store.start_baseline(&evidence).map_err(|e| e.to_string()))
    {
        release_baseline_worktree(&state, &job, &root, worktree.as_deref()).await;
        fail(&state, format!("cannot persist baseline: {error}"), None);
        return;
    }
    let _ = state.event(
        &job.run_id,
        "baseline.started",
        json!({
            "baseline_id": baseline_id,
            "repository_id": identity.repository_id,
            "manifest_hash": identity.manifest_hash,
            "manifest_revision": job.manifest.revision,
            "commit": identity.commit,
            "tree": identity.tree,
            "environment_fingerprint": environment_fingerprint,
            "required_checks": job.required,
            "recipes": job.recipes.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
            "checkout": checkout,
        }),
    );

    // A blocked baseline never has a worktree: every refusal is decided
    // before one is created, and a failed creation is itself the refusal.
    if let Some(reason) = blocked_reason {
        let _ = settle_baseline(&state, &baseline_id, BaselineStatus::Blocked, Some(&reason)).await;
        let _ = state.event(
            &job.run_id,
            "baseline.finished",
            json!({"baseline_id": baseline_id, "status": BaselineStatus::Blocked, "reason": reason}),
        );
        fail_blocked(&state, reason, &baseline_id);
        return;
    }

    let mut results: Vec<CheckResult> = Vec::new();
    let mut cancelled = false;
    let mut checkout_drift: Option<String> = None;
    let mut checkout_untracked: Option<DirtyState> = None;
    for recipe in run_order(&job.recipes) {
        if *cancel.borrow() {
            cancelled = true;
            break;
        }
        // A required check that fails is run again, up to the retry limit, in
        // the same checkout or worktree once it is verified unchanged. Every
        // attempt keeps its own artifacts (`<recipe>.r<n>.<stream>`) and a
        // durable `check.attempt_failed` event; the last attempt is the
        // recipe's outcome, and a fail-then-pass is reported as flaky.
        let retries = check_retries();
        let mut failed_attempts: Vec<CheckResult> = Vec::new();
        let (result, execution) = loop {
            let attempt = failed_attempts.len() as u32;
            let artifact_recipe = attempt_recipe_id(&recipe.id, attempt);
            let mut spec = spec_for(&checks_root, recipe, &artifacts);
            spec.recipe_id = artifact_recipe.clone();
            let mut command = vec![spec.executable.clone()];
            command.extend(spec.args.iter().cloned());
            let _ = state.event(
                &job.run_id,
                "check.started",
                json!({"recipe_id": recipe.id, "attempt": attempt, "command": command, "cwd": recipe.cwd, "required": recipe.required, "timeout_seconds": recipe.timeout_seconds}),
            );
            let (progress, relay) = relay_progress(&state, &job.run_id, &recipe.id, true);
            let execution = state
                .executor
                .execute(&spec, cancel.clone(), Some(progress))
                .await;
            let _ = relay.await;
            let execution = match execution {
                Ok(execution) => execution,
                Err(error) => {
                    let reason = format!("executor failure: {error}");
                    let _ = settle_baseline(
                        &state,
                        &baseline_id,
                        BaselineStatus::Failed,
                        Some(&reason),
                    )
                    .await;
                    release_baseline_worktree(&state, &job, &root, worktree.as_deref()).await;
                    fail(&state, reason, Some(BaselineStatus::Failed));
                    return;
                }
            };
            let result = CheckResult {
                schema_version: SCHEMA_VERSION.into(),
                id: uuid::Uuid::new_v4().to_string(),
                run_id: job.run_id.clone(),
                repository_id: identity.repository_id.clone(),
                recipe_id: recipe.id.clone(),
                candidate_hash: candidate_hash.clone(),
                commit: identity.commit.clone(),
                environment_fingerprint: execution.environment_fingerprint.clone(),
                command: execution.command.clone(),
                status: execution.status,
                exit_code: execution.exit_code,
                // `<recipe>[.r<n>].<stream>`, the identity the artifact route serves.
                artifact_refs: execution
                    .artifacts
                    .iter()
                    .map(|a| artifact_id(&artifact_recipe, &a.name))
                    .collect(),
                cwd: recipe.cwd.clone(),
                started_at: Some(execution.started_at.clone()),
                finished_at: Some(execution.finished_at.clone()),
                reason: execution.reason.clone(),
                artifact_hashes: artifact_hashes(&artifact_recipe, &execution),
                tests_detected: execution.tests_detected,
                truncated_artifacts: execution
                    .artifacts
                    .iter()
                    .filter(|a| a.truncated)
                    .map(|a| artifact_id(&artifact_recipe, &a.name))
                    .collect(),
            };
            let retry = result.status == CheckStatus::Failed
                && recipe.required
                && attempt < retries
                && !*cancel.borrow()
                && !state.shutting_down();
            if !retry {
                break (result, execution);
            }
            let _ = state.event(
                &job.run_id,
                "check.attempt_failed",
                json!({"baseline_id": baseline_id, "recipe_id": recipe.id, "attempt": attempt, "retries": retries, "result": result}),
            );
            failed_attempts.push(result);
            // Retry only against the exact code the failure ran on.
            let unchanged = match &worktree {
                Some(worktree) => worktree_drift(&state, &job, &root, worktree, &identity)
                    .await
                    .map_or(Ok(()), Err),
                None => changed_checkout(&state, &job, &root, &head)
                    .await
                    .map(|_| ()),
            };
            if let Err(reason) = unchanged {
                if worktree.is_none() {
                    checkout_drift = Some(reason);
                }
                break (failed_attempts.pop().expect("just pushed"), execution);
            }
        };
        if result.status == CheckStatus::Passed && !failed_attempts.is_empty() {
            let _ = state.event(
                &job.run_id,
                "baseline.check_flaky",
                json!({
                    "baseline_id": baseline_id,
                    "recipe_id": recipe.id,
                    "attempts": failed_attempts.len() + 1,
                    "exit_codes": failed_attempts.iter().chain(std::iter::once(&result)).map(|r| r.exit_code).collect::<Vec<_>>(),
                    "artifact_refs": failed_attempts.iter().chain(std::iter::once(&result)).flat_map(|r| r.artifact_refs.clone()).collect::<Vec<_>>(),
                    "reason": format!("required check `{}` failed then passed on retry: recorded as passed with a flake", recipe.id),
                }),
            );
        }
        let recorded = state
            .store
            .lock()
            .map_err(|_| "store poisoned".to_owned())
            .and_then(|mut store| {
                store
                    .record_check_result(&baseline_id, &result)
                    .map_err(|e| e.to_string())
            });
        if let Err(error) = recorded {
            let reason = format!("cannot persist check result: {error}");
            let _ =
                settle_baseline(&state, &baseline_id, BaselineStatus::Failed, Some(&reason)).await;
            release_baseline_worktree(&state, &job, &root, worktree.as_deref()).await;
            fail(&state, reason, Some(BaselineStatus::Failed));
            return;
        }
        let _ = state.event(
            &job.run_id,
            "check.finished",
            json!({
                "result": result,
                "attempts": failed_attempts.len() + 1,
                "pid": execution.pid,
                "tool_version": execution.tool_version,
                "stdout_excerpt": execution.stdout_excerpt,
                "stderr_excerpt": execution.stderr_excerpt,
                "reaped_descendants": execution.reaped_descendants,
                "artifacts": execution.artifacts.iter().map(|a| json!({"name": a.name, "sha256": a.sha256, "bytes": a.bytes, "retained_bytes": a.retained_bytes, "truncated": a.truncated})).collect::<Vec<_>>(),
            }),
        );
        if checkout_drift.is_some() {
            results.push(result);
            break;
        }
        let was_cancelled = result.status == CheckStatus::Cancelled;
        results.push(result);
        if was_cancelled {
            cancelled = true;
            break;
        }
        // A checkout baseline re-inspects the checkout after every recipe:
        // an edit or a moved HEAD while checks ran means the rest would test
        // code that is not the recorded commit, so none of them runs.
        if worktree.is_none() {
            match changed_checkout(&state, &job, &root, &head).await {
                Ok(untracked) => checkout_untracked = untracked,
                Err(reason) => {
                    checkout_drift = Some(reason);
                    break;
                }
            }
        }
    }
    let required_results: Vec<CheckResult> = results
        .iter()
        .filter(|r| job.required.contains(&r.recipe_id))
        .cloned()
        .collect();
    let mut status = if cancelled && state.shutting_down() {
        BaselineStatus::Interrupted
    } else if cancelled {
        BaselineStatus::Cancelled
    } else {
        BaselineStatus::from_results(&required_results, job.required.len())
    };
    // Checks ran against the working tree. A pass is evidence for the recorded
    // commit only if the checkout is still that commit, clean, with the same
    // identity, once every check has finished. In a worktree baseline the
    // worktree is what must still be that commit (ADR 0084).
    let mut drift = None;
    if let (BaselineStatus::Passed, Some(worktree)) = (status, &worktree) {
        drift = worktree_drift(&state, &job, &root, worktree, &identity).await;
        if drift.is_some() {
            status = BaselineStatus::Failed;
        }
    } else if checkout_drift.is_some() {
        // The checkout changed while checks ran in it: whatever the checks
        // reported, they did not test the recorded commit (luuna-3cad).
        drift = checkout_drift;
        status = BaselineStatus::Failed;
    } else if status == BaselineStatus::Passed {
        if let Some(untracked) = checkout_untracked {
            // Build caches and reports are untracked by definition and do not
            // change the recorded commit or tree; they are recorded, not judged.
            let _ = state.event(
                &job.run_id,
                "checkout.untracked",
                json!({"untracked": untracked.untracked, "paths": untracked.paths, "truncated": untracked.truncated}),
            );
        }
    }
    let drifted = drift.is_some();
    let changed = if worktree.is_some() {
        "Luuna-owned worktree"
    } else {
        "checkout"
    };
    let reason = match status {
        _ if drift.is_some() => {
            drift.map(|d| format!("{changed} changed during the baseline: {d}"))
        }
        BaselineStatus::Passed => None,
        BaselineStatus::Cancelled => {
            Some("cancelled before every required check finished".to_owned())
        }
        BaselineStatus::Interrupted => {
            Some("interrupted by runtime shutdown before every required check finished".to_owned())
        }
        _ => Some(
            required_results
                .iter()
                .filter(|r| r.status != CheckStatus::Passed)
                .map(|r| {
                    format!(
                        "{}: {:?}{}",
                        r.recipe_id,
                        r.status,
                        r.reason
                            .as_deref()
                            .map(|x| format!(" ({x})"))
                            .unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join("; "),
        ),
    };
    // The checkout's own untracked files may be what a worktree baseline
    // lacked; tidy runs the next one in the checkout itself (ADR 0079).
    let reason = match status {
        BaselineStatus::Failed | BaselineStatus::Blocked if worktree.is_some() && !drifted => {
            reason.map(|reason| format!("{reason}; {WORKTREE_NOTE}"))
        }
        _ => reason,
    };
    let finished = settle_baseline(&state, &baseline_id, status, reason.as_deref()).await;
    let _ = state.event(
        &job.run_id,
        "baseline.finished",
        json!({"baseline_id": baseline_id, "status": status, "reason": reason, "results": results.len()}),
    );
    release_baseline_worktree(&state, &job, &root, worktree.as_deref()).await;
    match (finished, status) {
        (Err(error), _) => fail(
            &state,
            format!("cannot persist baseline: {error}"),
            Some(status),
        ),
        (Ok(_), BaselineStatus::Passed) => {
            let completed = if worktree.is_some() {
                "every required check passed at the recorded commit in a temporary Luuna-owned worktree; the developer's checkout was not touched"
            } else {
                "every required check passed at the recorded commit"
            };
            let _ = state.finish(
                &job.run_id,
                RunState::Completed,
                json!({"reason":completed,"baseline_id":baseline_id,"baseline_status":status}),
            );
        }
        (Ok(_), BaselineStatus::Cancelled) => {
            let _ = state.finish(
                &job.run_id,
                RunState::Cancelled,
                json!({"reason":"abort requested; check process group reaped","baseline_id":baseline_id}),
            );
        }
        (Ok(_), BaselineStatus::Interrupted) => {
            let _ = state.finish(
                &job.run_id,
                RunState::Interrupted,
                json!({"reason":"interrupted by runtime shutdown; check process group reaped","baseline_id":baseline_id}),
            );
        }
        (Ok(_), BaselineStatus::Blocked) => fail_blocked(
            &state,
            reason.unwrap_or_else(|| "baseline did not pass".into()),
            &baseline_id,
        ),
        (Ok(_), other) => fail(
            &state,
            reason.unwrap_or_else(|| "baseline did not pass".into()),
            Some(other),
        ),
    }
}

/// Private artifact access by record identity, never by request-supplied paths.
pub async fn artifact(
    State(state): State<AppState>,
    Path(ArtifactId { id, artifact_id }): Path<ArtifactId>,
) -> Result<Response, ApiError> {
    let valid_token = |value: &str| {
        !value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
            && !value.contains("..")
    };
    let Some((recipe_id, stream)) = artifact_id.rsplit_once('.') else {
        return Err(ApiError(StatusCode::NOT_FOUND, "artifact not found".into()));
    };
    if !valid_token(&id) || !valid_token(recipe_id) || !matches!(stream, "stdout" | "stderr") {
        return Err(ApiError(StatusCode::NOT_FOUND, "artifact not found".into()));
    }
    state
        .store
        .lock()
        .map_err(internal)?
        .get_run(&id)
        .map_err(internal)?
        .ok_or_else(not_found)?;
    // The executor's file naming keeps IDs that differ only in case, and
    // Windows device names, apart on every filesystem.
    let path = luuna_executor::artifact_log_path(&artifact_dir(&state, &id), &artifact_id);
    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(_) => return Err(ApiError(StatusCode::NOT_FOUND, "artifact not found".into())),
    };
    let body = bytes
        .into_iter()
        .take(MAX_ARTIFACT_RESPONSE)
        .collect::<Vec<u8>>();
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        body,
    )
        .into_response())
}

#[cfg(all(test, target_os = "linux"))]
mod pi_orphan_tests {
    use super::reap_orphaned_checks;
    use luuna_executor::{ProcessGroup, GROUP_MARKER_VARIABLE};
    use luuna_storage::Store;
    use serde_json::json;
    use std::time::Duration;

    fn running(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| stat.rsplit(')').next()?.trim_start().chars().next())
            .is_some_and(|state| state != 'Z' && state != 'X')
    }

    /// A Pi session's tree, recorded in `pi.spawned`, is reaped on restart as
    /// a check's is: a runtime killed hard leaves Pi and its tools running.
    #[tokio::test]
    async fn restart_recovery_reaps_a_recorded_pi_tree() {
        let marker = luuna_executor::process_group_marker("pi");
        let mut command = tokio::process::Command::new("sh");
        command
            .args(["-c", "sleep 60 & wait"])
            .env(GROUP_MARKER_VARIABLE, &marker);
        // Ownership is taken over by recovery below, as after a hard kill.
        let (mut child, owner) = luuna_process::tree::spawn(&mut command).await.unwrap();
        let pid = child.id().unwrap();
        std::mem::forget(owner);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut store = Store::open(":memory:").unwrap();
        store.create_run("run", "project", json!({})).unwrap();
        store
            .append_event(
                "run",
                "pi.spawned",
                json!({"pid": pid, "process_group": ProcessGroup::capture(pid, marker, false)}),
            )
            .unwrap();
        // An older start event without a recorded tree is ignored.
        store
            .append_event("run", "review.started", json!({"pid": 1}))
            .unwrap();
        reap_orphaned_checks(&mut store).unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        assert!(!running(pid), "Pi's recorded tree is reaped");
        let events = store.events_after("run", 0).unwrap();
        let reaped = events
            .iter()
            .find(|e| e.event_type == "pi.orphans_reaped")
            .expect("the reap is recorded");
        assert_eq!(reaped.payload["started_by"], "pi.spawned");
        assert_eq!(reaped.payload["pgid"], pid);
        assert!(!events
            .iter()
            .any(|e| e.event_type == "check.orphans_reaped"));
    }
}

#[cfg(test)]
mod run_order_tests {
    use super::run_order;
    use luuna_domain::ManifestCheck;

    fn check(id: &str, exe: &str, args: &[&str]) -> ManifestCheck {
        ManifestCheck {
            id: id.into(),
            executable: exe.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            required: true,
            timeout_seconds: 600,
            capabilities: vec![],
            cwd: ".".into(),
        }
    }

    #[test]
    fn a_manifest_listing_npm_test_before_npm_install_runs_the_install_first() {
        // luuna-aa6d: a baseline in a fresh worktree has no node_modules, so a
        // test listed before its install would be blocked on a missing module.
        let recipes = [
            check("npm-test", "npm", &["test"]),
            check("lint", "npm", &["run", "lint"]),
            check("npm-install", "npm", &["install"]),
            check("pip-deps", "pip", &["install", "-r", "requirements.txt"]),
        ];
        let ids: Vec<&str> = run_order(&recipes).iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["npm-install", "pip-deps", "npm-test", "lint"]);
    }
}
