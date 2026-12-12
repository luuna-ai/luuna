//! Worktree reclamation and the free-disk guard (ADR 0109, luuna-109a).
//!
//! A writer attempt's Luuna-owned worktree (`worktrees/<run>/<attempt>/<repository>`)
//! holds a full checkout and, once checks ran, their build output (a Rust
//! `target/` of 7 to 10 GB). ADR 0008 preserved every one of them forever,
//! and an unattended steward filled the owner's disk (518 GB in 73
//! worktrees). A worktree is now removed once its run can never use it again:
//!
//! - the run is `cancelled` or `completed`, whose states have no way out;
//! - the run is `reviewed` and its current candidate's publication opened
//!   every pull request (`pr_open`, complete, not superseded) for a
//!   single-repository candidate, or was `integrated` for any candidate: a CI
//!   repair starts in a fresh worktree from the candidate commit, and a
//!   complete publication is never reconciled again;
//! - the run is `paused` or `testing_blocked` on a superseded binding (a
//!   newer plan revision, a changed ticket or manifest), which the steward
//!   already abandons and dismisses: such a run can only be planned again.
//!
//! Before a worktree goes, each candidate commit it held is kept reachable
//! under `refs/luuna/candidates/<run>/<lease>` in the developer's repository,
//! so the diff, the pull request and a later repair still find it. Failed and
//! interrupted runs keep their worktrees: re-validation and resumption need
//! them. Every removal records `worktree.removed` (or
//! `worktree.cleanup_failed`) on the run.
//!
//! The free-disk guard refuses to start a writer, and pauses the steward with
//! a reason, while the disk holding the data directory has less free space
//! than `LUUNA_MIN_FREE_DISK_MB` (default 20 GiB; `0` turns it off).
use crate::{recover, ApiError, AppState};
use axum::http::StatusCode;
use luuna_domain::{LeaseState, PublicationState, RunState};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// The setting that names the free-space threshold, in MiB.
pub(crate) const MIN_FREE_DISK_ENV: &str = "LUUNA_MIN_FREE_DISK_MB";
/// One Rust candidate worktree with its build output is 7 to 10 GB; the
/// default leaves room for two before the disk is full.
const DEFAULT_MIN_FREE_MB: u64 = 20 * 1024;
const MIB: u64 = 1024 * 1024;

/// The free-space threshold in bytes; `0` turns the guard off.
pub(crate) fn min_free_bytes() -> u64 {
    threshold_from(std::env::var(MIN_FREE_DISK_ENV).ok().as_deref())
}

fn threshold_from(value: Option<&str>) -> u64 {
    value
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_MIN_FREE_MB)
        .saturating_mul(MIB)
}

/// A disk below the threshold: what is free and what is required, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LowDisk {
    pub available: u64,
    pub threshold: u64,
}

impl LowDisk {
    pub(crate) fn reason(&self) -> String {
        format!(
            "only {} free on the disk that holds Luuna's data directory, below the {} that {MIN_FREE_DISK_ENV} requires; Luuna removes the worktrees of finished, published and superseded workflows itself, so free space elsewhere (or lower {MIN_FREE_DISK_ENV}), then start the work again",
            human(self.available),
            human(self.threshold)
        )
    }
}

fn human(bytes: u64) -> String {
    const GIB: f64 = (1024 * 1024 * 1024) as f64;
    format!("{:.1} GiB", bytes as f64 / GIB)
}

fn judge(available: u64, threshold: u64) -> Option<LowDisk> {
    (threshold > 0 && available < threshold).then_some(LowDisk {
        available,
        threshold,
    })
}

/// The data directory's disk when it is below the threshold. A free-space
/// reading that fails is not proof of a full disk: the guard then allows.
pub(crate) fn low_disk(data_dir: &Path) -> Option<LowDisk> {
    let threshold = min_free_bytes();
    if threshold == 0 {
        return None;
    }
    let available = fs2::available_space(data_dir).ok()?;
    judge(available, threshold)
}

/// Refuse new writer work while the disk is below the threshold.
pub(crate) fn require_free_disk(state: &AppState) -> Result<(), ApiError> {
    match low_disk(&state.config.data_dir) {
        Some(low) => Err(ApiError(
            StatusCode::INSUFFICIENT_STORAGE,
            format!(
                "not enough free disk space to start a writer: {}",
                low.reason()
            ),
        )),
        None => Ok(()),
    }
}

