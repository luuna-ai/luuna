//! A restart is a recorded runtime action (luuna-fe51). Restarts to load
//! credentials or a new build used to be a bare stop from whichever session
//! did it, with nothing saying who asked, why, which runs were in flight or
//! which build ran before and after.
//!
//! `POST /api/v1/runtime/restart` records `runtime.restart_requested` with
//! the reason, who asked, the build identity that is stopping and the runs in
//! flight (they resume after the restart, ADR 0105), then stops the runtime
//! in the orderly way, writer drain included (ADR 0004). Whoever started the
//! runtime starts it again (`lu restart` does). Every start records
//! `runtime.started` with the build it runs: after a recorded request it
//! names that request (`restart_of`) and carries its reason and the build
//! identity before and after, so a restart leaves a pair. A start after an
//! unrecorded stop names the previous start's build instead.
//!
//! A baseline running in the developer checkout refuses the restart unless
//! it is forced: rebuilding the runtime usually means building in a checkout,
//! and interrupting the baseline leaves its evidence unfinished.
//!
//! The records are runtime-wide, not a run's, so they live in an append-only
//! JSON Lines file in the data directory rather than in a run's events.
use crate::{internal, recover, ApiError, AppState};
use axum::{extract::State, http::StatusCode, Json};
use chrono::{SecondsFormat, Utc};
use luuna_domain::RunState;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::Ordering::SeqCst,
};

/// The runtime's own event log, in the data directory.
pub const LOG: &str = "runtime-events.jsonl";
pub const RESTART_REQUESTED: &str = "runtime.restart_requested";
pub const STARTED: &str = "runtime.started";
/// The most events `GET /api/v1/runtime/events` returns, newest last.
const LISTED: usize = 100;
const MAX_REASON_BYTES: usize = 1000;
const MAX_REQUESTER_BYTES: usize = 200;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestartRequest {
    #[serde(default)]
    pub reason: String,
    /// Who asks; `lu restart` sends `--as`, else the login name.
    #[serde(default)]
    pub requested_by: Option<String>,
    /// Restart even while a baseline runs in the developer checkout.
    #[serde(default)]
    pub force: bool,
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn build_identity() -> &'static str {
    env!("LUUNA_BUILD_IDENTITY")
}

fn log_path(data_dir: &Path) -> PathBuf {
    data_dir.join(LOG)
}

