//! The per-project steward of ADR 0106 (points 2 and 3): one runtime task per
//! project whose autonomy setting is enabled at level `run` (or `propose`,
//! which scouts and plans only), not paused. Each tick it adopts matching
//! open Missions issues, scouts tickets with no current plan, offers settled
//! plans to the standing approval policy with hands-off, starts a baseline
//! when waiting plans need one, nudges paused repairs and stuck validations,
//! and records every decision as a durable `autonomy.*` project event with a
//! reason.
//!
//! It calls only the ordinary handlers (`scout_session::start`,
//! `approval_policy::try_approve_with`, `baselines::start_baseline`,
//! `writer::update_ticket`, `writer::repair`, `candidates::validate`,
//! `missions::adopt_issues`), so every gate applies unchanged. It never
//! merges, and never writes the policy, the autonomy setting or the manifest;
//! the one setting change it makes is the safety pause of point 3
//! (the ordinary pause handler, which records `autonomy.paused`).
//!
//! What it remembers across restarts is read back from its own project
//! events: cycles per ticket, consecutive failures, tickets it handed to a
//! person, and the scouting run and workflow each ticket is waiting on.
use crate::{ApiError, AppState};
use axum::{
    extract::{Path, State},
    Json,
};
use luuna_domain::{AutonomyLevel, RunState, Ticket};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::Notify;

/// The label that hands a ticket to a person; the steward never picks it up.
pub(crate) const NEEDS_HUMAN: &str = "needs-human";
/// Who the steward's safety pause names.
const STEWARD: &str = "luuna steward";
const DEFAULT_TICK: Duration = Duration::from_secs(20);
/// Policy rules that a later tick can satisfy without a person.
const RECHECKABLE: [&str; 1] = ["baseline"];

fn tick() -> Duration {
    std::env::var("LUUNA_STEWARD_TICK_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_TICK)
}

type Key = (usize, String);

fn stewards() -> &'static Mutex<BTreeMap<Key, Arc<Notify>>> {
    static STEWARDS: OnceLock<Mutex<BTreeMap<Key, Arc<Notify>>>> = OnceLock::new();
    STEWARDS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn identity(state: &AppState) -> usize {
    Arc::as_ptr(&state.store) as *const () as usize
}

/// What the steward may do for a project now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Level {
    /// Scout and plan, approve with hands-off, nudge.
    Run,
    /// Scout and plan only.
    Propose,
}

struct Setting {
    level: Level,
    pick_up: Vec<String>,
    max_concurrent: usize,
    max_approved_unstarted: usize,
    max_new_per_day: usize,
    max_cycles_per_ticket: usize,
    failure_pause_threshold: usize,
}

/// The setting the steward acts on, or `None` when it must not act.
fn setting(state: &AppState, project: &str) -> Option<Setting> {
    let current = crate::autonomy::current(state, project)?;
    if !current.enabled || current.paused {
        return None;
    }
    let level = match current.level {
        AutonomyLevel::Run => Level::Run,
        AutonomyLevel::Propose => Level::Propose,
        AutonomyLevel::Ask | AutonomyLevel::Off => return None,
    };
    Some(Setting {
        level,
        pick_up: current.pick_up,
        max_concurrent: (current.max_concurrent as usize).max(1),
        max_approved_unstarted: current.max_approved_unstarted as usize,
        max_new_per_day: current.max_new_per_day as usize,
        max_cycles_per_ticket: (current.max_cycles_per_ticket as usize).max(1),
        failure_pause_threshold: (current.failure_pause_threshold as usize).max(1),
    })
}

/// Start a steward for every registered project whose setting lets it act.
/// Called once per opened runtime; a no-op outside a Tokio runtime.
pub(crate) fn resume_on_start(state: &AppState) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let projects = match state.store.lock() {
        Ok(store) => store.projects().unwrap_or_default(),
        Err(_) => return,
    };
    for project in projects {
        ensure(state, &project.id);
    }
}

/// Start the project's steward when its setting lets it act, and wake a
/// running one so a changed setting (a pause, above all) applies at once.
/// Called after every autonomy setting write, pause and resume.
pub(crate) fn ensure(state: &AppState, project: &str) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let key = (identity(state), project.to_owned());
    let notify = {
        let Ok(mut map) = stewards().lock() else {
            return;
        };
        if let Some(notify) = map.get(&key) {
            notify.notify_one();
            return;
        }
        if setting(state, project).is_none() {
            return;
        }
        let notify = Arc::new(Notify::new());
        map.insert(key.clone(), notify.clone());
        notify
    };
    let Some(owner) = state._owner_lock.as_ref() else {
        if let Ok(mut map) = stewards().lock() {
            map.remove(&key);
        }
        return;
    };
    // Like the deferred-approval timer, an idle steward does not keep the
    // runtime's data directory owned; each tick borrows the owner.
    let ownership = Arc::downgrade(owner);
    let mut idle = state.clone();
    idle._owner_lock = None;
    let project = project.to_owned();
    tokio::spawn(async move {
        record(
            &idle,
            &project,
            "autonomy.steward_started",
            json!({"reason": "the autonomy setting is enabled and not paused"}),
        );
        let mut memory = Memory::default();
        loop {
            let Some(owner) = ownership.upgrade() else {
                break;
            };
            let mut state = idle.clone();
            state._owner_lock = Some(owner);
            if state.shutting_down() {
                break;
            }
            let Some(setting) = setting(&state, &project) else {
                record(
                    &state,
                    &project,
                    "autonomy.steward_stopped",
                    json!({"reason": "the autonomy setting is disabled, paused or below level propose"}),
                );
                break;
            };
            run_tick(&state, &project, &setting, &mut memory).await;
            drop(state);
            tokio::select! {
                _ = tokio::time::sleep(tick()) => {}
                _ = notify.notified() => {}
            }
        }
        if let Ok(mut map) = stewards().lock() {
            map.remove(&key);
        }
    });
}

/// Within-process memory that need not survive a restart.
#[derive(Default)]
struct Memory {
    /// Baseline runs started, by repository and commit, so one starts per
    /// current base and a failing baseline is not restarted every tick.
    baselines: HashMap<(String, String), String>,
    /// The last refusal recorded per repository and commit: a refused start
    /// is retried every tick but recorded once per reason.
    refused: HashMap<(String, String), String>,
    /// Runs seen stuck at `run.validating` on the previous tick.
    validating: HashSet<String>,
}

/// One ticket's steward state, folded from its `autonomy.*` events.
#[derive(Default, Clone, Debug)]
struct Track {
    cycles: usize,
    /// Scouting runs started, interrupted ones included: the idempotency key.
    attempts: usize,
    scouting: Option<String>,
    /// Plan revision waiting on the policy (deferred or baseline).
    waiting_plan: Option<(String, u64)>,
    workflow: Option<String>,
    needs_human: bool,
    published: bool,
    /// The parts scouting broke this ticket down into, in order (luuna-e286):
    /// the ticket waits while any is open.
    children: Vec<String>,
    /// The part planned before this one: this part waits until it is closed.
    after: Option<String>,
    /// A breakdown event names this ticket as a part. A `breakdown-part`
    /// ticket no event names yet is not picked, so a part filed a moment
    /// before its breakdown is recorded never runs out of order.
    registered: bool,
}

/// Whether a ticket's breakdown lets the steward scout it now (luuna-e286).
#[derive(Debug, PartialEq, Eq)]
enum Hold {
    Free,
    /// An earlier part, or one of the ticket's own parts, is still open.
    Waiting,
    /// Every part is closed: a person decides whether anything is left.
    PartsDone,
}

/// `done` says whether a ticket is closed, or gone from the project.
fn hold(track: &Track, done: impl Fn(&str) -> bool) -> Hold {
    if track.after.as_deref().is_some_and(|earlier| !done(earlier)) {
        return Hold::Waiting;
    }
    if track.children.is_empty() {
        Hold::Free
    } else if track.children.iter().all(|child| done(child)) {
        Hold::PartsDone
    } else {
        Hold::Waiting
    }
}

struct Ledger {
    tracks: BTreeMap<String, Track>,
    adopted_last_day: usize,
    consecutive_failures: usize,
}

