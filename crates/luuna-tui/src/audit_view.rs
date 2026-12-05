//! `lu run audit` (ADR 0099): the runtime's run audit as a terminal report, a phase timeline
//! drawn with bars on the run's own clock, the gates, the issues and the record's integrity.
//! With `--mermaid` only the diagrams the runtime built are printed, ready to paste into any
//! Mermaid renderer (GitHub, an editor preview, `mmdc`).

use crate::format::paint;
use crate::protocol::safe_text;
use serde_json::Value;

const BAR_WIDTH: usize = 32;

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => safe_text(s),
        Value::Null => String::new(),
        other => safe_text(&other.to_string()),
    }
}

pub fn duration(ms: Option<i64>) -> String {
    let Some(ms) = ms else {
        return "–".into();
    };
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

fn tone(outcome: &str) -> Option<&'static str> {
    match outcome {
        "failed" => Some("danger"),
        "warning" | "stopped" => Some("warning"),
        "passed" => Some("success"),
        _ => None,
    }
}

fn mark(outcome: &str) -> &'static str {
    match outcome {
        "failed" => "✗",
        "warning" | "stopped" => "!",
        "passed" => "✓",
        _ => "·",
    }
}

/// One bar: where a phase starts and how long it lasts, scaled to the whole run.
pub fn bar(offset: Option<i64>, length: Option<i64>, total: Option<i64>) -> String {
    let (Some(offset), Some(length), Some(total)) = (offset, length, total) else {
        return " ".repeat(BAR_WIDTH);
    };
    if total <= 0 {
        return format!("█{}", " ".repeat(BAR_WIDTH - 1));
    }
    let scale = |ms: i64| ((ms.max(0) as f64 / total as f64) * BAR_WIDTH as f64) as usize;
    let start = scale(offset).min(BAR_WIDTH - 1);
    let width = scale(length).max(1).min(BAR_WIDTH - start);
    format!(
        "{}{}{}",
        " ".repeat(start),
        "█".repeat(width),
        " ".repeat(BAR_WIDTH - start - width)
    )
}