/// Why a run's worktrees may be removed now, or `None` while it may still
/// need them.
fn reclaimable(state: &AppState, run: &luuna_storage::RunRecord) -> Option<String> {
    match run.state {
        RunState::Cancelled => Some("the workflow was cancelled".into()),
        RunState::Completed => Some("the workflow completed".into()),
        RunState::Reviewed => {
            let store = state.store.lock().ok()?;
            let publication = store.latest_publication(&run.id).ok()??;
            let current = store.current_candidate(&run.id).ok()??;
            if publication.candidate_hash != current.candidate.hash
                || publication.superseded_by_repair
                || !publication.complete()
            {
                return None;
            }
            match publication.publication_state {
                PublicationState::Integrated => {
                    Some("every pull request of the workflow was merged".into())
                }
                PublicationState::PrOpen if current.candidate.repository_commits.len() == 1 => {
                    Some(
                        "the workflow opened its pull request; the candidate commit is kept".into(),
                    )
                }
                _ => None,
            }
        }
        RunState::Paused | RunState::TestingBlocked => crate::steward::stale_reason(state, run)
            .map(|(_, reason)| {
                format!("the workflow was superseded and can only be planned again ({reason})")
            }),
        _ => None,
    }
}

/// Runs whose reclamation is in progress, so two sweeps never race on one.
fn in_flight() -> &'static Mutex<HashSet<String>> {
    static IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()))
}

struct Claim(String);

impl Claim {
    fn take(run_id: &str) -> Option<Self> {
        recover(in_flight())
            .insert(run_id.to_owned())
            .then(|| Self(run_id.to_owned()))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        recover(in_flight()).remove(&self.0);
    }
}

/// A reference name part made of what Git allows in a plain name.
fn ref_part(value: &str) -> String {
    let part: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if part.is_empty() {
        "x".into()
    } else {
        part
    }
}

/// Remove the worktrees of one run when it can no longer use them. Returns
/// how many worktrees were removed. Nothing here fails the caller: what
/// cannot be removed is recorded and left for the next sweep.
pub(crate) async fn reclaim_run(state: &AppState, run_id: &str) -> usize {
    let Some(_claim) = Claim::take(run_id) else {
        return 0;
    };
    if recover(&state.active).contains_key(run_id) {
        return 0;
    }
    let run = match state.store.lock() {
        Ok(store) => match store.get_run(run_id) {
            Ok(Some(run)) => run,
            _ => return 0,
        },
        Err(_) => return 0,
    };
    let Some(reason) = reclaimable(state, &run) else {
        return 0;
    };
    let (leases, roots) = {
        let Ok(store) = state.store.lock() else {
            return 0;
        };
        let Ok(leases) = store.worktree_leases(run_id) else {
            return 0;
        };
        let roots: BTreeMap<String, PathBuf> = store
            .repositories(&run.project_id)
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.repository_id, PathBuf::from(r.local_path)))
            .collect();
        (leases, roots)
    };
    // A lease still active belongs to a writer that is (or was, before a
    // restart's recovery) running: never take its files.
    if leases.iter().any(|lease| lease.state == LeaseState::Active) {
        return 0;
    }
    let run_dir = state.config.data_dir.join("worktrees").join(run_id);
    let mut removed = 0;
    for lease in &leases {
        let path = PathBuf::from(&lease.path);
        if !path.starts_with(&run_dir) || std::fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let Some(root) = roots.get(&lease.repository_id) else {
            continue;
        };
        let mut pinned = None;
        if let Some(commit) = &lease.candidate_commit {
            let reference = format!(
                "refs/luuna/candidates/{}/{}",
                ref_part(run_id),
                ref_part(&lease.id)
            );
            if let Err(error) = state.git.pin_commit(root, &reference, commit).await {
                let _ = state.event(
                    run_id,
                    "worktree.cleanup_failed",
                    json!({"lease_id": lease.id, "repository_id": lease.repository_id, "path": lease.path, "reason": format!("the candidate commit could not be kept under {reference} ({error}); the worktree stays")}),
                );
                continue;
            }
            pinned = Some(reference);
        }
        let outcome = match state.git.remove_worktree(root, &path).await {
            Ok(()) => crate::baselines::remove_owned_worktree(&path),
            Err(git) => crate::baselines::remove_owned_worktree(&path)
                .map_err(|error| format!("{git}; {error}")),
        };
        match outcome {
            Ok(()) => {
                removed += 1;
                let _ = state.event(
                    run_id,
                    "worktree.removed",
                    json!({"lease_id": lease.id, "repository_id": lease.repository_id, "path": lease.path, "candidate_ref": pinned, "reason": reason}),
                );
            }
            Err(error) => {
                let _ = state.event(
                    run_id,
                    "worktree.cleanup_failed",
                    json!({"lease_id": lease.id, "repository_id": lease.repository_id, "path": lease.path, "reason": error}),
                );
            }
        }
        if let Some(attempt_dir) = path.parent() {
            let _ = std::fs::remove_dir(attempt_dir);
        }
    }
    let _ = std::fs::remove_dir(&run_dir);
    removed
}

