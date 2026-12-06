//! A project's autonomy setting (ADR 0106 point 1, ADR 0107). A person
//! writes it through `PUT /api/v1/projects/{id}/autonomy` with an
//! acknowledgement, and pauses or resumes it through the `pause` and `resume`
//! routes; no other route and no runtime code writes it. The steward reads
//! it through [`current`] and obeys every limit in it.
use crate::{internal, projects::storage_error, ApiError, AppState};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use luuna_domain::{
    valid_policy_acknowledgement, valid_project_id, AutonomyRecord, AutonomySetting,
};
use serde::{Deserialize, Serialize};

/// `GET` view of a project's autonomy setting; revision 0 means none was
/// ever set.
#[derive(Serialize)]
pub struct AutonomyView {
    pub project_id: String,
    pub revision: u64,
    pub hash: Option<String>,
    pub setting: Option<AutonomySetting>,
    pub acknowledged_by: Option<String>,
    pub updated_at: Option<String>,
}

impl AutonomyView {
    fn of(project_id: &str, record: Option<AutonomyRecord>) -> Self {
        match record {
            Some(r) => Self {
                project_id: r.project_id,
                revision: r.revision,
                hash: r.hash,
                setting: r.setting,
                acknowledged_by: Some(r.acknowledged_by),
                updated_at: Some(r.updated_at),
            },
            None => Self {
                project_id: project_id.to_owned(),
                revision: 0,
                hash: None,
                setting: None,
                acknowledged_by: None,
                updated_at: None,
            },
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetAutonomy {
    pub expected_revision: u64,
    /// The person acknowledging the setting; never an agent or a policy.
    pub acknowledged_by: String,
    pub setting: Option<AutonomySetting>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PauseAutonomy {
    /// The person pausing or resuming; never an agent or a policy.
    pub by: String,
    #[serde(default)]
    pub reason: Option<String>,
}

fn unprocessable(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::UNPROCESSABLE_ENTITY, message.into())
}

fn project_not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "project not found".into())
}

/// The project's current setting, `None` when none is set or it was cleared.
/// The steward's only read of it.
pub(crate) fn current(state: &AppState, project_id: &str) -> Option<AutonomySetting> {
    state
        .store
        .lock()
        .ok()?
        .autonomy(project_id)
        .ok()
        .flatten()
        .and_then(|record| record.setting)
}

/// `GET /api/v1/projects/{id}/autonomy`.
pub async fn get_autonomy(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
) -> Result<Json<AutonomyView>, ApiError> {
    if !valid_project_id(&project_id) {
        return Err(project_not_found());
    }
    let store = state.store.lock().map_err(internal)?;
    store
        .get_project(&project_id)
        .map_err(internal)?
        .ok_or_else(project_not_found)?;
    let record = store.autonomy(&project_id).map_err(internal)?;
    Ok(Json(AutonomyView::of(&project_id, record)))
}

/// `PUT /api/v1/projects/{id}/autonomy`: the only way a setting is written,
/// by a person who acknowledges it by name.
pub async fn put_autonomy(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    Json(request): Json<SetAutonomy>,
) -> Result<Json<AutonomyView>, ApiError> {
    if !valid_project_id(&project_id) {
        return Err(project_not_found());
    }
    if !valid_policy_acknowledgement(&request.acknowledged_by) {
        return Err(unprocessable(
            "acknowledged_by must name the person acknowledging the autonomy setting; agents and policies cannot",
        ));
    }
    if let Some(setting) = &request.setting {
        setting
            .validate()
            .map_err(|e| unprocessable(e.to_string()))?;
    }
    let record = {
        let mut store = state.store.lock().map_err(internal)?;
        store
            .set_autonomy(
                &project_id,
                request.expected_revision,
                request.setting,
                &request.acknowledged_by,
            )
            .map_err(storage_error)?
    };
    luuna_storage::write_autonomy_file(&state.config.data_dir, &record).map_err(internal)?;
    crate::steward::ensure(&state, &project_id);
    Ok(Json(AutonomyView::of(&project_id, Some(record))))
}

async fn set_paused(
    state: AppState,
    project_id: String,
    request: PauseAutonomy,
    paused: bool,
) -> Result<Json<AutonomyView>, ApiError> {
    if !valid_project_id(&project_id) {
        return Err(project_not_found());
    }
    if !valid_policy_acknowledgement(&request.by) {
        return Err(unprocessable(
            "by must name the person pausing or resuming autonomy; agents and policies cannot",
        ));
    }
    let record = {
        let mut store = state.store.lock().map_err(internal)?;
        store
            .pause_autonomy(&project_id, paused, &request.by, request.reason.as_deref())
            .map_err(storage_error)?
    };
    luuna_storage::write_autonomy_file(&state.config.data_dir, &record).map_err(internal)?;
    crate::steward::ensure(&state, &project_id);
    Ok(Json(AutonomyView::of(&project_id, Some(record))))
}

/// `POST /api/v1/projects/{id}/autonomy/pause`: stop the steward at once.
/// Needs no expected revision, so a person can always pause.
pub async fn pause_autonomy(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    Json(request): Json<PauseAutonomy>,
) -> Result<Json<AutonomyView>, ApiError> {
    set_paused(state, project_id, request, true).await
}

/// `POST /api/v1/projects/{id}/autonomy/resume`.
pub async fn resume_autonomy(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    Json(request): Json<PauseAutonomy>,
) -> Result<Json<AutonomyView>, ApiError> {
    set_paused(state, project_id, request, false).await
}