/// The report `lu run audit` prints.
pub fn format(audit: &Value, colour: bool) -> String {
    if audit.get("view").and_then(Value::as_str) == Some("mermaid") {
        return format!(
            "```mermaid\n{}```\n\n```mermaid\n{}```",
            text(&audit["flow"]),
            text(&audit["gantt"])
        );
    }
    let run = &audit["run"];
    let summary = &audit["summary"];
    let total = audit["duration_ms"].as_i64();
    let mut out = Vec::new();
    out.push(format!(
        "Audit of {} {} · {} · {} · {} events",
        text(&run["kind"]),
        text(&run["id"]),
        paint(
            &text(&run["state"]),
            crate::format::run_tone(run["state"].as_str().unwrap_or_default()),
            colour
        ),
        duration(total),
        audit["event_count"]
    ));
    let integrity = &audit["integrity"];
    if integrity["ok"] == true {
        out.push(format!(
            "Record: {} sequences {}..{}, no gaps, repeats, foreign events or clock regressions",
            paint("whole", Some("success"), colour),
            text(&integrity["first_sequence"]),
            text(&integrity["last_sequence"])
        ));
    } else {
        out.push(format!(
            "Record: {} gaps {} · repeats {} · out of order {} · foreign {} · bad timestamps {} · clock regressions {}",
            paint("NOT WHOLE", Some("danger"), colour),
            text(&integrity["gaps"]),
            integrity["duplicates"],
            integrity["out_of_order"],
            integrity["foreign_events"],
            integrity["unparsable_timestamps"],
            integrity["clock_regressions"]
        ));
    }
    out.push(format!(
        "{} phases · {} gates ({} failed) · {} errors · {} warnings · {} agent sessions",
        summary["phases"],
        summary["gates"],
        summary["failed_gates"],
        summary["errors"],
        summary["warnings"],
        summary["agents"]
    ));

    out.push(String::new());
    out.push("Timeline".into());
    let phases = audit["phases"].as_array().cloned().unwrap_or_default();
    if phases.is_empty() {
        out.push("  No events yet.".into());
    }
    for phase in &phases {
        let outcome = phase["outcome"].as_str().unwrap_or("ok");
        out.push(format!(
            "  {} {:<12} │{}│ {:>8}  {:>4} ev  #{}-{}",
            paint(mark(outcome), tone(outcome), colour),
            text(&phase["name"]),
            paint(
                &bar(
                    phase["offset_ms"].as_i64(),
                    phase["duration_ms"].as_i64(),
                    total
                ),
                tone(outcome),
                colour
            ),
            duration(phase["duration_ms"].as_i64()),
            phase["events"],
            phase["first_sequence"],
            phase["last_sequence"]
        ));
    }
    if audit["phases_truncated"] == true {
        out.push("  … more phases than shown (interleaved run); see lu run events".into());
    }

    let gates = audit["gates"].as_array().cloned().unwrap_or_default();
    if !gates.is_empty() {
        out.push(String::new());
        out.push("Gates".into());
        for gate in &gates {
            let status = gate["status"].as_str().unwrap_or("recorded");
            let note = text(&gate["summary"]);
            out.push(format!(
                "  {} {:<12} {:<9} #{} {}{}",
                paint(mark(status), tone(status), colour),
                text(&gate["gate"]),
                paint(status, tone(status), colour),
                gate["sequence"],
                text(&gate["event"]),
                if note.is_empty() {
                    String::new()
                } else {
                    format!("  {note}")
                }
            ));
        }
    }

    let agents = audit["agents"].as_array().cloned().unwrap_or_default();
    if !agents.is_empty() {
        out.push(String::new());
        out.push("Agent sessions".into());
        for agent in &agents {
            out.push(format!(
                "  {:<9} #{} pid {} {} {} sandbox {}",
                text(&agent["role"]),
                agent["sequence"],
                text(&agent["pid"]),
                text(&agent["provider"]),
                text(&agent["model"]),
                match text(&agent["sandbox"]) {
                    s if s.is_empty() => "not recorded".into(),
                    s => s,
                }
            ));
        }
    }

    let issues = audit["issues"].as_array().cloned().unwrap_or_default();
    if !issues.is_empty() {
        out.push(String::new());
        out.push("Issues".into());
        for issue in &issues {
            let severity = issue["severity"].as_str().unwrap_or("warning");
            out.push(format!(
                "  {} #{} {} {}",
                paint(
                    severity,
                    if severity == "error" {
                        Some("danger")
                    } else {
                        Some("warning")
                    },
                    colour
                ),
                issue["sequence"],
                text(&issue["event"]),
                text(&issue["summary"])
            ));
        }
        if audit["issues_truncated"] == true {
            out.push("  … more issues than shown".into());
        }
    }
    out.push(String::new());
    out.push(format!(
        "Diagrams: lu run audit {} --mermaid · every event: lu run events {}",
        text(&run["id"]),
        text(&run["id"])
    ));
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn audit() -> Value {
        json!({
            "run": {"id": "run-1", "kind": "workflow", "state": "failed"},
            "duration_ms": 100_000,
            "event_count": 4,
            "integrity": {"ok": true, "first_sequence": 1, "last_sequence": 4},
            "summary": {"phases": 2, "gates": 1, "failed_gates": 1, "errors": 1, "warnings": 0, "agents": 0},
            "phases": [
                {"name": "baseline", "outcome": "passed", "offset_ms": 0, "duration_ms": 50_000, "events": 2, "first_sequence": 1, "last_sequence": 2},
                {"name": "validation", "outcome": "failed", "offset_ms": 50_000, "duration_ms": 50_000, "events": 2, "first_sequence": 3, "last_sequence": 4}
            ],
            "gates": [{"gate": "validation", "status": "failed", "sequence": 4, "event": "candidate.validation_finished", "summary": "reason: \u{1b}[31mtests"}],
            "agents": [],
            "issues": [{"severity": "error", "sequence": 4, "event": "candidate.validation_finished", "summary": "reason: tests"}],
            "flow": "flowchart LR\n",
            "gantt": "gantt\n"
        })
    }

    #[test]
    fn the_report_draws_each_phase_on_the_runs_clock() {
        let report = format(&audit(), false);
        assert!(
            report.contains("Audit of workflow run-1 · failed · 1m40s · 4 events"),
            "{report}"
        );
        assert!(
            report.contains("✓ baseline     │████████████████                │"),
            "{report}"
        );
        assert!(
            report.contains("✗ validation   │                ████████████████│"),
            "{report}"
        );
        assert!(report.contains("✗ validation   failed    #4"), "{report}");
        assert!(!report.contains('\u{1b}'), "{report}");
    }

    #[test]
    fn mermaid_view_prints_only_the_diagrams() {
        let mut value = audit();
        value["view"] = json!("mermaid");
        assert_eq!(
            format(&value, false),
            "```mermaid\nflowchart LR\n```\n\n```mermaid\ngantt\n```"
        );
    }

    #[test]
    fn bars_stay_inside_their_width() {
        assert_eq!(bar(Some(0), Some(0), Some(0)).chars().count(), BAR_WIDTH);
        assert_eq!(bar(Some(99), Some(1), Some(100)).chars().count(), BAR_WIDTH);
        assert_eq!(bar(None, None, None).chars().count(), BAR_WIDTH);
        assert_eq!(duration(Some(3_700_000)), "1h01m");
    }
}