/// Append one event to the log, flushed to disk before it is reported. A
/// record a crash cut short (no final newline) is ended first, so it stays
/// a line of its own that [`read_log`] skips and the new event is kept.
fn append(data_dir: &Path, event_type: &str, payload: Value) -> std::io::Result<Value> {
    let event = json!({
        "event_id": uuid::Uuid::new_v4().to_string(),
        "type": event_type,
        "timestamp": now(),
        "payload": payload,
    });
    let path = log_path(data_dir);
    let torn = match fs::File::open(&path) {
        Ok(mut file) => {
            let length = file.metadata()?.len();
            if length == 0 {
                false
            } else {
                let mut last = [0u8; 1];
                file.seek(SeekFrom::End(-1))?;
                file.read_exact(&mut last)?;
                last[0] != b'\n'
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    let mut line = Vec::new();
    if torn {
        line.push(b'\n');
    }
    line.extend(serde_json::to_vec(&event).map_err(std::io::Error::other)?);
    line.push(b'\n');
    file.write_all(&line)?;
    file.sync_data()?;
    Ok(event)
}

/// Every event in the log, oldest first. A line that does not parse (a
/// write cut short by a crash, even mid-character) is skipped.
pub fn read_log(data_dir: &Path) -> std::io::Result<Vec<Value>> {
    let bytes = match fs::read(log_path(data_dir)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    Ok(bytes
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter(Value::is_object)
        .collect())
}

/// Record `runtime.started` for a runtime that just opened its data
/// directory. Called once per opened runtime ([`crate::router`] and the
/// service); a failure is logged and never stops the start.
pub(crate) fn record_start(state: &AppState) {
    let data_dir = &state.config.data_dir;
    let events = read_log(data_dir).unwrap_or_else(|error| {
        eprintln!("luuna-runtime: cannot read {LOG}: {error}");
        Vec::new()
    });
    let build = build_identity();
    let mut payload = json!({
        "build_identity": build,
        "pid": std::process::id(),
        "restart_of": null,
        // Where this runtime keeps its data, so `lu restart` starts the next
        // one on the same folder whatever directory it is run from.
        "data_dir": data_dir.display().to_string(),
        // And how long it waits for writers when it stops, so `lu restart`
        // waits that long for it, whatever the shell's own settings say.
        "writer_drain_seconds": state.writer_drain().as_secs(),
        // And how many writers may share a repository (luuna-553b), so
        // `lu restart` keeps that limit too.
        "writers_per_repository": state.writers_per_repository(),
    });
    // The newest request with no start after it is the restart this start
    // completes; a start after an unrecorded stop names the previous build.
    match events
        .iter()
        .rev()
        .find(|event| event["type"] == RESTART_REQUESTED || event["type"] == STARTED)
    {
        Some(request) if request["type"] == RESTART_REQUESTED => {
            let asked = &request["payload"];
            let before = asked["build_identity"].clone();
            payload["restart_of"] = request["event_id"].clone();
            payload["reason"] = asked["reason"].clone();
            payload["requested_by"] = asked["requested_by"].clone();
            payload["requested_at"] = request["timestamp"].clone();
            payload["build_changed"] = json!(before.as_str() != Some(build));
            payload["build_identity_before"] = before;
            payload["in_flight"] = asked["in_flight"].clone();
        }
        Some(previous) => {
            let before = previous["payload"]["build_identity"].clone();
            payload["build_changed"] = json!(before.as_str() != Some(build));
            payload["previous_build_identity"] = before;
        }
        None => {}
    }
    match append(data_dir, STARTED, payload) {
        Ok(event) => {
            if event["payload"]["restart_of"].is_string() {
                eprintln!(
                    "luuna-runtime: restarted ({}); build {}",
                    event["payload"]["reason"].as_str().unwrap_or_default(),
                    if event["payload"]["build_changed"] == true {
                        "changed"
                    } else {
                        "unchanged"
                    }
                );
            }
        }
        Err(error) => eprintln!("luuna-runtime: cannot record {STARTED} in {LOG}: {error}"),
    }
}

/// The runtime's own events, newest last (at most [`LISTED`]).
pub async fn events(State(state): State<AppState>) -> Result<Json<Vec<Value>>, ApiError> {
    let mut events = read_log(&state.config.data_dir).map_err(internal)?;
    let skip = events.len().saturating_sub(LISTED);
    events.drain(..skip);
    Ok(Json(events))
}

fn refused(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::UNPROCESSABLE_ENTITY, message.into())
}

/// `POST /api/v1/runtime/restart`: record the request, then stop in the
/// orderly way. Like `POST /api/v1/shutdown` it does not wait for request
/// capacity or admission (see `dispatch`), so it answers 503 itself once a
/// stop has begun.
pub async fn restart(
    State(state): State<AppState>,
    Json(request): Json<RestartRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let reason = request.reason.trim().to_owned();
    if reason.is_empty() {
        return Err(refused("name the reason for the restart"));
    }
    if reason.len() > MAX_REASON_BYTES {
        return Err(refused(format!(
            "the reason is {} bytes; at most {MAX_REASON_BYTES} are accepted",
            reason.len()
        )));
    }
    let requested_by = request
        .requested_by
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty());
    if requested_by
        .as_ref()
        .is_some_and(|name| name.len() > MAX_REQUESTER_BYTES)
    {
        return Err(refused(format!(
            "the requester's name is longer than {MAX_REQUESTER_BYTES} bytes"
        )));
    }
    // Hold admission while deciding: every admitted mutation (a baseline
    // start among them) has finished and none can start, so no baseline can
    // slip in between the check and the stop. A refusal reopens admission.
    let admission = state.admission.clone();
    let write = admission.write();
    tokio::pin!(write);
    let guard = tokio::time::timeout(crate::ADMISSION_DRAIN, write.as_mut())
        .await
        .ok();
    if state.shutting_down() {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "runtime is shutting down".into(),
        ));
    }
    if guard.is_none() && !request.force {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "requests that change runtime state are still running; try the restart again shortly, or force it".into(),
        ));
    }
    let (in_flight, checkout_baselines) = in_flight(&state)?;
    if !checkout_baselines.is_empty() && !request.force {
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!(
                "baseline run(s) {} are running in the developer checkout; wait for them to settle, cancel them, or restart with force (lu restart --force) to interrupt them",
                checkout_baselines.join(", ")
            ),
        ));
    }
    // One recorded restart per runtime: a request racing this one, before
    // admission closes and `shutting_down` is set, is refused here.
    if state
        .restart_requested
        .compare_exchange(false, true, SeqCst, SeqCst)
        .is_err()
    {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "runtime is shutting down".into(),
        ));
    }
    let writer_drain = state.writer_drain().as_secs();
    let event = append(
        &state.config.data_dir,
        RESTART_REQUESTED,
        json!({
            "reason": reason,
            "requested_by": requested_by,
            "force": request.force,
            "build_identity": build_identity(),
            "pid": std::process::id(),
            "in_flight": in_flight,
            "checkout_baselines": checkout_baselines,
            "writer_drain_seconds": writer_drain,
        }),
    )
    .map_err(|error| {
        state.restart_requested.store(false, SeqCst);
        internal(error)
    })?;
    eprintln!(
        "luuna-runtime: restart requested{}: {reason}",
        requested_by
            .as_deref()
            .map(|name| format!(" by {name}"))
            .unwrap_or_default()
    );
    // The same stop as `POST /api/v1/shutdown`: admission is closed before
    // the answer, so a client that saw 202 can never start new work.
    state.shutting_down.store(true, SeqCst);
    drop(guard);
    state.request_shutdown();
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "status": "restarting",
            "event_id": event["event_id"],
            "build_identity": build_identity(),
            "in_flight": event["payload"]["in_flight"],
            "writer_drain_seconds": writer_drain,
        })),
    ))
}

