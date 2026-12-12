//! Hands-off workflows: an approval may ask the runtime to drive the approved
//! plan through implementation, candidate validation and independent review,
//! the plan's bounded automatic repair and, when the manifest policy says
//! `publish: automatic_pr`, publication. The driver only calls the same route
//! handlers a client calls, so every gate (approval, baseline, candidate
//! identity, validation, review, pre-push policy, idempotent publication
//! intents) applies unchanged; merge stays the developer's.
//!
//! The choice is durable as a `workflow.hands_off` run event, so a restarted
//! runtime resumes it ([`resume_on_start`]): an approved workflow is
//! implemented, a pending or interrupted candidate is validated again in a new
//! generation, and a reviewed candidate is published under its stable
//! idempotency key. An approved workflow whose repository writer slot is busy
//! waits for it (`workflow.queued`) instead of being refused. A reviewed
//! candidate waiting to publish records a candidate-bound `publication.pending`
//! event; publication.requested or publication.pending_cleared supersedes it.
use crate::{candidates::CandidateRequest, writer::Implement, AppState};
use axum::{extract::Path, extract::State, http::StatusCode, Json};
use luuna_domain::{CandidateStatus, RunState};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{Mutex, OnceLock},
    time::Duration,
};

pub(crate) const HANDS_OFF_EVENT: &str = "workflow.hands_off";
const QUEUED_EVENT: &str = "workflow.queued";
const PUBLICATION_PENDING: &str = "publication.pending";
const PUBLICATION_PENDING_CLEARED: &str = "publication.pending_cleared";
const STOPPED_EVENT: &str = "workflow.hands_off_stopped";
const RESUMED_EVENT: &str = "workflow.hands_off_resumed";
const VALIDATION_STARTED: &str = "workflow.validation_started";
const VALIDATION_REFUSED: &str = "workflow.validation_refused";
const TICK: Duration = Duration::from_millis(200);

/// Drivers in this process, by store identity and run, so one runtime never
/// drives a workflow twice and a reopened data directory resumes afresh.
fn drivers() -> &'static Mutex<HashSet<(usize, String)>> {
    static DRIVERS: OnceLock<Mutex<HashSet<(usize, String)>>> = OnceLock::new();
    DRIVERS.get_or_init(Default::default)
}
/// Stores already resumed, held weakly: a dropped store's address can be
/// reused by the next one opened in this process, so a bare pointer would
/// wrongly mark a reopened data directory as already resumed.
type Resumed = Vec<std::sync::Weak<Mutex<luuna_storage::Store>>>;
fn resumed() -> &'static Mutex<Resumed> {
    static RESUMED: OnceLock<Mutex<Resumed>> = OnceLock::new();
    RESUMED.get_or_init(Default::default)
}
/// Mark this store resumed; false when it already was.
fn first_resume(state: &AppState) -> bool {
    let Ok(mut set) = resumed().lock() else {
        return false;
    };
    set.retain(|weak| weak.strong_count() > 0);
    let current = std::sync::Arc::downgrade(&state.store);
    if set.iter().any(|weak| weak.ptr_eq(&current)) {
        return false;
    }
    set.push(current);
    true
}
fn identity(state: &AppState) -> usize {
    std::sync::Arc::as_ptr(&state.store) as usize
}

/// The provider and model the approval named for every session it drives.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct HandsOff {
    pub provider: Option<String>,
    pub model: Option<String>,
}

/// Start the driver; the choice was recorded atomically with approval.
pub(crate) fn enable(state: &AppState, run_id: &str, settings: &HandsOff, _approved_by: &str) {
    spawn(state, run_id.to_owned(), settings.clone());
}