/// Reclaim every run under the worktree folder that no longer needs its
/// worktrees, limited to one project when `project` is given.
pub(crate) async fn sweep(state: &AppState, project: Option<&str>) -> usize {
    let folder = state.config.data_dir.join("worktrees");
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return 0;
    };
    let names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    let mut removed = 0;
    for name in names {
        if state.shutting_down() {
            break;
        }
        let belongs = match state.store.lock() {
            Ok(store) => match store.get_run(&name) {
                Ok(Some(run)) => project.is_none_or(|project| run.project_id == project),
                _ => false,
            },
            Err(_) => false,
        };
        if belongs {
            removed += reclaim_run(state, &name).await;
        }
    }
    removed
}

/// Run `work` in the background with the runtime's ownership borrowed the
/// way the steward borrows it: once the runtime is gone or shutting down,
/// nothing is removed.
fn in_background<F, Fut>(state: &AppState, work: F)
where
    F: FnOnce(AppState) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let Some(owner) = state._owner_lock.as_ref() else {
        return;
    };
    let ownership = Arc::downgrade(owner);
    let mut idle = state.clone();
    idle._owner_lock = None;
    tokio::spawn(async move {
        let Some(owner) = ownership.upgrade() else {
            return;
        };
        let mut state = idle;
        state._owner_lock = Some(owner);
        if state.shutting_down() {
            return;
        }
        work(state).await;
    });
}

/// After a run's worker settled (or an idle run was cancelled): reclaim it,
/// and any other run of its project that became reclaimable meanwhile.
pub(crate) fn after_settle(state: &AppState, run_id: &str) {
    let run_id = run_id.to_owned();
    in_background(state, move |state| async move {
        let project = state
            .store
            .lock()
            .ok()
            .and_then(|store| store.get_run(&run_id).ok().flatten())
            .map(|run| run.project_id);
        match project {
            Some(project) => {
                sweep(&state, Some(&project)).await;
            }
            None => {
                reclaim_run(&state, &run_id).await;
            }
        }
    });
}

/// Startup: reclaim what earlier runtimes left behind.
pub(crate) fn sweep_on_start(state: &AppState) {
    in_background(state, |state| async move {
        let removed = sweep(&state, None).await;
        if removed > 0 {
            eprintln!("luuna-runtime: removed {removed} worktree(s) of finished, published or superseded workflows");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_threshold_defaults_to_twenty_gib_and_zero_turns_it_off() {
        assert_eq!(threshold_from(None), 20 * 1024 * MIB);
        assert_eq!(threshold_from(Some("not a number")), 20 * 1024 * MIB);
        assert_eq!(threshold_from(Some(" 512 ")), 512 * MIB);
        assert_eq!(threshold_from(Some("0")), 0);
        assert_eq!(judge(1, 0), None);
    }

    #[test]
    fn a_disk_below_the_threshold_says_what_is_free_and_what_is_needed() {
        assert_eq!(judge(10 * MIB, 10 * MIB), None);
        let low = judge(1024 * MIB, 20 * 1024 * MIB).unwrap();
        let reason = low.reason();
        assert!(reason.contains("only 1.0 GiB free"), "{reason}");
        assert!(reason.contains("below the 20.0 GiB"), "{reason}");
        assert!(reason.contains(MIN_FREE_DISK_ENV), "{reason}");
    }

    #[test]
    fn reference_parts_keep_only_plain_name_characters() {
        assert_eq!(ref_part("run-1a2b"), "run-1a2b");
        assert_eq!(ref_part("lease-9f/../x"), "lease-9f----x");
        assert_eq!(ref_part(""), "x");
    }
}
