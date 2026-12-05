//! Run audits (ADR 0099): one read-only, derived view of a run that answers "what happened,
//! in what order, how long each part took, which gate passed or failed and is the record
//! whole". It is computed from the run and every one of its durable events on each request
//! and stored nowhere, so it can never disagree with the event log it is built from.
//!
//! The audit adds no authority: gates are read from the events the runtime already records
//! (plan approval, baseline, validation, review, publication, agent sandboxing), never
//! inferred from model text, and the visualizations are Mermaid text that clients render.

use axum::{
    extract::{Path, State},
    Json,
};
use luuna_domain::EventEnvelope;
use luuna_storage::RunRecord;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

use crate::{internal, not_found, ApiError, AppState};

pub const SCHEMA_VERSION: &str = "luuna-run-audit/1";
/// Phases kept in one audit; an interleaved run beyond this is reported `phases_truncated`.
const MAX_PHASES: usize = 200;
/// Issues kept in one audit (the counts stay whole).
const MAX_ISSUES: usize = 200;
/// Characters of a payload summary.
const SUMMARY_CHARS: usize = 240;

/// `GET /api/v1/runs/{id}/audit`.
pub(crate) async fn audit(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let store = state.store.lock().map_err(internal)?;
    let run = store
        .get_run(&id)
        .map_err(internal)?
        .ok_or_else(not_found)?;
    let events = store.events_after(&id, 0).map_err(internal)?;
    drop(store);
    Ok(Json(build(&run, &events)))
}

fn millis(timestamp: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(|t| t.timestamp_millis())
}

/// The phase an event belongs to: the first word of its type, with process bookkeeping
/// folded into the work it serves.
pub fn phase_of(event_type: &str) -> String {
    let head = event_type.split('.').next().unwrap_or(event_type);
    match head {
        "pi" | "agent" | "worktree" | "checkout" | "commit" => "agent".into(),
        "explorer" => "exploration".into(),
        "check" => "checks".into(),
        "candidate" => match event_type {
            "candidate.validation_started"
            | "candidate.validation_finished"
            | "candidate.check_finished" => "validation".into(),
            "candidate.review_finished" => "review".into(),
            "candidate.repair_started" => "repair".into(),
            _ => "candidate".into(),
        },
        other => other.into(),
    }
}

const FAILED_WORDS: &[&str] = &[
    "failed",
    "fail",
    "testing_blocked",
    "failure",
    "error",
    "refused",
    "rejected",
    "blocked",
    "changes_required",
    "budget_exceeded",
    "budget_exhausted",
    "interrupted",
    "invalid",
    "timed_out",
    "timeout",
    "crashed",
    "stage_failed",
    "cleanup_failed",
    "output_rejected",
    "invalidated",
];
const PASSED_WORDS: &[&str] = &[
    "passed",
    "pass",
    "approved",
    "approve",
    "reviewing",
    "reviewed",
    "succeeded",
    "success",
    "completed",
    "ok",
    "valid",
    "on",
    "pushed",
    "pr_opened",
    "integrated",
    "reconciled",
    "accepted",
    "clean",
];

fn word_status(word: &str) -> Option<&'static str> {
    let word = word.to_ascii_lowercase();
    if FAILED_WORDS.contains(&word.as_str()) {
        Some("failed")
    } else if PASSED_WORDS.contains(&word.as_str()) {
        Some("passed")
    } else if matches!(word.as_str(), "off" | "unavailable" | "skipped" | "paused") {
        Some("warning")
    } else if word == "cancelled" || word == "superseded" || word == "dismissed" {
        Some("stopped")
    } else {
        None
    }
}

/// The status an event reports: a payload verdict, state, status, outcome or `passed`
/// first, then the last word of its type.
fn event_status(event: &EventEnvelope) -> Option<&'static str> {
    let payload = &event.payload;
    // A finished review records its verdict under `review`, a finished check its status
    // under `result` (crates/luuna-storage validation, crates/luuna-runtime baselines).
    for (outer, inner) in [
        ("review", "verdict"),
        ("result", "status"),
        ("result", "state"),
    ] {
        if let Some(word) = payload
            .get(outer)
            .and_then(|nested| nested.get(inner))
            .and_then(Value::as_str)
        {
            if let Some(status) = word_status(word) {
                return Some(status);
            }
        }
    }
    for key in ["verdict", "outcome", "status", "state", "result"] {
        if let Some(word) = payload.get(key).and_then(Value::as_str) {
            if let Some(status) = word_status(word) {
                return Some(status);
            }
        }
    }
    if let Some(passed) = payload.get("passed").and_then(Value::as_bool) {
        return Some(if passed { "passed" } else { "failed" });
    }
    let last = event.event_type.rsplit('.').next().unwrap_or_default();
    word_status(last)
}