/// Resume every hands-off workflow a previous runtime left unfinished. Called
/// once per opened runtime; a no-op outside a Tokio runtime.
pub fn resume_on_start(state: &AppState) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    if !first_resume(state) {
        return;
    }
    crate::deferred_approvals::start(state);
    let Ok(store) = state.store.lock() else {
        return;
    };
    let Ok(runs) = store.runs() else {
        return;
    };
    let mut pending = Vec::new();
    let mut stranded = Vec::new();
    for run in runs {
        // A restart lost the validation the runtime owed a candidate recorded
        // after hands-off stopped (luuna-6bc5); start it again below.
        if stranded_candidate(&store, &run.id).is_some() {
            stranded.push(run.id.clone());
        }
        let repair = crate::candidates::pending_repair(&store, &run.id);
        if run.metadata["kind"] != "workflow"
            || (!matches!(
                run.state,
                RunState::Approved
                    | RunState::Validating
                    | RunState::Interrupted
                    | RunState::Reviewed
            ) && repair.is_none())
        {
            continue;
        }
        let Some(settings) = settings_of(&store, &run.id) else {
            continue;
        };
        // Restore every repair's priority before any implementation driver can
        // race for a newly free slot.
        if let Some((hash, _)) = repair {
            crate::writer::restore_waiting_repair(state, &run.id, &run.project_id, &hash);
        }
        pending.push((run.id, settings));
    }
    drop(store);
    for run_id in stranded {
        after_settle(state, &run_id);
    }
    for (run_id, settings) in pending {
        if let Ok(mut store) = state.store.lock() {
            let _ = store.append_event(
                &run_id,
                RESUMED_EVENT,
                json!({"reason": "runtime restarted; the hands-off workflow continues"}),
            );
        }
        spawn(state, run_id, settings);
    }
}

/// `POST /api/v1/runs/{id}/hands-off`: hand a workflow whose hands-off
/// driving stopped back to the runtime under its existing approval
/// (luuna-6bc5), so a person's one fix does not leave them driving the rest.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumeHandsOff {
    /// Who resumed it, recorded on `workflow.hands_off_resumed`.
    pub by: String,
    /// Overrides of the provider and model the approval named.
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

pub async fn resume(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<ResumeHandsOff>,
) -> Result<(StatusCode, Json<luuna_storage::RunRecord>), crate::ApiError> {
    use crate::ApiError;
    let refuse = |status: StatusCode, reason: String| ApiError(status, reason);
    let by = request.by.trim().to_owned();
    if by.is_empty() || by.len() > 200 {
        return Err(refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "name who resumes hands-off (`by`, 1 to 200 bytes)".into(),
        ));
    }
    let field =
        |value: Option<String>, limit: usize| value.filter(|v| !v.is_empty() && v.len() <= limit);
    let run = {
        let mut store = state
            .store
            .lock()
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let run = store
            .get_run(&id)
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "not found".into()))?;
        if run.metadata["kind"] != "workflow" {
            return Err(refuse(
                StatusCode::UNPROCESSABLE_ENTITY,
                "only a plan workflow can be driven hands-off".into(),
            ));
        }
        if settings_of(&store, &id).is_some() {
            return Err(refuse(
                StatusCode::CONFLICT,
                "hands-off is already driving this workflow".into(),
            ));
        }
        let Some(last) = last_settings(&store, &id) else {
            return Err(refuse(
                StatusCode::CONFLICT,
                "the workflow's approval did not ask for hands-off; approve the plan with --hands-off".into(),
            ));
        };
        if !matches!(
            run.state,
            RunState::Approved
                | RunState::Implementing
                | RunState::Validating
                | RunState::Reviewing
                | RunState::Interrupted
                | RunState::Reviewed
        ) {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!(
                    "workflow is {}; hands-off resumes an approved, validating or reviewed workflow (repair a failed candidate with `lu run repair` first)",
                    words(run.state)
                ),
            ));
        }
        let approved_by = store
            .events_after(&id, 0)
            .ok()
            .and_then(|events| {
                events
                    .into_iter()
                    .rev()
                    .find(|e| e.event_type == HANDS_OFF_EVENT)
                    .map(|e| e.payload["approved_by"].clone())
            })
            .unwrap_or(Value::Null);
        let settings = HandsOff {
            provider: field(request.provider, 128).or(last.provider),
            model: field(request.model, 256).or(last.model),
        };
        // Both events or neither: a resumption without its record of who
        // resumed it would read as the approval's own choice.
        store
            .append_events(
                &id,
                &[
                    (
                        HANDS_OFF_EVENT,
                        json!({"provider": settings.provider, "model": settings.model,
                            "approved_by": approved_by, "publish": "per manifest policy",
                            "resumed_by": by}),
                    ),
                    (
                        RESUMED_EVENT,
                        json!({"by": by, "reason": "a person resumed hands-off driving under the existing approval"}),
                    ),
                ],
            )
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        drop(store);
        spawn(&state, id.clone(), settings);
        run
    };
    Ok((StatusCode::ACCEPTED, Json(run)))
}

