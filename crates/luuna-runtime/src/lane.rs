//! The pipeline lane (luuna-eef8): a workflow whose ticket unblocks the
//! runtime's own queue (labelled `pipeline`, or a P0 `dogfood` report) takes a
//! repository writer slot before other first implementations, even when they
//! were approved earlier and already wait for it.
//!
//! Hands-off drivers retry a busy slot every few hundred milliseconds, so the
//! first one to retry after the slot frees would win. A lane workflow is
//! noted here on every try at its first implementation, whatever refuses it
//! (a busy slot, the active-run limit); while a note is fresh, a first
//! implementation outside the lane that would write one of the same
//! repositories is refused with the same busy-slot reason, so its driver keeps
//! waiting (`workflow.queued`) instead of taking the slot. Repairs keep their
//! own priority (`writer::repairs_first`) ahead of both, and approvals the
//! runtime deferred for a full approval queue are retried lane first.
//!
//! A note ends when the workflow leaves `approved` (its implementation was
//! admitted, or it was cancelled or abandoned) or its driver ends. Notes live
//! in memory only: a restarted runtime's drivers note their lane workflows
//! again on their next try. A note the driver no longer refreshes lapses, so
//! a stopped lane workflow never holds others back.
use crate::{ApiError, AppState};
use axum::http::StatusCode;
use luuna_domain::{RunState, Ticket};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long a lane workflow's note holds others back after its last refusal.
/// Hands-off drivers refresh it every retry, far more often than this.
const HOLD: Duration = Duration::from_secs(10);

struct Waiting {
    project_id: String,
    repositories: BTreeSet<String>,
    seen: Instant,
}

type Registry = Mutex<BTreeMap<(usize, String), Waiting>>;

fn registry() -> &'static Registry {
    static WAITING: OnceLock<Registry> = OnceLock::new();
    WAITING.get_or_init(Default::default)
}

fn identity(state: &AppState) -> usize {
    std::sync::Arc::as_ptr(&state.store) as *const () as usize
}

/// Note that a lane workflow is trying to start on `repositories`.
/// Does nothing for a ticket outside the lane.
pub(crate) fn note_waiting<'a>(
    state: &AppState,
    ticket: &Ticket,
    run_id: &str,
    project_id: &str,
    repositories: impl IntoIterator<Item = &'a String>,
) {
    if !ticket.in_pipeline_lane() {
        return;
    }
    if let Ok(mut waiting) = registry().lock() {
        waiting.insert(
            (identity(state), run_id.to_owned()),
            Waiting {
                project_id: project_id.to_owned(),
                repositories: repositories.into_iter().cloned().collect(),
                seen: Instant::now(),
            },
        );
    }
}

/// Whether a workflow run's ticket is in the pipeline lane.
pub(crate) fn run_in_lane(store: &luuna_storage::Store, run: &luuna_storage::RunRecord) -> bool {
    let plan = store
        .get_plan(
            run.metadata["plan_id"].as_str().unwrap_or_default(),
            run.metadata["plan_revision"].as_u64().unwrap_or_default(),
        )
        .ok()
        .flatten();
    plan.and_then(|plan| store.get_ticket(&plan.ticket_id).ok().flatten())
        .is_some_and(|ticket| ticket.in_pipeline_lane())
}

/// The lane workflow's driver stopped: it holds nothing back.
pub(crate) fn forget(state: &AppState, run_id: &str) {
    if let Ok(mut waiting) = registry().lock() {
        waiting.remove(&(identity(state), run_id.to_owned()));
    }
}

/// Refuse a first implementation outside the lane while a lane workflow of
/// the same project waits for one of the repositories it writes. The refusal
/// names the writer slot, so a hands-off driver queues and retries.
pub(crate) fn lane_first<'a>(
    state: &AppState,
    store: &luuna_storage::Store,
    ticket: &Ticket,
    run_id: &str,
    project_id: &str,
    repositories: impl IntoIterator<Item = &'a String>,
) -> Result<(), ApiError> {
    if ticket.in_pipeline_lane() {
        return Ok(());
    }
    let owner = identity(state);
    let now = Instant::now();
    let Ok(mut waiting) = registry().lock() else {
        return Ok(());
    };
    // A note its driver stopped refreshing, or whose workflow left the
    // approved state, holds nothing back.
    waiting.retain(|(entry_owner, waiting_run), entry| {
        *entry_owner != owner
            || (now.duration_since(entry.seen) < HOLD
                && store
                    .get_run(waiting_run)
                    .ok()
                    .flatten()
                    .is_some_and(|run| run.state == RunState::Approved))
    });
    let repositories: BTreeSet<&String> = repositories.into_iter().collect();
    let ahead = holding(&waiting, owner, project_id, run_id, &repositories);
    match ahead {
        Some((lane_run, repository)) => Err(ApiError(
            StatusCode::CONFLICT,
            refusal(lane_run, repository),
        )),
        None => Ok(()),
    }
}

fn refusal(lane_run: &str, repository: &str) -> String {
    format!(
        "pipeline workflow {lane_run} waits for repository {repository}; pipeline-lane tickets implement first (luuna-eef8), so this one waits; one writer per repository"
    )
}

/// The first fresh lane note that holds back `run_id`, with the repository
/// they share.
fn holding<'w>(
    waiting: &'w BTreeMap<(usize, String), Waiting>,
    owner: usize,
    project_id: &str,
    run_id: &str,
    repositories: &BTreeSet<&String>,
) -> Option<(&'w str, &'w str)> {
    waiting
        .iter()
        .filter(|((entry_owner, lane_run), entry)| {
            *entry_owner == owner && entry.project_id == project_id && lane_run != run_id
        })
        .find_map(|((_, lane_run), entry)| {
            entry
                .repositories
                .iter()
                .find(|repository| repositories.contains(repository))
                .map(|repository| (lane_run.as_str(), repository.as_str()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(project: &str, repositories: &[&str]) -> Waiting {
        Waiting {
            project_id: project.into(),
            repositories: repositories.iter().map(|r| r.to_string()).collect(),
            seen: Instant::now(),
        }
    }

    #[test]
    fn a_lane_note_holds_back_only_its_project_and_repositories() {
        let mut waiting = BTreeMap::new();
        waiting.insert((1, "lane".to_owned()), entry("p", &["app", "lib"]));
        let app = "app".to_owned();
        let docs = "docs".to_owned();
        fn only<'a>(repos: &[&'a String]) -> BTreeSet<&'a String> {
            repos.iter().copied().collect()
        }
        assert_eq!(
            holding(&waiting, 1, "p", "feature", &only(&[&app])),
            Some(("lane", "app"))
        );
        // Another repository, another project or another runtime: not held.
        assert_eq!(holding(&waiting, 1, "p", "feature", &only(&[&docs])), None);
        assert_eq!(holding(&waiting, 1, "q", "feature", &only(&[&app])), None);
        assert_eq!(holding(&waiting, 2, "p", "feature", &only(&[&app])), None);
        // A lane workflow never holds itself back.
        assert_eq!(holding(&waiting, 1, "p", "lane", &only(&[&app])), None);
    }

    #[test]
    fn the_refusal_reads_as_a_busy_writer_slot() {
        // The hands-off driver waits only on busy-slot refusals.
        assert!(crate::writer::autopilot::busy(
            StatusCode::CONFLICT,
            &refusal("run-1", "app")
        ));
    }
}