/// The runs this runtime owns a worker for, and the baselines among them
/// that run (or may yet run) in the developer checkout: a baseline that has
/// not recorded where its checks run counts, since it may.
fn in_flight(state: &AppState) -> Result<(Vec<Value>, Vec<String>), ApiError> {
    let mut owned: Vec<String> = recover(&state.active).keys().cloned().collect();
    owned.sort();
    let store = state.store.lock().map_err(internal)?;
    let mut runs = Vec::new();
    let mut checkout_baselines = Vec::new();
    for run_id in owned {
        let Some(run) = store.get_run(&run_id).map_err(internal)? else {
            continue;
        };
        if run.state.is_terminal() {
            continue;
        }
        let kind = run.metadata["kind"].clone();
        if kind == "baseline" && run.state != RunState::Interrupted {
            let checkout = store
                .events_after(&run_id, 0)
                .map_err(internal)?
                .into_iter()
                .find(|event| event.event_type == "baseline.started")
                .map(|event| event.payload["checkout"]["kind"].clone());
            if checkout
                .as_ref()
                .is_none_or(|kind| kind == "developer_checkout")
            {
                checkout_baselines.push(run_id.clone());
            }
        }
        runs.push(json!({
            "run_id": run.id,
            "project_id": run.project_id,
            "state": run.state,
            "kind": kind,
        }));
    }
    Ok((runs, checkout_baselines))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_cut_short_by_a_crash_does_not_swallow_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        append(dir.path(), STARTED, json!({"n": 1})).unwrap();
        // A crash mid-write: no newline, and a character cut in half.
        let mut torn = br#"{"type":"runtime.restart_requested","payload":{"reason":"caf"#.to_vec();
        torn.push(0xc3);
        fs::OpenOptions::new()
            .append(true)
            .open(log_path(dir.path()))
            .unwrap()
            .write_all(&torn)
            .unwrap();
        append(dir.path(), STARTED, json!({"n": 2})).unwrap();
        let events = read_log(dir.path()).unwrap();
        let kept: Vec<&Value> = events.iter().map(|e| &e["payload"]["n"]).collect();
        assert_eq!(kept, [&json!(1), &json!(2)], "{events:?}");
    }
}