pub(crate) fn settings_of(store: &luuna_storage::Store, run_id: &str) -> Option<HandsOff> {
    let events = store.events_after(run_id, 0).ok()?;
    let mut settings = None;
    for event in events {
        match event.event_type.as_str() {
            HANDS_OFF_EVENT => {
                settings = serde_json::from_value::<HandsOffEvent>(event.payload)
                    .ok()
                    .map(|e| HandsOff {
                        provider: e.provider,
                        model: e.model,
                    })
            }
            STOPPED_EVENT => settings = None,
            _ => {}
        }
    }
    settings
}

/// The settings the workflow's approval last asked hands-off driving with,
/// whether or not driving has since stopped; `None` for a workflow that was
/// never hands-off.
fn last_settings(store: &luuna_storage::Store, run_id: &str) -> Option<HandsOff> {
    store
        .events_after(run_id, 0)
        .ok()?
        .into_iter()
        .rev()
        .find(|event| event.event_type == HANDS_OFF_EVENT)
        .and_then(|event| serde_json::from_value::<HandsOffEvent>(event.payload).ok())
        .map(|e| HandsOff {
            provider: e.provider,
            model: e.model,
        })
}

/// The candidate a hands-off workflow whose driving stopped is waiting to
/// have validated, so no driver will come for it: the run is at `validating`
/// with a pending candidate, or a restart interrupted a candidate recorded
/// after the stop before its validation finished. Returns the validation
/// request to make.
fn stranded_candidate(store: &luuna_storage::Store, run_id: &str) -> Option<CandidateRequest> {
    if settings_of(store, run_id).is_some() {
        return None;
    }
    let settings = last_settings(store, run_id)?;
    let run = store.get_run(run_id).ok()??;
    if run.metadata["kind"] != "workflow" {
        return None;
    }
    let evidence = store.current_candidate(run_id).ok()??;
    let stranded = match (run.state, evidence.status) {
        (RunState::Validating, CandidateStatus::Pending) => true,
        (RunState::Interrupted, CandidateStatus::Interrupted) => {
            recorded_after_stop(store, run_id, &evidence.candidate.hash)
        }
        _ => false,
    };
    if !stranded {
        return None;
    }
    Some(CandidateRequest {
        candidate_hash: evidence.candidate.hash,
        // Hands-off stopped: a person drives repairs until they resume it.
        auto_repair: false,
        provider: settings.provider,
        model: settings.model,
    })
}

/// Whether the candidate was recorded after hands-off driving last stopped,
/// so it is a person's work the runtime validates, not one hands-off left.
fn recorded_after_stop(store: &luuna_storage::Store, run_id: &str, hash: &str) -> bool {
    let Ok(events) = store.events_after(run_id, 0) else {
        return false;
    };
    let mut after_stop = false;
    let mut recorded = false;
    for event in events {
        match event.event_type.as_str() {
            STOPPED_EVENT => {
                after_stop = true;
                recorded = false;
            }
            HANDS_OFF_EVENT => after_stop = false,
            "candidate.recorded" if after_stop && event.payload["candidate"]["hash"] == hash => {
                recorded = true
            }
            _ => {}
        }
    }
    after_stop && recorded
}