/// The steward's record that a ticket's workflow stopped because the default
/// branch changed the paths its plan writes: the ticket is scouted again, and
/// unlike `autonomy.cycle_failed` it does not count toward pausing the project.
const REPLAN_EVENT: &str = "autonomy.replan";

/// A person's record that a `needs-human` ticket goes back to the steward
/// (luuna-2529). The ticket's cycles and needs-human state are rebuilt from
/// events, so removing the label alone changes nothing; this event does.
const RETURNED_EVENT: &str = "autonomy.returned";

/// Scouting's record that it broke a ticket down into ordered child tickets
/// instead of one plan (luuna-e286). Scouting writes it whoever started the
/// run, a person's `lu scout` included, and the ledger folds it like the
/// steward's own records. Not a failed cycle.
const BROKEN_DOWN_EVENT: &str = "scouting.broken_down";

fn ledger(state: &AppState, project: &str) -> Ledger {
    let events = state
        .store
        .lock()
        .ok()
        .and_then(|s| s.project_events_after(project, 0).ok())
        .unwrap_or_default();
    fold(&events, chrono::Utc::now() - chrono::Duration::hours(24))
}

fn fold(events: &[luuna_domain::EventEnvelope], day_ago: chrono::DateTime<chrono::Utc>) -> Ledger {
    let mut tracks: BTreeMap<String, Track> = BTreeMap::new();
    let mut adopted_last_day = 0;
    let mut consecutive_failures = 0;
    for event in events {
        let kind = event.event_type.as_str();
        let p = &event.payload;
        if kind == BROKEN_DOWN_EVENT {
            let Some(ticket) = p["ticket_id"].as_str() else {
                continue;
            };
            let children: Vec<String> = p["children"]
                .as_array()
                .map(|c| {
                    c.iter()
                        .filter_map(|c| c.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let mut earlier: Option<String> = None;
            for child in &children {
                let part = tracks.entry(child.clone()).or_default();
                part.after = earlier.replace(child.clone());
                part.registered = true;
            }
            let track = tracks.entry(ticket.to_owned()).or_default();
            if track.scouting.as_deref() == p["scouting_id"].as_str() {
                track.scouting = None;
            }
            track.waiting_plan = None;
            track.workflow = None;
            track.children = children;
            continue;
        }
        if !kind.starts_with("autonomy.") {
            continue;
        }
        match kind {
            "autonomy.adopted" => {
                if chrono::DateTime::parse_from_rfc3339(&event.timestamp)
                    .is_ok_and(|at| at >= day_ago)
                {
                    adopted_last_day += 1;
                }
            }
            "autonomy.resumed" => consecutive_failures = 0,
            _ => {}
        }
        let Some(ticket) = p["ticket"].as_str() else {
            continue;
        };
        let track = tracks.entry(ticket.to_owned()).or_default();
        match kind {
            "autonomy.scouting_started" => {
                track.cycles += 1;
                track.attempts += 1;
                track.scouting = p["scouting"].as_str().map(str::to_owned);
                track.waiting_plan = None;
                track.workflow = None;
                track.published = false;
            }
            "autonomy.plan_waiting" => {
                track.scouting = None;
                track.waiting_plan = p["plan"]
                    .as_str()
                    .zip(p["plan_revision"].as_u64())
                    .map(|(id, rev)| (id.to_owned(), rev));
            }
            "autonomy.approved" => {
                track.scouting = None;
                track.waiting_plan = None;
                track.workflow = p["run"].as_str().map(str::to_owned);
            }
            "autonomy.published" => {
                track.workflow = None;
                track.published = true;
                consecutive_failures = 0;
            }
            "autonomy.workflow_abandoned" => {
                if track.workflow.as_deref() == p["run"].as_str() {
                    track.workflow = None;
                }
            }
            "autonomy.cycle_failed" => {
                track.scouting = None;
                track.waiting_plan = None;
                track.workflow = None;
                // A cycle the runtime's own infrastructure failed (a worktree
                // it could not create) is not the ticket's cycle (luuna-2529).
                // It still counts toward pausing the project, so a broken
                // disk stops the steward instead of retrying every tick.
                if p["infrastructure"].as_bool() == Some(true) {
                    track.cycles = track.cycles.saturating_sub(1);
                }
                consecutive_failures += 1;
            }
            REPLAN_EVENT => {
                track.scouting = None;
                track.waiting_plan = None;
                track.workflow = None;
            }
            "autonomy.scouting_interrupted" => {
                track.cycles = track.cycles.saturating_sub(1);
                track.scouting = None;
            }
            "autonomy.needs_human" => {
                track.scouting = None;
                track.waiting_plan = None;
                track.needs_human = true;
            }
            RETURNED_EVENT => {
                // A person handed the ticket back (luuna-2529): the steward
                // takes it up again with a fresh cycle budget.
                track.cycles = 0;
                track.needs_human = false;
                track.scouting = None;
                track.waiting_plan = None;
                // Its parts no longer hold it: the person asked for it again.
                track.children.clear();
            }
            _ => {}
        }
    }
    Ledger {
        tracks,
        adopted_last_day,
        consecutive_failures,
    }
}

fn record(state: &AppState, project: &str, kind: &str, payload: Value) {
    if let Ok(mut store) = state.store.lock() {
        if let Err(error) = store.record_project_event(project, kind, payload) {
            eprintln!("luuna-runtime: steward could not record {kind} for {project}: {error}");
        }
    }
}

fn picked(pick_up: &[String], labels: &[&str]) -> bool {
    if labels.contains(&NEEDS_HUMAN) {
        return false;
    }
    pick_up
        .iter()
        .any(|want| want == "all" || labels.contains(&want.as_str()))
}

async fn run_tick(state: &AppState, project: &str, setting: &Setting, memory: &mut Memory) {
    // Finished, published and superseded workflows give their worktrees back
    // first; a disk still below the threshold then stops the steward with a
    // reason instead of filling it (ADR 0109).
    crate::reclaim::sweep(state, Some(project)).await;
    if let Some(low) = crate::reclaim::low_disk(&state.config.data_dir) {
        pause_for_disk(state, project, low).await;
        return;
    }
    let mut ledger = ledger(state, project);
    if ledger.consecutive_failures >= setting.failure_pause_threshold {
        pause(state, project, &ledger).await;
        return;
    }
    adopt(state, project, setting, &ledger).await;
    if setting.level == Level::Run {
        nudge(state, project, memory).await;
    }
    ledger = self::ledger(state, project);
    follow(state, project, setting, &mut ledger, memory).await;
    start_new(state, project, setting, &ledger).await;
}

/// The kill switch of ADR 0106 point 3. The store records `autonomy.paused`
/// with the reason; a person's resume (`autonomy.resumed`) resets the count.
async fn pause(state: &AppState, project: &str, ledger: &Ledger) {
    let reason = format!(
        "{} failed cycles in a row; the steward paused the project until a person resumes it",
        ledger.consecutive_failures
    );
    let request = crate::autonomy::PauseAutonomy {
        by: STEWARD.into(),
        reason: Some(reason),
    };
    if let Err(ApiError(_, error)) = crate::autonomy::pause_autonomy(
        State(state.clone()),
        Path(project.to_owned()),
        Json(request),
    )
    .await
    {
        eprintln!("luuna-runtime: steward could not pause {project}: {error}");
    }
}

/// The free-disk guard of ADR 0109: the steward records why and pauses the
/// project, like the kill switch, until a person frees space and resumes it.
async fn pause_for_disk(state: &AppState, project: &str, low: crate::reclaim::LowDisk) {
    let reason = format!(
        "the steward paused the project until a person resumes it: {}",
        low.reason()
    );
    record(
        state,
        project,
        "autonomy.disk_low",
        json!({"available_bytes": low.available, "threshold_bytes": low.threshold, "reason": reason}),
    );
    let request = crate::autonomy::PauseAutonomy {
        by: STEWARD.into(),
        reason: Some(reason),
    };
    if let Err(ApiError(_, error)) = crate::autonomy::pause_autonomy(
        State(state.clone()),
        Path(project.to_owned()),
        Json(request),
    )
    .await
    {
        eprintln!("luuna-runtime: steward could not pause {project}: {error}");
    }
}

/// Adopt open Missions issues that `pick_up` names, within `max_new_per_day`.
async fn adopt(state: &AppState, project: &str, setting: &Setting, ledger: &Ledger) {
    if !crate::integrations::enabled(state, project).unwrap_or(false) {
        return;
    }
    let mut budget = setting
        .max_new_per_day
        .saturating_sub(ledger.adopted_last_day);
    if budget == 0 {
        return;
    }
    let issues = {
        let _components = state.component_locks.lock().await;
        match crate::missions::query_issues(state, project, vec!["list".into()]).await {
            Ok(issues) => issues,
            Err(ApiError(_, error)) => {
                eprintln!("luuna-runtime: steward could not list issues of {project}: {error}");
                return;
            }
        }
    };
    for issue in issues {
        if budget == 0 {
            break;
        }
        let Some(issue_id) = issue["id"].as_str() else {
            continue;
        };
        if !matches!(issue["status"].as_str(), Some("open") | None)
            || issue["type"].as_str() == Some("epic")
        {
            continue;
        }
        let labels = crate::missions::source_labels(&issue);
        if !picked(&setting.pick_up, &labels) {
            continue;
        }
        match crate::missions::issue_is_bound(state, project, &issue) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(ApiError(_, error)) => {
                eprintln!("luuna-runtime: steward could not check issue ownership: {error}");
                return;
            }
        }
        let ticket_id = crate::missions::adopted_ticket_id(project, issue_id);
        let request: crate::missions::AdoptIssues =
            match serde_json::from_value(json!({"issue_id": issue_id})) {
                Ok(request) => request,
                Err(_) => return,
            };
        match crate::missions::adopt_issues(
            State(state.clone()),
            Path(project.to_owned()),
            Json(request),
        )
        .await
        {
            Ok(_) => {
                budget -= 1;
                record(
                    state,
                    project,
                    "autonomy.adopted",
                    json!({"ticket": ticket_id, "issue": issue_id,
                        "reason": format!("open issue matches pick_up {:?}", setting.pick_up)}),
                );
            }
            Err(ApiError(_, error)) => record(
                state,
                project,
                "autonomy.adopt_refused",
                json!({"issue": issue_id, "reason": error}),
            ),
        }
    }
}

/// Open tickets the steward may work on, the pipeline lane first (luuna-eef8),
/// then priority.
fn candidates(state: &AppState, project: &str, setting: &Setting) -> Vec<Ticket> {
    let mut tickets: Vec<Ticket> = state
        .store
        .lock()
        .ok()
        .and_then(|s| s.tickets(project).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|t| {
            t.status.is_open()
                // Epics and no-code tickets wait for a person (ADR 0109).
                && t.category().needs_code()
                && picked(
                    &setting.pick_up,
                    &t.labels.iter().map(String::as_str).collect::<Vec<_>>(),
                )
        })
        .collect();
    tickets.sort_by_key(|t| (!t.in_pipeline_lane(), t.priority, t.title.clone()));
    tickets
}

/// The workflow run a plan revision opened.
fn plan_run(state: &AppState, plan_id: &str, revision: u64) -> Option<luuna_storage::RunRecord> {
    let store = state.store.lock().ok()?;
    store.runs().ok()?.into_iter().rev().find(|run| {
        run.metadata["kind"] == "workflow"
            && run.metadata["plan_id"] == plan_id
            && run.metadata["plan_revision"].as_u64() == Some(revision)
    })
}

fn run_events(state: &AppState, run_id: &str) -> Vec<String> {
    full_events(state, run_id)
        .into_iter()
        .map(|e| e.event_type)
        .collect()
}

fn full_events(state: &AppState, run_id: &str) -> Vec<luuna_domain::EventEnvelope> {
    state
        .store
        .lock()
        .ok()
        .and_then(|s| s.events_after(run_id, 0).ok())
        .unwrap_or_default()
}

/// Why a workflow stopped, from its last stop or failure event.
fn stop_reason(state: &AppState, run_id: &str) -> String {
    full_events(state, run_id)
        .into_iter()
        .rev()
        .find(|e| {
            matches!(
                e.event_type.as_str(),
                "workflow.hands_off_stopped" | "publication.failed"
            )
        })
        .and_then(|e| {
            e.payload["reason"]
                .as_str()
                .or(e.payload["error"].as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "no reason recorded".into())
}

/// Settle what each tracked ticket is waiting on.
async fn follow(
    state: &AppState,
    project: &str,
    setting: &Setting,
    ledger: &mut Ledger,
    memory: &mut Memory,
) {
    let mut tracks: Vec<(String, Track)> = ledger
        .tracks
        .iter()
        .map(|(id, t)| (id.clone(), t.clone()))
        .collect();
    // Plans are offered for approval in lane order (luuna-eef8): when an
    // approval slot frees, a pipeline-lane plan takes it before older work.
    let order = lane_order(state, project);
    tracks.sort_by_key(|(ticket, _)| order.get(ticket).copied().unwrap_or((true, u8::MAX)));
    for (ticket, track) in tracks {
        if track.needs_human {
            continue;
        }
        if let Some(scouting) = &track.scouting {
            let view = match crate::scout_session::show(
                State(state.clone()),
                Path(scouting.clone()),
            )
            .await
            {
                Ok(Json(view)) => view,
                Err(_) => {
                    failed(state, project, &ticket, "the scouting run is gone");
                    continue;
                }
            };
            if matches!(view["state"].as_str(), Some("queued" | "running")) {
                continue;
            }
            let error = view["error"].as_str().unwrap_or_default();
            if view["plan_id"].is_null() && error.contains("interrupted") {
                // A restart is not the ticket's failure: scout it again.
                record(
                    state,
                    project,
                    "autonomy.scouting_interrupted",
                    json!({"ticket": ticket, "scouting": scouting, "reason": error}),
                );
                continue;
            }
            if view["state"] == "settled"
                && view["children"].as_array().is_some_and(|c| !c.is_empty())
            {
                // Scouting recorded the breakdown itself, before it settled,
                // and the ledger already holds the ticket and orders its parts.
                continue;
            }
            let Some(plan_id) = view["plan_id"].as_str() else {
                let why = view["error"].as_str().unwrap_or("no plan was proposed");
                if infrastructure_failure(why) {
                    record(
                        state,
                        project,
                        "autonomy.cycle_failed",
                        json!({"ticket": ticket, "scouting": scouting, "infrastructure": true,
                        "reason": format!(
                            "scouting {scouting} could not start its work: {why}; not counted as one of the ticket's cycles"
                        )}),
                    );
                    continue;
                }
                failed(
                    state,
                    project,
                    &ticket,
                    &format!("scouting {scouting} ended without a plan: {why}"),
                );
                continue;
            };
            let revision = view["plan_revision"].as_u64().or_else(|| {
                state
                    .store
                    .lock()
                    .ok()?
                    .latest_plan(plan_id)
                    .ok()??
                    .revision
                    .into()
            });
            let Some(revision) = revision else {
                failed(state, project, &ticket, "the proposed plan is missing");
                continue;
            };
            offer(state, project, setting, &ticket, plan_id, revision, memory).await;
        } else if let Some((plan_id, revision)) = &track.waiting_plan {
            offer(state, project, setting, &ticket, plan_id, *revision, memory).await;
        } else if let Some(run_id) = &track.workflow {
            let events = run_events(state, run_id);
            if events.iter().any(|e| e == "publication.pr_opened") {
                record(
                    state,
                    project,
                    "autonomy.published",
                    json!({"ticket": ticket, "run": run_id,
                        "reason": "the workflow opened its pull request; merging is the developer's"}),
                );
            } else if stopped_for_replan(&full_events(state, run_id)) {
                // Main moved under the plan's own paths (luuna-fbca): the plan
                // is stale, not failed. Scout the ticket again; the new plan
                // bases on the current code. Cycles per ticket still bound it.
                record(
                    state,
                    project,
                    REPLAN_EVENT,
                    json!({"ticket": ticket, "run": run_id,
                        "reason": format!("workflow {run_id} needs a new plan: {}", stop_reason(state, run_id))}),
                );
            } else if events.iter().any(|e| e == "publication.failed")
                || events
                    .iter()
                    .rev()
                    .find(|e| *e == "workflow.hands_off" || *e == "workflow.hands_off_stopped")
                    .is_some_and(|e| e == "workflow.hands_off_stopped")
            {
                let spent = state.store.lock().ok().and_then(|store| {
                    let run = store.get_run(run_id).ok()??;
                    budget_spent(&store, &run)
                });
                match spent {
                    // luuna-020e: the plan's budget is spent, so no repair
                    // can follow; start_new scouts the ticket again with
                    // what failed. It is still a failed cycle.
                    Some(spent) => record(
                        state,
                        project,
                        "autonomy.cycle_failed",
                        json!({"ticket": ticket, "run": run_id, "budget_spent": true,
                        "reason": format!(
                            "workflow {run_id} spent its budget before a pull request: {spent}; the ticket is scouted again with its failing checks and review findings"
                        )}),
                    ),
                    None => failed(
                        state,
                        project,
                        &ticket,
                        &format!(
                            "workflow {run_id} stopped before a pull request: {}",
                            stop_reason(state, run_id)
                        ),
                    ),
                }
            }
        }
    }
    *ledger = self::ledger(state, project);
}

/// Each ticket's place in line: the pipeline lane first, then priority.
fn lane_order(state: &AppState, project: &str) -> HashMap<String, (bool, u8)> {
    state
        .store
        .lock()
        .ok()
        .and_then(|s| s.tickets(project).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|t| (t.id.clone(), (!t.in_pipeline_lane(), t.priority)))
        .collect()
}

/// Whether a scouting run ended for the runtime's own reason before any scout
/// ran: the ticket did nothing wrong, so it keeps its cycle (luuna-2529).
fn infrastructure_failure(error: &str) -> bool {
    error.starts_with(crate::scout_session::WORKTREE_FAILURE)
}

fn failed(state: &AppState, project: &str, ticket: &str, reason: &str) {
    record(
        state,
        project,
        "autonomy.cycle_failed",
        json!({"ticket": ticket, "reason": reason}),
    );
}

/// Offer a plan revision to the standing policy, hands-off.
async fn offer(
    state: &AppState,
    project: &str,
    setting: &Setting,
    ticket: &str,
    plan_id: &str,
    revision: u64,
    memory: &mut Memory,
) {
    let waiting = |reason: String, failing: Value| {
        record(
            state,
            project,
            "autonomy.plan_waiting",
            json!({"ticket": ticket, "plan": plan_id, "plan_revision": revision,
                "failing": failing, "reason": reason}),
        )
    };
    // A plan the scouting run's own policy offer approved already has its workflow.
    if let Some(run) = plan_run(state, plan_id, revision) {
        if run.state != RunState::PlanReady {
            record(
                state,
                project,
                "autonomy.approved",
                json!({"ticket": ticket, "plan": plan_id, "plan_revision": revision, "run": run.id,
                    "reason": "the standing policy approved the plan with hands-off"}),
            );
            return;
        }
    }
    if setting.level != Level::Run {
        needs_human(
            state,
            project,
            ticket,
            plan_id,
            revision,
            json!([]),
            "level propose: the plan waits for a person's approval",
        )
        .await;
        return;
    }
    let latest = state
        .store
        .lock()
        .ok()
        .and_then(|s| s.latest_plan(plan_id).ok().flatten());
    if latest.as_ref().map(|p| p.revision) != Some(revision) {
        failed(
            state,
            project,
            ticket,
            &format!("plan {plan_id} revision {revision} was superseded; scout again"),
        );
        return;
    }
    let settings = crate::writer::autopilot::HandsOff {
        provider: state.config.provider.clone(),
        model: state.config.model.clone(),
    };
    let outcome = match crate::approval_policy::try_approve_with(state, plan_id, settings).await {
        Ok(Some(outcome)) => outcome,
        Ok(None) => {
            needs_human(
                state,
                project,
                ticket,
                plan_id,
                revision,
                json!([{"rule": "policy", "detail": "the project has no standing approval policy"}]),
                "no standing approval policy; a person approves",
            )
            .await;
            return;
        }
        Err(ApiError(_, error)) => {
            waiting(
                format!("the policy could not be evaluated yet: {error}"),
                json!([]),
            );
            return;
        }
    };
    if outcome.approved {
        record(
            state,
            project,
            "autonomy.approved",
            json!({"ticket": ticket, "plan": plan_id, "plan_revision": revision,
                "run": outcome.run_id, "approved_by": outcome.approved_by,
                "reason": "every policy rule passed; approved with hands-off"}),
        );
        return;
    }
    let failing: Vec<Value> = outcome
        .rules
        .iter()
        .filter(|r| !r.passed)
        .map(|r| json!({"rule": r.rule, "detail": r.detail}))
        .collect();
    if outcome.deferred {
        waiting(
            "the runtime defers approval until a writer slot is near".into(),
            json!(failing),
        );
        return;
    }
    if outcome.failing.iter().all(|r| r == "ticket_revision") {
        failed(
            state,
            project,
            ticket,
            "the ticket changed after the plan was made; scout again",
        );
        return;
    }
    if outcome
        .failing
        .iter()
        .all(|r| RECHECKABLE.contains(&r.as_str()))
    {
        let plan = latest.expect("checked above");
        match wait_for_baseline(state, project, ticket, &plan, memory).await {
            BaselineWait::Replan(reason) => record(
                state,
                project,
                REPLAN_EVENT,
                json!({"ticket": ticket, "plan": plan_id, "plan_revision": revision,
                    "reason": reason}),
            ),
            BaselineWait::Waiting(reason) => waiting(reason, json!(failing)),
        }
        return;
    }
    needs_human(
        state,
        project,
        ticket,
        plan_id,
        revision,
        json!(failing),
        "the standing policy refused the plan; a person decides",
    )
    .await;
}

/// What a plan that lacks only a baseline waits on (luuna-9e7c).
enum BaselineWait {
    /// The default branch moved past the plan's base. A baseline binds only
    /// the current base, so this plan can never get one: scout it again.
    Replan(String),
    /// The plan stays and is offered again next tick; the reason says why.
    Waiting(String),
}

/// Start one baseline at the current base of each repository the plan
/// waits on, and say what the plan waits for (luuna-9e7c). A merge to the
/// default branch moves the current base, and the baseline at the old base
/// can never bind a new plan: the steward starts the baseline at the new
/// base, once, however many plans wait, and a waiting plan made on the old
/// base is scouted again on the new one. Nothing about it is silent: every
/// start, refusal, failed baseline and replan is an event with a reason.
async fn wait_for_baseline(
    state: &AppState,
    project: &str,
    ticket: &str,
    plan: &luuna_domain::PlanRevision,
    memory: &mut Memory,
) -> BaselineWait {
    let current_ticket = state
        .store
        .lock()
        .ok()
        .and_then(|s| s.get_ticket(ticket).ok().flatten());
    let Some(current_ticket) = current_ticket else {
        return BaselineWait::Waiting(format!(
            "ticket {ticket} could not be read to find the current base"
        ));
    };
    let bases = match crate::writer::plan_bases(state, &current_ticket).await {
        Ok((_, bases)) => bases,
        Err(ApiError(_, error)) => {
            return BaselineWait::Waiting(format!(
                "the current base could not be read for a baseline: {error}"
            ))
        }
    };
    let mut moved = Vec::new();
    let mut reasons = Vec::new();
    for (repository, base) in &plan.base_commits {
        let current = match bases.get(repository) {
            Some(Ok(current)) => current,
            Some(Err(reason)) => {
                reasons.push(format!(
                    "repository {repository} has no current base for a baseline: {reason}"
                ));
                continue;
            }
            None => {
                reasons.push(format!(
                    "repository {repository} is not one of the ticket's repositories"
                ));
                continue;
            }
        };
        reasons.push(
            ensure_baseline(
                state,
                project,
                repository,
                current,
                &plan.manifest_hash,
                memory,
            )
            .await,
        );
        if current != base {
            moved.push(format!("{repository} from {base} to {current}"));
        }
    }
    if !moved.is_empty() {
        return BaselineWait::Replan(format!(
            "the default branch moved while the plan waited for a baseline ({}); a baseline binds only the current base, so the ticket is scouted again on it",
            moved.join(", ")
        ));
    }
    BaselineWait::Waiting(reasons.join("; "))
}

/// One baseline at `commit`, the repository's current base: none starts when
/// one already ran or runs there, or the steward started one this process.
/// A refused start (another baseline running, the active-run limit) is
/// retried next tick and recorded once per reason. Returns what the plan
/// waits for.
async fn ensure_baseline(
    state: &AppState,
    project: &str,
    repository: &str,
    commit: &str,
    manifest_hash: &str,
    memory: &mut Memory,
) -> String {
    let key = (repository.to_owned(), commit.to_owned());
    let latest = state
        .store
        .lock()
        .ok()
        .and_then(|s| s.latest_baseline(project, repository).ok().flatten())
        .filter(|b| b.identity.commit == commit && b.identity.manifest_hash == manifest_hash);
    if let Some(latest) = &latest {
        use luuna_domain::BaselineStatus;
        match latest.status {
            BaselineStatus::Passed => {
                return format!(
                    "the passing baseline at {commit} for {repository} applies at the next offer"
                )
            }
            BaselineStatus::Running => {
                return format!(
                    "the plan waits for baseline run {} at {commit} for {repository}",
                    latest.run_id
                )
            }
            // A restart interrupted it: that is no verdict on the code.
            BaselineStatus::Interrupted if !memory.baselines.contains_key(&key) => {}
            status => {
                return format!(
                    "the baseline at the current base {commit} of {repository} settled {status:?} (run {}); the plan waits until a person fixes the default branch or runs the baseline again",
                    latest.run_id
                )
            }
        }
    }
    if let Some(run) = memory.baselines.get(&key) {
        return format!("the plan waits for baseline run {run} at {commit} for {repository}");
    }
    let request: crate::baselines::StartBaseline =
        match serde_json::from_value(json!({"repository_id": repository})) {
            Ok(request) => request,
            Err(error) => return format!("a baseline request could not be built: {error}"),
        };
    let result = crate::baselines::start_baseline(
        State(state.clone()),
        Path(project.to_owned()),
        Json(request),
    )
    .await;
    match result {
        Ok((_, Json(run))) => {
            memory.refused.remove(&key);
            memory.baselines.insert(key, run.id.clone());
            record(
                state,
                project,
                "autonomy.baseline_started",
                json!({"repository": repository, "commit": commit, "run": run.id,
                    "reason": "plans wait for a passing baseline at the repository's current base"}),
            );
            format!(
                "the plan waits for baseline run {} at {commit} for {repository}",
                run.id
            )
        }
        Err(ApiError(_, error)) => {
            if memory.refused.get(&key) != Some(&error) {
                record(
                    state,
                    project,
                    "autonomy.baseline_refused",
                    json!({"repository": repository, "commit": commit, "reason": error}),
                );
                memory.refused.insert(key, error.clone());
            }
            format!(
                "a baseline at {commit} for {repository} could not start yet ({error}); the steward tries again next tick"
            )
        }
    }
}

/// Hand the ticket to a person: the `needs-human` label and an event naming
/// the failing rules.
pub(crate) async fn needs_human(
    state: &AppState,
    project: &str,
    ticket: &str,
    plan_id: &str,
    revision: u64,
    failing: Value,
    reason: &str,
) {
    let current = state
        .store
        .lock()
        .ok()
        .and_then(|s| s.get_ticket(ticket).ok().flatten());
    let mut labelled = false;
    if let Some(current) = current {
        if current.labels.iter().any(|l| l == NEEDS_HUMAN) {
            labelled = true;
        } else {
            let mut labels = current.labels.clone();
            labels.push(NEEDS_HUMAN.into());
            if let Ok(request) = serde_json::from_value::<crate::writer::UpdateTicket>(
                json!({"expected_revision": current.revision, "labels": labels}),
            ) {
                match crate::writer::update_ticket(
                    State(state.clone()),
                    Path(ticket.to_owned()),
                    Json(request),
                )
                .await
                {
                    Ok(_) => labelled = true,
                    Err(ApiError(_, error)) => eprintln!(
                        "luuna-runtime: steward could not label {ticket} {NEEDS_HUMAN}: {error}"
                    ),
                }
            }
        }
    }
    record(
        state,
        project,
        "autonomy.needs_human",
        json!({"ticket": ticket, "plan": plan_id, "plan_revision": revision,
            "failing": failing, "labelled": labelled,
            "reason": reason}),
    );
}

/// The body of `POST /api/v1/tickets/{id}/autonomy/return`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnTicket {
    /// The person handing the ticket back; never an agent or a policy.
    pub by: String,
    /// Why the steward may try again, for example what the person fixed.
    pub reason: String,
}

/// `POST /api/v1/tickets/{id}/autonomy/return` (luuna-2529): a person hands
/// a ticket the steward labelled `needs-human` back to it. The label is
/// removed and `autonomy.returned` resets the ticket's cycles and
/// needs-human state, so the steward scouts it again with a fresh budget.
pub async fn return_ticket(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<ReturnTicket>,
) -> Result<Json<Value>, ApiError> {
    use axum::http::StatusCode;
    let refused = |message: &str| ApiError(StatusCode::UNPROCESSABLE_ENTITY, message.into());
    if !luuna_domain::valid_policy_acknowledgement(&request.by) {
        return Err(refused(
            "by must name the person handing the ticket back; agents and policies cannot",
        ));
    }
    let by = request.by.trim().to_owned();
    let reason = request.reason.trim().to_owned();
    if reason.is_empty() || reason.chars().count() > 2000 {
        return Err(refused(
            "reason must say why the steward may try again, in at most 2000 characters",
        ));
    }
    let not_found = || ApiError(StatusCode::NOT_FOUND, "ticket not found".into());
    let ticket = state
        .store
        .lock()
        .map_err(crate::internal)?
        .get_ticket(&id)
        .map_err(crate::internal)?
        .ok_or_else(not_found)?;
    let project = ticket.project_id.clone();
    let track = ledger(&state, &project)
        .tracks
        .get(&ticket.id)
        .cloned()
        .unwrap_or_default();
    let labelled = ticket.labels.iter().any(|l| l == NEEDS_HUMAN);
    if !track.needs_human && !labelled {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "the ticket is not handed to a person; there is nothing to return".into(),
        ));
    }
    if labelled {
        let labels: Vec<&String> = ticket.labels.iter().filter(|l| *l != NEEDS_HUMAN).collect();
        let update = serde_json::from_value::<crate::writer::UpdateTicket>(
            json!({"expected_revision": ticket.revision, "labels": labels}),
        )
        .map_err(crate::internal)?;
        let _ = crate::writer::update_ticket(
            State(state.clone()),
            Path(ticket.id.clone()),
            Json(update),
        )
        .await?;
    }
    let event = state
        .store
        .lock()
        .map_err(crate::internal)?
        .record_project_event(
            &project,
            RETURNED_EVENT,
            json!({"ticket": ticket.id, "by": by, "reason": reason,
                "cycles_used": track.cycles, "label_removed": labelled}),
        )
        .map_err(crate::internal)?;
    ensure(&state, &project);
    Ok(Json(json!({
        "ticket": ticket.id,
        "project_id": project,
        "returned_by": by,
        "reason": reason,
        "cycles_used": track.cycles,
        "label_removed": labelled,
        "event_id": event.event_id,
    })))
}

/// The workflow time budget the steward asks for: `LUUNA_STEWARD_PLAN_SECONDS`,
/// else the scouting maximum, never above it.
fn plan_seconds() -> u64 {
    std::env::var("LUUNA_STEWARD_PLAN_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(crate::scout_schema::MAX_TIMEOUT_SECONDS)
        .clamp(1, crate::scout_schema::MAX_TIMEOUT_SECONDS)
}

/// Start scouting for tickets with no current work, while the project's own
/// work in flight stays under `max_concurrent + max_approved_unstarted`.
async fn start_new(state: &AppState, project: &str, setting: &Setting, ledger: &Ledger) {
    let busy = |t: &Track| t.scouting.is_some() || t.waiting_plan.is_some() || t.workflow.is_some();
    let mut in_flight = ledger.tracks.values().filter(|t| busy(t)).count();
    let limit = setting.max_concurrent + setting.max_approved_unstarted;
    let (closed, known) = statuses(state, project);
    let done = |id: &str| closed.contains(id) || !known.contains(id);
    for ticket in candidates(state, project, setting) {
        if in_flight >= limit || state.shutting_down() {
            return;
        }
        let track = ledger.tracks.get(&ticket.id).cloned().unwrap_or_default();
        if busy(&track) || track.needs_human || has_current_work(state, &ticket, &track) {
            continue;
        }
        if !track.registered
            && ticket
                .labels
                .iter()
                .any(|l| l == crate::scout_session::BREAKDOWN_PART)
        {
            continue;
        }
        match hold(&track, done) {
            Hold::Free => {}
            Hold::Waiting => continue,
            Hold::PartsDone => {
                needs_human(
                    state,
                    project,
                    &ticket.id,
                    "",
                    0,
                    json!([{"rule": "breakdown_done",
                        "detail": format!("its {} parts are closed", track.children.len())}]),
                    "every part of the ticket's breakdown is closed; a person closes it, or returns it to plan what is left",
                )
                .await;
                continue;
            }
        }
        if track.cycles >= setting.max_cycles_per_ticket {
            needs_human(
                state,
                project,
                &ticket.id,
                "",
                0,
                json!([{"rule": "max_cycles_per_ticket",
                    "detail": format!("{} cycles reached without a pull request", track.cycles)}]),
                "the ticket used its cycles; a person decides what next",
            )
            .await;
            continue;
        }
        // A scouting run a person started may have broken the ticket down
        // since the ledger was read. Breakdown records its event under the
        // component lock, so the ledger re-read under that lock is current,
        // and the scouting is started and recorded before it is released
        // (luuna-e286 review).
        let components = state.component_locks.lock().await;
        let fresh = self::ledger(state, project)
            .tracks
            .remove(&ticket.id)
            .unwrap_or_default();
        // Ticket statuses too: a part reopened since the snapshot holds the
        // next one again, and reopening takes the same lock.
        let (closed, known) = statuses(state, project);
        let done_now = |id: &str| closed.contains(id) || !known.contains(id);
        if busy(&fresh) || fresh.needs_human || hold(&fresh, done_now) != Hold::Free {
            continue;
        }
        let spent = spent_workflow(state, &ticket);
        let request: crate::scout_session::StartScouting = match serde_json::from_value(json!({
            "key": format!("steward-{}-{}", ticket.id, track.attempts + 1),
            "previous_workflow": spent.as_ref().map(|(run, _)| run),
            "provider": state.config.provider,
            "model": state.config.model,
            // The scouting budget becomes the plan's workflow budget. The
            // 600 s default cannot hold one full test run plus a repair, so
            // the steward asks for the scouting maximum (a liquid limit:
            // LUUNA_STEWARD_PLAN_SECONDS) until plan budgets are a setting.
            "timeout_seconds": plan_seconds(),
        })) {
            Ok(request) => request,
            Err(_) => return,
        };
        match crate::scout_session::start(
            State(state.clone()),
            Path(ticket.id.clone()),
            Json(request),
        )
        .await
        {
            Ok((_, Json(view))) => {
                in_flight += 1;
                let reason = match &spent {
                    Some((run, why)) => format!(
                        "workflow {run} spent its budget ({why}); the ticket is scouted again with its failing checks and review findings"
                    ),
                    None => "the ticket has no current plan".into(),
                };
                record(
                    state,
                    project,
                    "autonomy.scouting_started",
                    json!({"ticket": ticket.id, "scouting": view["id"], "cycle": track.cycles + 1,
                        "category": ticket.category().as_str(),
                        "previous_workflow": spent.as_ref().map(|(run, _)| run),
                        "reason": reason}),
                );
                drop(components);
            }
            Err(ApiError(status, error)) => {
                // Capacity refusals (the runtime's active-run limit) wait for the next tick.
                record(
                    state,
                    project,
                    "autonomy.scouting_refused",
                    json!({"ticket": ticket.id, "status": status.as_u16(), "reason": error}),
                );
                return;
            }
        }
    }
}

/// The project's closed tickets, and all of its tickets, for breakdown holds.
fn statuses(state: &AppState, project: &str) -> (HashSet<String>, HashSet<String>) {
    state
        .store
        .lock()
        .ok()
        .and_then(|s| s.tickets(project).ok())
        .unwrap_or_default()
        .into_iter()
        .fold(Default::default(), |(mut closed, mut known), t| {
            if t.status.is_closed() {
                closed.insert(t.id.clone());
            }
            known.insert(t.id);
            (closed, known)
        })
}

/// Whether the ticket already has a published or running workflow for its
/// current revision, so it needs no new scouting.
fn has_current_work(state: &AppState, ticket: &Ticket, track: &Track) -> bool {
    if track.published {
        return true;
    }
    let Ok(store) = state.store.lock() else {
        return true;
    };
    let plans = store.plans_for_ticket(&ticket.id).unwrap_or_default();
    let Some(plan) = plans.iter().max_by_key(|p| p.revision) else {
        return false;
    };
    if plan.ticket_revision != ticket.revision {
        return false;
    }
    let Ok(Some(project)) = store.get_project(&ticket.project_id) else {
        return true;
    };
    if project.manifest_hash.as_deref() != Some(plan.manifest_hash.as_str()) {
        return false;
    }
    store.runs().unwrap_or_default().iter().any(|run| {
        run.metadata["kind"] == "workflow"
            && run.metadata["plan_id"] == plan.id.as_str()
            && run.metadata["plan_revision"].as_u64() == Some(plan.revision)
            && run.state != RunState::PlanReady
            && !dismissed(run)
            && !matches!(
                run.state,
                RunState::Failed | RunState::Cancelled | RunState::Interrupted
            )
            // A workflow stopped because main changed its paths stays
            // approved but is never driven again: it is not current work.
            && !store
                .events_after(&run.id, 0)
                .is_ok_and(|events| stopped_for_replan(&events))
            // Nor is a hands-off workflow that spent its budget (luuna-020e):
            // nothing can repair it, so it would sit paused forever.
            && !(hands_off(&store, &run.id) && budget_spent(&store, run).is_some())
    })
}

/// The newest hands-off workflow of the ticket's current plan that spent its
/// budget, and why it stopped (luuna-020e).
fn spent_workflow(state: &AppState, ticket: &Ticket) -> Option<(String, String)> {
    let store = state.store.lock().ok()?;
    let plans = store.plans_for_ticket(&ticket.id).ok()?;
    let plan = plans.iter().max_by_key(|p| p.revision)?;
    store.runs().ok()?.into_iter().find_map(|run| {
        (run.metadata["kind"] == "workflow"
            && run.metadata["plan_id"] == plan.id.as_str()
            && hands_off(&store, &run.id))
        .then(|| budget_spent(&store, &run))
        .flatten()
        .map(|why| (run.id, why))
    })
}

/// Whether the workflow was ever approved, or resumed, hands-off.
fn hands_off(store: &luuna_storage::Store, run_id: &str) -> bool {
    store
        .events_after(run_id, 0)
        .is_ok_and(|events| events.iter().any(|e| e.event_type == "workflow.hands_off"))
}

/// Why a stopped workflow can never be repaired because its plan's budget is
/// spent: repairs, attempts, time or cost (luuna-020e). The repair gate says
/// so with a budget error; any other refusal (a stale binding, a busy slot)
/// is not a spent budget. Returns the stopped candidate's own reason.
fn budget_spent(store: &luuna_storage::Store, run: &luuna_storage::RunRecord) -> Option<String> {
    if !matches!(
        run.state,
        RunState::Paused | RunState::Failed | RunState::TestingBlocked
    ) {
        return None;
    }
    let candidate = store.current_candidate(&run.id).ok()??;
    match store.can_candidate_repair(&run.id, &candidate.candidate.hash) {
        Err(luuna_storage::StorageError::Domain(
            error @ luuna_domain::DomainError::BudgetExceeded(_),
        )) => Some(candidate.reason.unwrap_or_else(|| error.to_string())),
        _ => None,
    }
}

/// Whether a workflow's hands-off driver last stopped because the default
/// branch changed the paths its plan writes (luuna-fbca), or the runtime
/// abandoned the workflow because it can never implement (luuna-5971): the
/// plan is stale, not failed, and the ticket needs a new one.
fn stopped_for_replan(events: &[luuna_domain::EventEnvelope]) -> bool {
    events.iter().any(|e| e.event_type == "workflow.abandoned")
        || events
            .iter()
            .rev()
            .find(|e| {
                matches!(
                    e.event_type.as_str(),
                    "workflow.hands_off" | "workflow.hands_off_stopped"
                )
            })
            .filter(|e| e.event_type == "workflow.hands_off_stopped")
            .and_then(|e| e.payload["reason"].as_str())
            .is_some_and(|reason| reason.contains(crate::writer::MAIN_CHANGED_WRITER_PATHS))
}

/// Resume a paused repair once no workflow of the project holds the writer
/// slot, and validate a candidate left at `run.validating` with no worker.
async fn nudge(state: &AppState, project: &str, memory: &mut Memory) {
    let runs: Vec<luuna_storage::RunRecord> = state
        .store
        .lock()
        .ok()
        .and_then(|s| s.runs().ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.project_id == project && r.metadata["kind"] == "workflow")
        .collect();
    let active: BTreeSet<String> = state
        .active
        .lock()
        .map(|a| a.keys().cloned().collect())
        .unwrap_or_default();
    let mut stuck = HashSet::new();
    for run in runs.iter().filter(|r| r.state == RunState::Validating) {
        if active.contains(&run.id)
            || run_events(state, &run.id).last().map(String::as_str) != Some("run.validating")
        {
            continue;
        }
        stuck.insert(run.id.clone());
        // Seen stuck on two ticks in a row: no driver is coming for it.
        if !memory.validating.contains(&run.id) {
            continue;
        }
        let Some(hash) = candidate_hash(state, &run.id) else {
            continue;
        };
        let request = crate::candidates::CandidateRequest {
            candidate_hash: hash,
            auto_repair: true,
            provider: state.config.provider.clone(),
            model: state.config.model.clone(),
        };
        let result =
            crate::candidates::validate(State(state.clone()), Path(run.id.clone()), Json(request))
                .await;
        record(
            state,
            project,
            "autonomy.validation_resumed",
            json!({"run": run.id, "ok": result.is_ok(),
                "reason": result.err().map(|ApiError(_, e)| e)
                    .unwrap_or_else(|| "the candidate sat at run.validating with no worker".into())}),
        );
        break;
    }
    memory.validating = stuck;
    let writing = runs.iter().any(|r| {
        matches!(r.state, RunState::Implementing)
            || active.contains(&r.id) && r.state != RunState::PlanReady
    });
    if writing {
        return;
    }
    for run in runs
        .iter()
        .rev()
        .filter(|r| r.state == RunState::Paused && !dismissed(r))
    {
        if let Some((ticket, reason)) = stale_reason(state, run) {
            let recorded = state.store.lock().ok().and_then(|mut store| {
                let events = store.project_events_after(project, 0).ok()?;
                let already = events.iter().any(|event| {
                    event.event_type == "autonomy.workflow_abandoned"
                        && event.payload["run"] == run.id
                        && event.payload["revision"].as_u64() == Some(run.revision)
                });
                if !already {
                    store
                        .record_project_event(
                            project,
                            "autonomy.workflow_abandoned",
                            json!({"ticket": ticket, "run": run.id,
                                "revision": run.revision, "reason": reason}),
                        )
                        .ok()?;
                }
                store.dismiss_run(&run.id).ok()
            });
            if recorded.is_none() {
                eprintln!("luuna-runtime: steward could not abandon {}", run.id);
            }
            continue;
        }
        // A spent budget refuses every repair (luuna-020e): retrying it each
        // tick only fills the event log and holds back the paused runs behind
        // it. A hands-off one is scouted again by start_new.
        if state
            .store
            .lock()
            .ok()
            .and_then(|store| budget_spent(&store, run))
            .is_some()
        {
            continue;
        }
        let Some(hash) = candidate_hash(state, &run.id) else {
            continue;
        };
        let request = crate::candidates::CandidateRequest {
            candidate_hash: hash,
            auto_repair: false,
            provider: state.config.provider.clone(),
            model: state.config.model.clone(),
        };
        let result =
            crate::writer::repair(State(state.clone()), Path(run.id.clone()), Json(request)).await;
        record(
            state,
            project,
            "autonomy.repair_resumed",
            json!({"run": run.id, "ok": result.is_ok(),
                "reason": result.err().map(|ApiError(_, e)| e)
                    .unwrap_or_else(|| "the writer slot is free; the paused repair continues".into())}),
        );
        break;
    }
}

/// Dismissal applies only to the exact stopped state and revision.
fn dismissed(run: &luuna_storage::RunRecord) -> bool {
    let marker = &run.metadata["dismissed"];
    marker["state"] == serde_json::to_value(run.state).unwrap_or(Value::Null)
        && marker["revision"].as_u64() == Some(run.revision)
}

/// Missing records and failed reads are uncertain, not proof of staleness.
/// Use the durable plan.ready binding, not caller-supplied run metadata.
pub(crate) fn stale_reason(
    state: &AppState,
    run: &luuna_storage::RunRecord,
) -> Option<(String, String)> {
    let store = state.store.lock().ok()?;
    let events = store.events_after(&run.id, 0).ok()?;
    let binding = events.iter().rev().find(|e| e.event_type == "plan.ready")?;
    let id = binding.payload["plan_id"].as_str()?;
    let revision = binding.payload["plan_revision"].as_u64()?;
    let plan = store.get_plan(id, revision).ok()??;
    let latest = store.latest_plan(id).ok()??;
    let ticket = store.get_ticket(&plan.ticket_id).ok()??;
    let project = store.get_project(&plan.project_id).ok()??;
    let reason = stale_binding_reason(
        &plan,
        latest.revision,
        ticket.revision,
        project.manifest_hash.as_deref(),
    )?;
    Some((plan.ticket_id, reason))
}

fn stale_binding_reason(
    plan: &luuna_domain::PlanRevision,
    latest_revision: u64,
    ticket_revision: u64,
    manifest_hash: Option<&str>,
) -> Option<String> {
    if latest_revision != plan.revision {
        Some(format!(
            "plan {} revision {} was superseded by revision {latest_revision}; re-plan before repair",
            plan.id, plan.revision
        ))
    } else if ticket_revision != plan.ticket_revision {
        Some(format!(
            "ticket {} changed from revision {} to {ticket_revision}; re-plan before repair",
            plan.ticket_id, plan.ticket_revision
        ))
    } else if manifest_hash != Some(plan.manifest_hash.as_str()) {
        Some("the project manifest changed after the bound plan; re-plan before repair".into())
    } else {
        None
    }
}

fn candidate_hash(state: &AppState, run_id: &str) -> Option<String> {
    state
        .store
        .lock()
        .ok()?
        .current_candidate(run_id)
        .ok()??
        .candidate
        .hash
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_staleness_requires_a_changed_binding() {
        let plan: luuna_domain::PlanRevision =
            serde_json::from_str(include_str!("../../../fixtures/domain/plan.valid.json")).unwrap();
        let reason = |revision, ticket, hash| stale_binding_reason(&plan, revision, ticket, hash);
        assert!(reason(
            plan.revision,
            plan.ticket_revision,
            Some(plan.manifest_hash.as_str())
        )
        .is_none());
        for changed in [
            reason(
                plan.revision + 1,
                plan.ticket_revision,
                Some(plan.manifest_hash.as_str()),
            ),
            reason(
                plan.revision,
                plan.ticket_revision + 1,
                Some(plan.manifest_hash.as_str()),
            ),
            reason(plan.revision, plan.ticket_revision, Some("changed")),
            reason(plan.revision, plan.ticket_revision, None),
        ] {
            assert!(changed.unwrap().contains("re-plan before repair"));
        }
    }

    #[test]
    fn a_replan_frees_the_ticket_without_counting_a_failed_cycle() {
        let event = |kind: &str, payload: Value| luuna_domain::EventEnvelope {
            schema_version: "1".into(),
            event_id: kind.into(),
            sequence: 0,
            timestamp: chrono::Utc::now().to_rfc3339(),
            project_id: "project".into(),
            run_id: String::new(),
            event_type: kind.into(),
            payload,
        };
        let day_ago = chrono::Utc::now() - chrono::Duration::hours(24);
        let started = event(
            "autonomy.scouting_started",
            json!({"ticket": "t", "scouting": "s"}),
        );
        let approved = event("autonomy.approved", json!({"ticket": "t", "run": "w"}));
        let replan = fold(
            &[
                started.clone(),
                approved.clone(),
                event(REPLAN_EVENT, json!({"ticket": "t", "run": "w"})),
            ],
            day_ago,
        );
        let track = &replan.tracks["t"];
        assert!(track.workflow.is_none() && track.scouting.is_none());
        assert_eq!(track.cycles, 1);
        assert_eq!(replan.consecutive_failures, 0);
        let failed = fold(
            &[
                started,
                approved,
                event("autonomy.cycle_failed", json!({"ticket": "t"})),
            ],
            day_ago,
        );
        assert_eq!(failed.consecutive_failures, 1);
    }

    fn envelope(kind: &str, payload: Value) -> luuna_domain::EventEnvelope {
        luuna_domain::EventEnvelope {
            schema_version: "1".into(),
            event_id: kind.into(),
            sequence: 0,
            timestamp: chrono::Utc::now().to_rfc3339(),
            project_id: "project".into(),
            run_id: String::new(),
            event_type: kind.into(),
            payload,
        }
    }

    /// luuna-e286: a breakdown is not a failed cycle; each part waits for
    /// the one before it, and the parent waits for all of them.
    #[test]
    fn a_breakdown_orders_the_parts_and_holds_the_parent() {
        let day_ago = chrono::Utc::now() - chrono::Duration::hours(24);
        let started = envelope(
            "autonomy.scouting_started",
            json!({"ticket": "parent", "scouting": "s"}),
        );
        let broken = envelope(
            BROKEN_DOWN_EVENT,
            json!({"ticket_id": "parent", "scouting_id": "s", "children": ["a", "b", "c"]}),
        );
        let ledger = fold(&[started.clone(), broken.clone()], day_ago);
        assert!(ledger.tracks["a"].registered && ledger.tracks["c"].registered);
        assert!(!ledger.tracks["parent"].registered);
        assert_eq!(ledger.consecutive_failures, 0);
        let parent = &ledger.tracks["parent"];
        assert!(parent.scouting.is_none());
        assert_eq!(parent.children, ["a", "b", "c"]);
        assert_eq!(ledger.tracks["a"].after, None);
        assert_eq!(ledger.tracks["b"].after.as_deref(), Some("a"));
        assert_eq!(ledger.tracks["c"].after.as_deref(), Some("b"));
        let closed = |ids: &'static [&'static str]| move |id: &str| ids.contains(&id);
        assert_eq!(hold(&ledger.tracks["a"], closed(&[])), Hold::Free);
        assert_eq!(hold(&ledger.tracks["b"], closed(&[])), Hold::Waiting);
        assert_eq!(hold(&ledger.tracks["b"], closed(&["a"])), Hold::Free);
        assert_eq!(hold(parent, closed(&["a", "b"])), Hold::Waiting);
        assert_eq!(hold(parent, closed(&["a", "b", "c"])), Hold::PartsDone);
        assert_eq!(hold(&Track::default(), closed(&[])), Hold::Free);
        // A person handing the parent back frees it from its parts.
        let returned = fold(
            &[
                started,
                broken.clone(),
                envelope(RETURNED_EVENT, json!({"ticket": "parent"})),
            ],
            day_ago,
        );
        assert_eq!(hold(&returned.tracks["parent"], closed(&[])), Hold::Free);
        // A person's own `lu scout` records the same event and the steward
        // never started that run: the parts are still ordered and the parent
        // held (luuna-e286 review).
        let manual = fold(&[broken], day_ago);
        assert_eq!(manual.tracks["parent"].children, ["a", "b", "c"]);
        assert_eq!(manual.tracks["b"].after.as_deref(), Some("a"));
        assert_eq!(manual.tracks["parent"].cycles, 0, "not one of its cycles");
        assert_eq!(
            returned.tracks["b"].after.as_deref(),
            Some("a"),
            "the parts keep their order"
        );
    }

    /// luuna-2529: a person's `autonomy.returned` hands a needs-human ticket
    /// back with a fresh cycle budget.
    #[test]
    fn a_returned_ticket_is_no_longer_handed_over_and_gets_fresh_cycles() {
        let day_ago = chrono::Utc::now() - chrono::Duration::hours(24);
        let started = envelope(
            "autonomy.scouting_started",
            json!({"ticket": "t", "scouting": "s"}),
        );
        let failed = envelope("autonomy.cycle_failed", json!({"ticket": "t"}));
        let mut events = vec![
            started.clone(),
            failed.clone(),
            started.clone(),
            failed,
            envelope("autonomy.needs_human", json!({"ticket": "t"})),
        ];
        let handed = fold(&events, day_ago);
        assert!(handed.tracks["t"].needs_human);
        assert_eq!(handed.tracks["t"].cycles, 2);
        events.push(envelope(
            "autonomy.returned",
            json!({"ticket": "t", "by": "Ada", "reason": "disk cleaned"}),
        ));
        let returned = fold(&events, day_ago);
        let track = &returned.tracks["t"];
        assert!(!track.needs_human);
        assert_eq!(track.cycles, 0);
        // The idempotency key still moves on.
        assert_eq!(track.attempts, 2);
        // A return is a person's decision about one ticket, not a resume.
        assert_eq!(returned.consecutive_failures, 2);
        events.push(started);
        assert_eq!(fold(&events, day_ago).tracks["t"].cycles, 1);
    }

    /// luuna-2529: a cycle that failed for an infrastructure reason is not
    /// the ticket's cycle, but it still counts toward pausing the project.
    #[test]
    fn an_infrastructure_failure_does_not_use_a_cycle() {
        let day_ago = chrono::Utc::now() - chrono::Duration::hours(24);
        let ledger = fold(
            &[
                envelope(
                    "autonomy.scouting_started",
                    json!({"ticket": "t", "scouting": "s"}),
                ),
                envelope(
                    "autonomy.cycle_failed",
                    json!({"ticket": "t", "infrastructure": true}),
                ),
            ],
            day_ago,
        );
        let track = &ledger.tracks["t"];
        assert_eq!(track.cycles, 0);
        assert!(track.scouting.is_none());
        assert_eq!(track.attempts, 1);
        assert_eq!(ledger.consecutive_failures, 1);
        assert!(infrastructure_failure(
            "cannot create the scouting worktree of app: fatal: could not create leading directories: No space left on device"
        ));
        assert!(!infrastructure_failure("no plan was proposed"));
        assert!(!infrastructure_failure(
            "scout testing failed: the model refused"
        ));
    }

    #[test]
    fn an_abandoned_workflow_is_a_replan_not_a_failure() {
        let event = |kind: &str, reason: &str| luuna_domain::EventEnvelope {
            schema_version: "1".into(),
            event_id: kind.into(),
            sequence: 0,
            timestamp: chrono::Utc::now().to_rfc3339(),
            project_id: "project".into(),
            run_id: "w".into(),
            event_type: kind.into(),
            payload: json!({"reason": reason}),
        };
        let stopped = event(
            "workflow.hands_off_stopped",
            "implementation refused: repository app: the approved base is no longer on the default branch main",
        );
        assert!(!stopped_for_replan(std::slice::from_ref(&stopped)));
        assert!(stopped_for_replan(&[
            event(
                "workflow.abandoned",
                "the approved base is no longer on the default branch main"
            ),
            stopped,
        ]));
    }

    #[test]
    fn dismissal_is_scoped_to_state_and_revision() {
        let mut run = luuna_storage::RunRecord {
            id: "paused".into(),
            project_id: "project".into(),
            state: RunState::Paused,
            revision: 7,
            metadata: json!({"dismissed": {"state": "paused", "revision": 7}}),
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert!(dismissed(&run));
        run.revision += 1;
        assert!(!dismissed(&run));
        run.revision = 7;
        run.state = RunState::Failed;
        assert!(!dismissed(&run));
    }
}