fn has_warning(event: &EventEnvelope) -> bool {
    event
        .payload
        .get("warning")
        .is_some_and(|w| w.as_str().is_some_and(|s| !s.trim().is_empty()))
}

/// The gate an event decides, if any.
fn gate_of(event_type: &str) -> Option<&'static str> {
    Some(match event_type {
        "plan.approved" | "plan.superseded" => "approval",
        "baseline.finished" => "baseline",
        "candidate.validation_finished" => "validation",
        "candidate.review_finished" => "review",
        "agent.sandbox" => "sandbox",
        "publication.pushed"
        | "publication.pr_opened"
        | "publication.integrated"
        | "publication.failed"
        | "publication.refused" => "publication",
        "explorer.finished" => "explorer",
        "run.completed" | "run.failed" | "run.cancelled" | "run.interrupted" | "run.dismissed" => {
            "outcome"
        }
        _ => return None,
    })
}

/// A short, single-line, bounded summary of what a payload says, for issues and timelines.
/// Only scalar fields named for humans are used; long values are cut.
pub fn summarize(payload: &Value) -> String {
    let mut parts = Vec::new();
    for key in [
        "reason",
        "warning",
        "message",
        "error",
        "verdict",
        "state",
        "status",
        "outcome",
        "stage",
        "budget",
        "check_id",
        "agent",
        "area",
        "repository_id",
    ] {
        match payload.get(key) {
            Some(Value::String(text)) if !text.trim().is_empty() => {
                parts.push(format!("{key}: {}", one_line(text)))
            }
            Some(Value::Number(n)) => parts.push(format!("{key}: {n}")),
            Some(Value::Bool(b)) => parts.push(format!("{key}: {b}")),
            _ => {}
        }
    }
    let mut text = parts.join("; ");
    if text.chars().count() > SUMMARY_CHARS {
        text = text.chars().take(SUMMARY_CHARS - 1).collect::<String>() + "…";
    }
    text
}

fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A Mermaid-safe label: letters, digits and a few separators only.
fn mermaid_label(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | ':' | '/') {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn human_duration(ms: i64) -> String {
    let ms = ms.max(0);
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else if ms < 3_600_000 {
        format!("{}m{:02}s", ms / 60_000, (ms % 60_000) / 1000)
    } else {
        format!("{}h{:02}m", ms / 3_600_000, (ms % 3_600_000) / 60_000)
    }
}

struct Phase {
    name: String,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    started_at: String,
    ended_at: String,
    first_sequence: u64,
    last_sequence: u64,
    events: usize,
    failed: bool,
    warned: bool,
    passed: bool,
}

/// The audit of `run` from its events, in sequence order.
pub fn build(run: &RunRecord, events: &[EventEnvelope]) -> Value {
    let mut sorted: Vec<&EventEnvelope> = events.iter().collect();
    let out_of_order = events
        .windows(2)
        .filter(|w| w[1].sequence <= w[0].sequence)
        .count();
    sorted.sort_by_key(|e| e.sequence);

    // Integrity: sequences are 1.. without gaps or repeats.
    let mut gaps = Vec::new();
    let mut duplicates = 0usize;
    let mut expected = 1u64;
    for event in &sorted {
        if event.sequence < expected {
            duplicates += 1;
            continue;
        }
        if event.sequence > expected {
            gaps.push(json!([expected, event.sequence - 1]));
        }
        expected = event.sequence + 1;
    }
    let foreign = sorted.iter().filter(|e| e.run_id != run.id).count();
    let unparsable = sorted
        .iter()
        .filter(|e| millis(&e.timestamp).is_none())
        .count();
    let mut clock_regressions = 0usize;
    let mut last_ms: Option<i64> = None;
    for event in &sorted {
        if let Some(ms) = millis(&event.timestamp) {
            if last_ms.is_some_and(|last| ms < last) {
                clock_regressions += 1;
            }
            last_ms = Some(last_ms.map_or(ms, |l| l.max(ms)));
        }
    }

    let origin = sorted
        .iter()
        .find_map(|e| millis(&e.timestamp))
        .or_else(|| millis(&run.created_at));
    let end = sorted
        .iter()
        .rev()
        .find_map(|e| millis(&e.timestamp))
        .or_else(|| millis(&run.updated_at));

    // Phases: consecutive events of the same phase.
    let mut phases: Vec<Phase> = Vec::new();
    let mut truncated = false;
    let mut type_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut issues = Vec::new();
    let mut issue_counts = (0u64, 0u64);
    let mut gates = Vec::new();
    let mut agents = Vec::new();
    for event in &sorted {
        *type_counts.entry(event.event_type.clone()).or_default() += 1;
        let name = phase_of(&event.event_type);
        let ms = millis(&event.timestamp);
        let status = event_status(event);
        let warned = has_warning(event);
        let new_phase = phases.last().is_none_or(|p| p.name != name);
        if new_phase {
            if phases.len() >= MAX_PHASES {
                truncated = true;
            } else {
                phases.push(Phase {
                    name: name.clone(),
                    start_ms: ms,
                    end_ms: ms,
                    started_at: event.timestamp.clone(),
                    ended_at: event.timestamp.clone(),
                    first_sequence: event.sequence,
                    last_sequence: event.sequence,
                    events: 0,
                    failed: false,
                    warned: false,
                    passed: false,
                });
            }
        }
        // Once a phase could not be kept, no kept phase is extended: a later event of the
        // last kept phase's name is not part of it.
        if let Some(phase) = phases.last_mut().filter(|p| p.name == name && !truncated) {
            phase.events += 1;
            phase.last_sequence = event.sequence;
            phase.ended_at = event.timestamp.clone();
            if ms.is_some() {
                phase.end_ms = ms;
                phase.start_ms = phase.start_ms.or(ms);
            }
            phase.failed |= status == Some("failed");
            phase.warned |= warned || status == Some("warning");
            phase.passed |= status == Some("passed");
        }

        if let Some(gate) = gate_of(&event.event_type) {
            gates.push(json!({
                "gate": gate,
                "status": status.unwrap_or("recorded"),
                "event": event.event_type,
                "sequence": event.sequence,
                "at": event.timestamp,
                "summary": summarize(&event.payload),
            }));
        }
        if luuna_storage::PI_STARTS.contains(&event.event_type.as_str()) {
            agents.push(json!({
                "role": match event.event_type.as_str() {
                    "review.started" => "reviewer",
                    "explorer.started" => "explorer",
                    _ => "writer",
                },
                "sequence": event.sequence,
                "at": event.timestamp,
                "pid": event.payload.get("pid").cloned().unwrap_or(Value::Null),
                "provider": event.payload.get("provider").cloned().unwrap_or(Value::Null),
                "model": event.payload.get("model").cloned().unwrap_or(Value::Null),
                "sandbox": event.payload.get("sandbox").and_then(|s| s.get("status")).cloned().unwrap_or(Value::Null),
            }));
        }
        let severity = if status == Some("failed") {
            Some("error")
        } else if warned || status == Some("warning") {
            Some("warning")
        } else {
            None
        };
        if let Some(severity) = severity {
            if severity == "error" {
                issue_counts.0 += 1;
            } else {
                issue_counts.1 += 1;
            }
            if issues.len() < MAX_ISSUES {
                issues.push(json!({
                    "severity": severity,
                    "event": event.event_type,
                    "phase": name,
                    "sequence": event.sequence,
                    "at": event.timestamp,
                    "summary": summarize(&event.payload),
                }));
            }
        }
    }

    let phase_values: Vec<Value> = phases
        .iter()
        .map(|p| {
            let duration = match (p.start_ms, p.end_ms) {
                (Some(s), Some(e)) => Some(e - s),
                _ => None,
            };
            let offset = match (origin, p.start_ms) {
                (Some(o), Some(s)) => Some(s - o),
                _ => None,
            };
            json!({
                "name": p.name,
                "outcome": if p.failed { "failed" } else if p.warned { "warning" } else if p.passed { "passed" } else { "ok" },
                "started_at": p.started_at,
                "ended_at": p.ended_at,
                "offset_ms": offset,
                "duration_ms": duration,
                "first_sequence": p.first_sequence,
                "last_sequence": p.last_sequence,
                "events": p.events,
            })
        })
        .collect();

    let kind = run
        .metadata
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("run")
        .to_string();
    let state = serde_json::to_value(run.state).unwrap_or(Value::Null);
    let duration_ms = match (origin, end) {
        (Some(o), Some(e)) => Some(e - o),
        _ => None,
    };
    let integrity_ok = gaps.is_empty()
        && duplicates == 0
        && foreign == 0
        && unparsable == 0
        && clock_regressions == 0;
    let failed_gates = gates.iter().filter(|g| g["status"] == "failed").count();

    let mut counts = Map::new();
    for (k, v) in type_counts {
        counts.insert(k, json!(v));
    }
    json!({
        "schema_version": SCHEMA_VERSION,
        "run": {
            "id": run.id,
            "project_id": run.project_id,
            "kind": kind,
            "state": state,
            "revision": run.revision,
            "created_at": run.created_at,
            "updated_at": run.updated_at,
        },
        "duration_ms": duration_ms,
        "event_count": sorted.len(),
        "integrity": {
            "ok": integrity_ok,
            "first_sequence": sorted.first().map(|e| e.sequence),
            "last_sequence": sorted.last().map(|e| e.sequence),
            "gaps": gaps,
            "duplicates": duplicates,
            "out_of_order": out_of_order,
            "foreign_events": foreign,
            "unparsable_timestamps": unparsable,
            "clock_regressions": clock_regressions,
        },
        "summary": {
            "phases": phase_values.len(),
            "gates": gates.len(),
            "failed_gates": failed_gates,
            "errors": issue_counts.0,
            "warnings": issue_counts.1,
            "agents": agents.len(),
        },
        "phases": phase_values,
        "phases_truncated": truncated,
        "gates": gates,
        "agents": agents,
        "issues": issues,
        "issues_truncated": (issue_counts.0 + issue_counts.1) as usize > MAX_ISSUES,
        "event_types": counts,
        "flow": flow_chart(&run.id, &kind, &phases),
        "gantt": gantt(&run.id, &phases, origin),
    })
}

/// A Mermaid flowchart of the phases in order, failures red and warnings amber.
fn flow_chart(run_id: &str, kind: &str, phases: &[Phase]) -> String {
    let mut out = String::from("flowchart LR\n");
    out.push_str(&format!(
        "  start([\"{} {}\"])\n",
        mermaid_label(kind),
        mermaid_label(run_id)
    ));
    let mut previous = "start".to_string();
    for (i, p) in phases.iter().enumerate() {
        let id = format!("p{i}");
        let duration = match (p.start_ms, p.end_ms) {
            (Some(s), Some(e)) => format!(" · {}", human_duration(e - s)),
            _ => String::new(),
        };
        out.push_str(&format!(
            "  {id}[\"{}<br/>{} events{}\"]\n",
            mermaid_label(&p.name),
            p.events,
            duration
        ));
        out.push_str(&format!("  {previous} --> {id}\n"));
        let class = if p.failed {
            "failed"
        } else if p.warned {
            "warning"
        } else {
            "ok"
        };
        out.push_str(&format!("  class {id} {class}\n"));
        previous = id;
    }
    out.push_str("  classDef ok fill:#e8f5e9,stroke:#2e7d32\n");
    out.push_str("  classDef warning fill:#fff8e1,stroke:#f9a825\n");
    out.push_str("  classDef failed fill:#ffebee,stroke:#c62828\n");
    out
}

/// A Mermaid gantt of the phases on the run's own clock (milliseconds from its first event).
fn gantt(run_id: &str, phases: &[Phase], origin: Option<i64>) -> String {
    let mut out = format!(
        "gantt\n  title Run {}\n  dateFormat x\n  axisFormat %M:%S\n",
        mermaid_label(run_id)
    );
    let Some(origin) = origin else {
        return out;
    };
    out.push_str("  section phases\n");
    for (i, p) in phases.iter().enumerate() {
        let (Some(s), Some(e)) = (p.start_ms, p.end_ms) else {
            continue;
        };
        let tag = if p.failed {
            "crit, "
        } else if p.warned {
            "active, "
        } else {
            ""
        };
        // Mermaid needs a visible bar: at least one millisecond.
        let end = (e - origin).max(s - origin + 1);
        out.push_str(&format!(
            "  {} :{tag}p{i}, {}, {}\n",
            mermaid_label(&p.name),
            s - origin,
            end
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use luuna_domain::RunState;

    fn event(sequence: u64, at: &str, event_type: &str, payload: Value) -> EventEnvelope {
        EventEnvelope {
            schema_version: "1".into(),
            event_id: format!("e{sequence}"),
            sequence,
            timestamp: at.into(),
            project_id: "p".into(),
            run_id: "run-1".into(),
            event_type: event_type.into(),
            payload,
        }
    }

    fn run() -> RunRecord {
        RunRecord {
            id: "run-1".into(),
            project_id: "p".into(),
            state: RunState::Failed,
            revision: 3,
            metadata: json!({"kind": "workflow"}),
            created_at: "2026-12-05T10:00:00Z".into(),
            updated_at: "2026-12-05T10:05:00Z".into(),
        }
    }

    fn sample() -> Vec<EventEnvelope> {
        vec![
            event(1, "2026-12-05T10:00:00Z", "run.created", json!({})),
            event(
                2,
                "2026-12-05T10:00:01Z",
                "plan.approved",
                json!({"by": "human:dev"}),
            ),
            event(3, "2026-12-05T10:00:02Z", "baseline.started", json!({})),
            event(
                4,
                "2026-12-05T10:00:12Z",
                "baseline.finished",
                json!({"state": "passed"}),
            ),
            event(
                5,
                "2026-12-05T10:00:13Z",
                "agent.sandbox",
                json!({"status": "off", "warning": "no sandbox here"}),
            ),
            event(
                6,
                "2026-12-05T10:00:14Z",
                "pi.spawned",
                json!({"pid": 42, "provider": "x", "model": "m"}),
            ),
            event(
                7,
                "2026-12-05T10:01:14Z",
                "candidate.validation_started",
                json!({}),
            ),
            event(
                8,
                "2026-12-05T10:02:14Z",
                "candidate.validation_finished",
                json!({"passed": false, "reason": "check \u{1b}[31mtests failed"}),
            ),
            event(
                9,
                "2026-12-05T10:02:15Z",
                "run.failed",
                json!({"reason": "validation failed"}),
            ),
        ]
    }

    #[test]
    fn a_failed_check_result_is_an_issue() {
        let events = vec![event(
            1,
            "2026-12-05T10:00:00Z",
            "check.finished",
            json!({"result": {"status": "failed", "check_id": "test"}}),
        )];
        let audit = build(&run(), &events);
        assert_eq!(audit["phases"][0]["outcome"], "failed");
        assert_eq!(audit["summary"]["errors"], 1);
    }

    #[test]
    fn review_and_validation_events_are_read_as_the_storage_records_them() {
        let events = vec![
            event(
                1,
                "2026-12-05T10:00:00Z",
                "candidate.validation_finished",
                json!({"candidate_hash": "h", "reason": null, "state": "reviewing"}),
            ),
            event(
                2,
                "2026-12-05T10:00:01Z",
                "candidate.review_finished",
                json!({"review": {"verdict": "changes_required"}, "state": "reviewed"}),
            ),
            event(
                3,
                "2026-12-05T10:00:02Z",
                "candidate.validation_finished",
                json!({"reason": "blocked", "state": "testing_blocked"}),
            ),
        ];
        let audit = build(&run(), &events);
        let statuses: Vec<&str> = audit["gates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["status"].as_str().unwrap())
            .collect();
        assert_eq!(statuses, ["passed", "failed", "failed"]);
        assert_eq!(audit["phases"][1]["outcome"], "failed");
    }

    #[test]
    fn phases_gates_and_issues_follow_the_events() {
        let audit = build(&run(), &sample());
        assert_eq!(audit["schema_version"], SCHEMA_VERSION);
        assert_eq!(audit["event_count"], 9);
        assert_eq!(audit["duration_ms"], 135_000);
        assert_eq!(audit["integrity"]["ok"], true);
        let names: Vec<&str> = audit["phases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["run", "plan", "baseline", "agent", "validation", "run"]
        );
        assert_eq!(audit["phases"][2]["duration_ms"], 10_000);
        assert_eq!(audit["phases"][2]["outcome"], "passed");
        assert_eq!(audit["phases"][3]["outcome"], "warning");
        assert_eq!(audit["phases"][4]["outcome"], "failed");
        let gates: Vec<(&str, &str)> = audit["gates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| (g["gate"].as_str().unwrap(), g["status"].as_str().unwrap()))
            .collect();
        assert_eq!(
            gates,
            [
                ("approval", "passed"),
                ("baseline", "passed"),
                ("sandbox", "warning"),
                ("validation", "failed"),
                ("outcome", "failed")
            ]
        );
        assert_eq!(audit["summary"]["failed_gates"], 2);
        assert_eq!(audit["summary"]["errors"], 2);
        assert_eq!(audit["summary"]["warnings"], 1);
        assert_eq!(audit["agents"][0]["role"], "writer");
        assert_eq!(audit["agents"][0]["pid"], 42);
        // Control characters never reach a summary.
        let summary = audit["issues"][1]["summary"].as_str().unwrap();
        assert!(!summary.contains('\u{1b}'), "{summary}");
        assert!(audit["flow"].as_str().unwrap().starts_with("flowchart LR"));
        assert!(audit["flow"].as_str().unwrap().contains("class p4 failed"));
        assert!(audit["gantt"]
            .as_str()
            .unwrap()
            .contains("baseline :p2, 2000, 12000"));
        assert!(audit["gantt"].as_str().unwrap().contains(":crit, p4"));
    }

    #[test]
    fn integrity_reports_gaps_duplicates_and_foreign_events() {
        let mut events = sample();
        events.remove(3);
        let mut dup = events[0].clone();
        dup.event_id = "dup".into();
        events.push(dup);
        events[1].run_id = "other".into();
        events[2].timestamp = "yesterday".into();
        let audit = build(&run(), &events);
        let integrity = &audit["integrity"];
        assert_eq!(integrity["ok"], false);
        assert_eq!(integrity["gaps"], json!([[4, 4]]));
        assert_eq!(integrity["duplicates"], 1);
        assert_eq!(integrity["foreign_events"], 1);
        assert_eq!(integrity["unparsable_timestamps"], 1);
        assert_eq!(integrity["out_of_order"], 1);
    }

    #[test]
    fn an_empty_run_has_an_empty_audit() {
        let audit = build(&run(), &[]);
        assert_eq!(audit["event_count"], 0);
        assert_eq!(audit["phases"], json!([]));
        assert_eq!(audit["integrity"]["ok"], true);
        assert_eq!(audit["duration_ms"], 300_000);
    }

    #[test]
    fn mermaid_labels_drop_anything_that_could_break_the_diagram() {
        assert_eq!(mermaid_label("a\"]-->x[\"b"), "a  -- x  b");
        assert_eq!(human_duration(61_500), "1m01s");
        assert_eq!(phase_of("check.output"), "checks");
        assert_eq!(phase_of("candidate.review_finished"), "review");
    }

    #[test]
    fn interleaved_runs_are_bounded() {
        let events: Vec<_> = (1..=500u64)
            .map(|i| {
                event(
                    i,
                    "2026-12-05T10:00:00Z",
                    if i % 2 == 0 {
                        "check.output"
                    } else {
                        "pi.response"
                    },
                    json!({}),
                )
            })
            .collect();
        let audit = build(&run(), &events);
        assert_eq!(audit["phases"].as_array().unwrap().len(), MAX_PHASES);
        assert_eq!(audit["phases_truncated"], true);
        let last = &audit["phases"][MAX_PHASES - 1];
        assert_eq!(last["events"], 1);
        assert_eq!(last["last_sequence"], MAX_PHASES as u64);
        assert_eq!(audit["event_count"], 500);
    }
}