/// After a run's worker settles (luuna-6bc5): a candidate recorded on a
/// workflow whose hands-off driving stopped, typically by a person's
/// `lu run repair`, is validated without another client call. While
/// hands-off is on the driver validates it; a workflow that was never
/// hands-off stays client-driven. A busy runtime is waited out; any other
/// refusal is recorded so the candidate never sits silently at `validating`.
pub(crate) fn after_settle(state: &AppState, run_id: &str) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let Some(owner) = state._owner_lock.as_ref() else {
        return;
    };
    let eligible = state
        .store
        .lock()
        .ok()
        .and_then(|store| stranded_candidate(&store, run_id))
        .is_some();
    if !eligible {
        return;
    }
    // Borrow the runtime's ownership per try, as the steward does, so a
    // waiting validation never keeps the data directory owned.
    let ownership = std::sync::Arc::downgrade(owner);
    let mut idle = state.clone();
    idle._owner_lock = None;
    let run_id = run_id.to_owned();
    tokio::spawn(async move {
        loop {
            let Some(owner) = ownership.upgrade() else {
                return;
            };
            let mut state = idle.clone();
            state._owner_lock = Some(owner);
            if state.shutting_down() {
                return;
            }
            let Some(request) = state
                .store
                .lock()
                .ok()
                .and_then(|store| stranded_candidate(&store, &run_id))
            else {
                return;
            };
            let hash = request.candidate_hash.clone();
            match crate::candidates::validate(
                State(state.clone()),
                Path(run_id.clone()),
                Json(request),
            )
            .await
            {
                Ok(_) => {
                    record(
                        &state,
                        &run_id,
                        VALIDATION_STARTED,
                        json!({"candidate_hash": hash,
                        "reason": "a candidate was recorded after hands-off driving stopped; the runtime validates it",
                        "next_step": "Run `lu run hands-off <run>` to let the runtime drive the rest."}),
                    );
                    return;
                }
                Err(error) if busy(error.0, &error.1) => {}
                Err(error) => {
                    record(
                        &state,
                        &run_id,
                        VALIDATION_REFUSED,
                        json!({"candidate_hash": hash, "reason": error.1}),
                    );
                    return;
                }
            }
            drop(state);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

fn record(state: &AppState, run_id: &str, kind: &str, payload: Value) {
    if let Ok(mut store) = state.store.lock() {
        let _ = store.append_event(run_id, kind, payload);
    }
}

#[derive(serde::Deserialize)]
struct HandsOffEvent {
    provider: Option<String>,
    model: Option<String>,
}

fn spawn(state: &AppState, run_id: String, settings: HandsOff) {
    let key = (identity(state), run_id.clone());
    if !drivers()
        .lock()
        .map(|mut set| set.insert(key.clone()))
        .unwrap_or(false)
    {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let mut driver = Driver {
            state,
            run_id,
            settings,
            queued: false,
        };
        driver.drive().await;
        crate::writer::forget_waiting_repair(&driver.state, &driver.run_id);
        crate::lane::forget(&driver.state, &driver.run_id);
        // The AppState clone drops here, before the driver slot is freed.
        drop(driver);
        if let Ok(mut set) = drivers().lock() {
            set.remove(&key);
        }
    });
}

struct Driver {
    state: AppState,
    run_id: String,
    settings: HandsOff,
    queued: bool,
}

enum Step {
    Wait,
    Stop(Option<String>),
}

impl Driver {
    async fn drive(&mut self) {
        loop {
            if self.state.shutting_down() {
                return;
            }
            let step = self.step().await;
            // Route handlers can be interrupted by shutdown while awaited (for
            // example, implementation admission can be refused as the runtime
            // drains). That is not a durable decision to disable hands-off:
            // leave its intent, including queued publication, for startup recovery.
            if self.state.shutting_down() {
                return;
            }
            match step {
                Step::Wait => tokio::time::sleep(TICK).await,
                Step::Stop(None) => {
                    self.clear_publication_pending("publication started or workflow stopped");
                    return;
                }
                Step::Stop(Some(reason)) => {
                    self.clear_publication_pending(&reason);
                    self.event(STOPPED_EVENT, json!({"reason": reason}));
                    return;
                }
            }
        }
    }

    fn event(&self, kind: &str, payload: Value) {
        if let Ok(mut store) = self.state.store.lock() {
            let _ = store.append_event(&self.run_id, kind, payload);
        }
    }

    // Read the durable event history rather than a process-local flag: polling
    // and restart must not emit another pending indication for this candidate.
    fn pending_publication(&self) -> Option<String> {
        let store = self.state.store.lock().ok()?;
        pending_publication(&store, &self.run_id)
    }

    fn clear_publication_pending(&self, reason: &str) {
        if let Some(hash) = self.pending_publication() {
            self.event(
                PUBLICATION_PENDING_CLEARED,
                json!({"candidate_hash": hash, "reason": reason}),
            );
        }
    }

    fn active(&self) -> bool {
        self.state
            .active
            .lock()
            .map(|active| active.contains_key(&self.run_id))
            .unwrap_or(true)
    }

    async fn step(&mut self) -> Step {
        let observed = (|| {
            let store = self.state.store.lock().ok()?;
            let run = store.get_run(&self.run_id).ok()??;
            let candidate = store.current_candidate(&self.run_id).ok()?;
            let manifest = store.current_manifest(&run.project_id).ok()?;
            Some((run, candidate, manifest))
        })();
        let Some((run, candidate, manifest)) = observed else {
            return Step::Stop(Some("the workflow record cannot be read".into()));
        };
        if let Some(hash) = self.pending_publication() {
            if candidate.as_ref().map(|e| &e.candidate.hash) != Some(&hash) {
                return Step::Stop(Some(
                    "publication candidate changed while queued; inspect the new candidate and its approval before publishing".into(),
                ));
            }
        }
        if self
            .state
            .store
            .lock()
            .ok()
            .and_then(|store| settings_of(&store, &self.run_id))
            .is_none()
        {
            return Step::Stop(None);
        }
        if self.active() {
            return Step::Wait;
        }
        match run.state {
            RunState::Approved => self.implement().await,
            RunState::Implementing | RunState::Reviewing => Step::Wait,
            RunState::Validating | RunState::Interrupted => match candidate {
                Some(evidence)
                    if matches!(
                        (run.state, evidence.status),
                        (RunState::Validating, CandidateStatus::Pending)
                            | (RunState::Interrupted, CandidateStatus::Interrupted)
                    ) =>
                {
                    self.validate(evidence.candidate.hash).await
                }
                Some(_) if run.state == RunState::Validating => Step::Wait,
                _ => Step::Stop(Some(format!(
                    "workflow is {}; no candidate can be validated, so the next plan revision is required",
                    words(run.state)
                ))),
            },
            RunState::Failed => {
                let pending = self.state.store.lock().ok().and_then(|store| {
                    crate::candidates::pending_repair(&store, &self.run_id)
                });
                let Some((hash, settings)) = pending else {
                    return Step::Stop(Some(
                        "workflow failed; inspect evidence, then repair or re-plan".into(),
                    ));
                };
                let request = CandidateRequest {
                    candidate_hash: hash,
                    auto_repair: true,
                    provider: settings.provider,
                    model: settings.model,
                };
                match crate::candidates::resume_repair(
                    self.state.clone(),
                    self.run_id.clone(),
                    request,
                )
                .await
                {
                    Ok(_) => Step::Wait,
                    Err(error) if busy(error.0, &error.1) => Step::Wait,
                    Err(error) => {
                        crate::writer::forget_waiting_repair(&self.state, &self.run_id);
                        Step::Stop(Some(format!("automatic repair refused: {}", error.1)))
                    }
                }
            }
            RunState::Reviewed => {
                let Some(evidence) = candidate.filter(|e| e.status == CandidateStatus::Reviewed)
                else {
                    return Step::Stop(Some("reviewed workflow has no reviewed candidate".into()));
                };
                let policy = manifest.map(|m| m.manifest.policy.publish.clone());
                if policy.as_deref() != Some("automatic_pr") {
                    return Step::Stop(Some(format!(
                        "manifest policy publish is {}; publish the reviewed candidate yourself",
                        policy.unwrap_or_else(|| "missing".into())
                    )));
                }
                self.publish(evidence.candidate.hash).await
            }
            other => Step::Stop(Some(format!(
                "workflow is {}; inspect its evidence, then repair or re-plan",
                words(other)
            ))),
        }
    }

    async fn implement(&mut self) -> Step {
        let request = Implement {
            task_id: None,
            provider: self.settings.provider.clone(),
            model: self.settings.model.clone(),
        };
        match crate::writer::implement(
            State(self.state.clone()),
            Path(self.run_id.clone()),
            Some(Json(request)),
        )
        .await
        {
            Ok(_) => Step::Wait,
            Err(error) => {
                if busy(error.status, &error.error) {
                    if !self.queued {
                        self.queued = true;
                        self.event(QUEUED_EVENT, json!({"reason": error.error}));
                    }
                    Step::Wait
                } else {
                    Step::Stop(Some(format!("implementation refused: {}", error.error)))
                }
            }
        }
    }

    async fn validate(&mut self, hash: String) -> Step {
        let request = CandidateRequest {
            candidate_hash: hash,
            auto_repair: true,
            provider: self.settings.provider.clone(),
            model: self.settings.model.clone(),
        };
        match crate::candidates::validate(
            State(self.state.clone()),
            Path(self.run_id.clone()),
            Json(request),
        )
        .await
        {
            Ok(_) => Step::Wait,
            Err(error) if busy(error.0, &error.1) => Step::Wait,
            Err(error) => Step::Stop(Some(format!("validation refused: {}", error.1))),
        }
    }

    async fn publish(&mut self, hash: String) -> Step {
        // A stable key: a restart, or a client that published first under it,
        // replays the one publication instead of duplicating it.
        let short: String = hash
            .strip_prefix("sha256:")
            .unwrap_or(&hash)
            .chars()
            .take(32)
            .collect();
        let request = crate::publication::PublishRequest {
            expected_hash: hash.clone(),
            idempotency_key: format!("hands-off-{short}"),
        };
        let existing = self
            .state
            .store
            .lock()
            .ok()
            .and_then(|store| store.get_publication(&self.run_id, &hash).ok().flatten());
        let result = if let Some(existing) = existing {
            if existing.complete()
                && matches!(
                    existing.publication_state,
                    luuna_domain::PublicationState::PrOpen
                        | luuna_domain::PublicationState::Integrated
                )
            {
                return Step::Stop(None);
            }
            // Another client (or the previous runtime) already initiated this
            // candidate. Retry its intent ledger, never create a second record.
            crate::publication::reconcile(State(self.state.clone()), Path(self.run_id.clone()))
                .await
        } else {
            crate::publication::publish(
                State(self.state.clone()),
                Path(self.run_id.clone()),
                Json(request),
            )
            .await
        };
        match result {
            Ok(_) => Step::Stop(None),
            Err(error) if busy(error.0, &error.1) => {
                if self.pending_publication().as_deref() != Some(&hash) {
                    self.event(
                        PUBLICATION_PENDING,
                        json!({"candidate_hash": hash, "reason": error.1,
                            "next_step": "The runtime will retry publication automatically when the writer slot is free."}),
                    );
                }
                Step::Wait
            }
            Err(error) => Step::Stop(Some(format!("publication refused: {}", error.1))),
        }
    }
}

fn pending_publication(store: &luuna_storage::Store, run_id: &str) -> Option<String> {
    let mut pending = None;
    for event in store.events_after(run_id, 0).ok()? {
        match event.event_type.as_str() {
            PUBLICATION_PENDING => {
                pending = event.payload["candidate_hash"].as_str().map(str::to_owned);
            }
            PUBLICATION_PENDING_CLEARED | STOPPED_EVENT | "publication.requested" => pending = None,
            _ => {}
        }
    }
    pending
}

/// A refusal that only means "not now": the run or its repository writer slot
/// is held by other work, or the runtime's four active runs are in use.
pub(crate) fn busy(status: StatusCode, reason: &str) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::CONFLICT
            && (reason.contains("one writer per repository")
                || reason.contains("already has an active writer")
                || reason.contains("has an active writer")
                || reason.contains("already has active work")
                || reason.contains("has active work")
                || reason.contains("already active")))
}

fn words(state: RunState) -> String {
    serde_json::to_string(&state)
        .unwrap_or_default()
        .trim_matches('"')
        .replace('_', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_slot_refusals_are_waited_out() {
        assert!(busy(
            StatusCode::CONFLICT,
            "repository app already has an active writer; one writer per repository"
        ));
        assert!(busy(
            StatusCode::TOO_MANY_REQUESTS,
            "four runs are already active"
        ));
        assert!(busy(
            StatusCode::CONFLICT,
            "repository app has an active writer; wait for it to settle, then publish"
        ));
        assert!(!busy(
            StatusCode::UNPROCESSABLE_ENTITY,
            "implementation refused: no baseline recorded"
        ));
        assert!(!busy(
            StatusCode::CONFLICT,
            "repository app HEAD a does not descend from the approved base b (history was rewritten or another line of work is checked out); plan again"
        ));
    }
}
