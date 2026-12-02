//! Read-only projections of authoritative state for Home and the Kanban board (formerly
//! packages/api-client/src/projections.ts, which the desktop still renders): nothing here decides
//! anything, and the runtime's run state is the only source of a column (for a waiting plan,
//! together with the ticket revision it was made for: ADR 0083).
use crate::failures::Failure;
use crate::js::J;

fn type_error() -> Failure {
    Failure::type_error()
}

/// `value.key` where `value` must not be null or undefined.
fn field<'a>(value: &'a J, key: &str) -> Result<&'a J, Failure> {
    if value.nullish() {
        Err(type_error())
    } else {
        Ok(value.get(key))
    }
}

fn items(value: &J) -> Result<&[J], Failure> {
    value.as_arr().map(|v| v.as_slice()).ok_or_else(type_error)
}

pub const BOARD_COLUMNS: [(&str, &str, &str); 8] = [
    ("backlog", "Backlog", "Tickets without a plan revision."),
    ("testing_prerequisite", "Testing prerequisite", "Repositories whose latest baseline shows no usable testing setup (the runtime offers a testing-setup ticket), and workflows blocked by a check that could not run (testing_blocked)."),
    ("plan", "Discovery / plan", "Workflows in discovery or exploration (discovered, exploring, queued, running), and settled workflows whose next step is the next plan revision (completed, failed, cancelled, interrupted), and stale plans made for an earlier ticket revision (plan_ready, approved)."),
    ("approval", "Approval", "Plan revisions waiting for the developer's exact-hash approval (plan_ready)."),
    ("implementation", "Implementation", "Approved plans and running writers (approved, implementing)."),
    ("checks", "Checks", "Candidates whose required checks run or wait to run (validating)."),
    ("review", "Review", "Independent review in progress, or a review that did not pass and waits for a repair or a new revision (reviewing, paused)."),
    ("prs", "PRs", "Reviewed candidates; publishing and merging stay with the developer (reviewed)."),
];

pub const BOARD_NOTE: &str = "This board is a projection of the runtime's recorded run states. Cards are read-only and open the ticket's own panel; dragging a card is not implemented, because moving a card can never bypass a validation gate or an approval.";

fn run_column(state: &J) -> Option<&'static str> {
    Some(match state.as_str()? {
        "queued" | "running" | "discovered" | "exploring" | "completed" | "failed"
        | "cancelled" | "interrupted" => "plan",
        "testing_blocked" => "testing_prerequisite",
        "plan_ready" => "approval",
        "approved" | "implementing" => "implementation",
        "validating" => "checks",
        "reviewing" | "paused" => "review",
        "reviewed" => "prs",
        _ => return None,
    })
}

/// What a person does next with a board card, short enough for a card's width (owner
/// feedback E3). The runtime still decides whether each step is allowed; `g` opens the
/// card's run and `p` its plan form, both from the board.
pub fn next_step(card: &serde_json::Value) -> &'static str {
    if card["kind"].as_str() == Some("prerequisite") {
        return "Next: set up tests";
    }
    // A closed ticket is planned again only after it is reopened (ADR 0082).
    if card["status"].as_str() == Some("closed") {
        return "Closed: reopen first";
    }
    if card["stale"].as_bool() == Some(true) {
        return "Stale: plan again (p)";
    }
    match card["state"].as_str() {
        None => "Next: plan it (p)",
        Some("queued" | "running" | "discovered" | "exploring") => "Working: g follows",
        Some("plan_ready") => "Next: approve plan (g)",
        Some("approved") => "Next: implement (g)",
        Some("implementing") => "Writing: g follows",
        Some("validating") => "Next: validate (g)",
        Some("reviewing") => "Reviewing: g follows",
        Some("paused") => "Next: repair (g)",
        Some("reviewed") => "Next: open the PR (g)",
        Some("testing_blocked") => "Next: fix the check (g)",
        Some("completed" | "failed" | "cancelled" | "interrupted") => "Next: plan again (p)",
        Some(_) => "Enter: the ticket",
    }
}

/// JavaScript `a > b` for the two values compared here (timestamps as strings).
fn greater(a: &J, b: &J) -> bool {
    match (a, b) {
        (J::Str(x), J::Str(y)) => {
            x.encode_utf16().cmp(y.encode_utf16()) == std::cmp::Ordering::Greater
        }
        _ => {
            let (x, y) = (a.to_number(), b.to_number());
            x > y
        }
    }
}

fn plan_revision(run: &J) -> Result<f64, Failure> {
    let value = field(run, "metadata").and_then(|m| field(m, "plan_revision"))?;
    Ok(if value.nullish() {
        0.0
    } else {
        value.to_number()
    })
}

/// The workflow run of a ticket's latest plan revision, if any.
pub fn latest_workflow<'a>(ticket: &J, runs: &'a [J]) -> Result<Option<&'a J>, Failure> {
    let mut latest: Option<&J> = None;
    let ticket_id = field(ticket, "id")?;
    for run in runs {
        let metadata = field(run, "metadata")?;
        if field(metadata, "kind")?.as_str() != Some("workflow")
            || field(metadata, "ticket_id")? != ticket_id
        {
            continue;
        }
        let revision = plan_revision(run)?;
        let seen = match latest {
            Some(l) => plan_revision(l)?,
            None => -1.0,
        };
        let newer = match latest {
            None => true,
            Some(l) => {
                revision > seen
                    || (revision == seen
                        && greater(field(run, "updated_at")?, field(l, "updated_at")?))
            }
        };
        if newer {
            latest = Some(run);
        }
    }
    Ok(latest)
}

/// Whether a ticket's Missions record is closed (ADR 0082). Home and the board leave these out
/// unless asked.
pub fn is_closed_ticket(ticket: &J) -> bool {
    ticket.get("status").as_str() == Some("closed")
}

/// A waiting plan (plan_ready, approved) made for an earlier revision of its ticket than the
/// current one (ADR 0083); an exact port of `isStalePlan` in packages/api-client.
fn stale_plan(run: &J, ticket: &J) -> Result<bool, Failure> {
    let waiting = matches!(
        field(run, "state")?.as_str(),
        Some("plan_ready" | "approved")
    );
    let planned = field(run, "metadata")?.get("ticket_revision");
    let current = field(ticket, "revision")?;
    Ok(waiting && matches!((planned, current), (J::Num(a), J::Num(b)) if a != b))
}

/// Every ticket that is not closed as a card in the column of its latest workflow's state, plus
/// one card per offer.
pub fn board_projection(projects: &[J], tickets: &[J], runs: &[J]) -> Result<J, Failure> {
    board_projection_with(projects, tickets, runs, false)
}

/// The board, with closed tickets too when `include_closed` (`board --closed`, ADR 0082).
pub fn board_projection_with(
    projects: &[J],
    tickets: &[J],
    runs: &[J],
    include_closed: bool,
) -> Result<J, Failure> {
    let mut cards: Vec<J> = Vec::new();
    for view in projects {
        let prerequisites = field(view, "prerequisites")?;
        let list = if prerequisites.nullish() {
            &[][..]
        } else {
            items(prerequisites)?
        };
        for prerequisite in list {
            let repository = field(prerequisite, "repository_id")?;
            cards.push(crate::obj![
                ("column", "testing_prerequisite"),
                ("kind", "prerequisite"),
                ("project_id", field(field(view, "project")?, "id")?.clone()),
                (
                    "title",
                    format!("Testing setup needed for {}", repository.js())
                ),
                ("repository_id", repository.clone()),
                ("reason", field(prerequisite, "reason")?.clone()),
            ]);
        }
    }
    for ticket in tickets {
        if !include_closed && is_closed_ticket(ticket) {
            continue;
        }
        let run = latest_workflow(ticket, runs)?;
        let stale = match run {
            Some(run) => stale_plan(run, ticket)?,
            None => false,
        };
        let column = match run {
            Some(_) if stale => J::str("plan"),
            Some(run) => run_column(field(run, "state")?)
                .map(J::from)
                .unwrap_or(J::Undefined),
            None => J::str("backlog"),
        };
        let mut card = crate::obj![
            ("column", column),
            ("kind", "ticket"),
            ("project_id", field(ticket, "project_id")?.clone()),
            ("title", field(ticket, "title")?.clone()),
            ("ticket_id", field(ticket, "id")?.clone()),
            ("ticket_revision", field(ticket, "revision")?.clone()),
        ];
        let purpose = field(ticket, "purpose")?;
        if purpose.truthy() && purpose.as_str() != Some("feature") {
            card.set("purpose", purpose.clone());
        }
        // Type, priority, labels and status appear only when they differ
        // from the defaults (task, P2, none, open), as the ticket record
        // itself omits them.
        for key in ["type", "priority", "labels", "status"] {
            let value = ticket.get(key);
            let open = key == "status" && value.as_str() == Some("open");
            if !value.nullish() && !open {
                card.set(key, value.clone());
            }
        }
        if let Some(run) = run {
            card.set("run_id", field(run, "id")?.clone())
                .set("state", field(run, "state")?.clone())
                .set("plan_revision", J::Num(plan_revision(run)?));
        }
        if stale {
            card.set("stale", J::Bool(true));
        }
        cards.push(card);
    }
    let columns = BOARD_COLUMNS
        .iter()
        .map(|(id, title, description)| {
            crate::obj![
                (
                    "column",
                    crate::obj![
                        ("id", *id),
                        ("title", *title),
                        ("description", *description)
                    ]
                ),
                (
                    "cards",
                    J::Arr(
                        cards
                            .iter()
                            .filter(|card| card.get("column").as_str() == Some(id))
                            .cloned()
                            .collect()
                    )
                ),
            ]
        })
        .collect::<Vec<_>>();
    Ok(crate::obj![
        ("columns", J::Arr(columns)),
        ("note", BOARD_NOTE)
    ])
}

const BLOCKING: [&str; 4] = ["failed", "paused", "interrupted", "testing_blocked"];
const SETTLED: [&str; 5] = [
    "completed",
    "failed",
    "cancelled",
    "interrupted",
    "reviewed",
];

/// Projects with their validation health and the blockers waiting on the developer.
/// `baselines` and `tickets` are per project, in the order of `projects`. Closed tickets are
/// neither counted nor shown as blockers.
pub fn home_summary(
    projects: &[J],
    baselines: &[(String, J)],
    tickets: &[(String, J)],
    runs: &[J],
) -> Result<J, Failure> {
    home_summary_with(projects, baselines, tickets, runs, false)
}

/// Home, counting closed tickets and their blockers too when `include_closed` (`home --closed`,
/// ADR 0082).
pub fn home_summary_with(
    projects: &[J],
    baselines: &[(String, J)],
    tickets: &[(String, J)],
    runs: &[J],
    include_closed: bool,
) -> Result<J, Failure> {
    let lookup =
        |list: &[(String, J)], id: &str| list.iter().find(|(k, _)| k == id).map(|(_, v)| v.clone());
    let mut out_projects = Vec::new();
    let mut blockers = Vec::new();
    let mut dismissed = 0usize;
    for view in projects {
        let project = field(view, "project")?;
        let id = field(project, "id")?.clone();
        let id_text = id.js();
        let repositories = items(field(view, "repositories")?)?;
        let repository_ids: Vec<J> = repositories
            .iter()
            .map(|r| field(r, "repository_id").cloned())
            .collect::<Result<_, _>>()?;
        let recorded = lookup(baselines, &id_text).unwrap_or(J::Arr(Vec::new()));
        let recorded = items(&recorded)?.to_vec();
        // The runtime lists baselines newest first (storage rowid DESC).
        let mut latest: Vec<Option<J>> = Vec::new();
        for repository in &repository_ids {
            let mut found = None;
            for baseline in &recorded {
                if field(field(baseline, "identity")?, "repository_id")? == repository {
                    found = Some(baseline.clone());
                    break;
                }
            }
            latest.push(found);
        }
        let prerequisites_value = field(view, "prerequisites")?;
        let prerequisites: Vec<J> = if prerequisites_value.nullish() {
            Vec::new()
        } else {
            items(prerequisites_value)?.to_vec()
        };
        let project_tickets = lookup(tickets, &id_text).unwrap_or(J::Arr(Vec::new()));
        let project_tickets: Vec<J> = items(&project_tickets)?
            .iter()
            .filter(|ticket| include_closed || !is_closed_ticket(ticket))
            .cloned()
            .collect();
        let mut workflows = Vec::new();
        for run in runs {
            if field(run, "project_id")? == &id
                && field(field(run, "metadata")?, "kind")?.as_str() == Some("workflow")
            {
                workflows.push(run.clone());
            }
        }
        let mut repository_rows = Vec::new();
        for (index, repository) in repositories.iter().enumerate() {
            let baseline = match &latest[index] {
                Some(b) => {
                    let mut summary = crate::obj![
                        ("run_id", field(b, "run_id")?.clone()),
                        ("status", field(b, "status")?.clone()),
                        ("manifest_revision", field(b, "manifest_revision")?.clone()),
                        ("commit", field(field(b, "identity")?, "commit")?.clone()),
                    ];
                    let reason = field(b, "reason")?;
                    if reason.truthy() {
                        summary.set("reason", reason.clone());
                    }
                    summary
                }
                None => J::Null,
            };
            let mut prerequisite = J::Null;
            for offer in &prerequisites {
                if field(offer, "repository_id")? == &repository_ids[index] {
                    prerequisite = offer.clone();
                    break;
                }
            }
            repository_rows.push(crate::obj![
                ("repository_id", repository_ids[index].clone()),
                ("local_path", field(repository, "local_path")?.clone()),
                ("baseline", baseline),
                ("prerequisite", prerequisite),
            ]);
        }
        let mut active = 0usize;
        for run in &workflows {
            if !SETTLED.contains(&field(run, "state")?.js().as_str()) {
                active += 1;
            }
        }
        let manifest = field(view, "manifest")?;
        let manifest_hash = if manifest.nullish() {
            J::Null
        } else {
            manifest.get("hash").or(&J::Null).clone()
        };
        out_projects.push(crate::obj![
            ("id", id.clone()),
            ("name", field(project, "name")?.clone()),
            ("revision", field(project, "revision")?.clone()),
            ("manifest_hash", manifest_hash),
            ("repositories", J::Arr(repository_rows)),
            ("tickets", project_tickets.len()),
            ("active_workflows", active),
        ]);
        for prerequisite in &prerequisites {
            let repository = field(prerequisite, "repository_id")?;
            blockers.push(crate::obj![
                ("kind", "prerequisite"),
                ("project_id", id.clone()),
                (
                    "title",
                    format!("Testing setup needed for {}", repository.js())
                ),
                ("detail", field(prerequisite, "reason")?.clone()),
                ("repository_id", repository.clone()),
            ]);
        }
        for ticket in &project_tickets {
            let Some(run) = latest_workflow(ticket, &workflows)? else {
                continue;
            };
            let state = field(run, "state")?;
            if !BLOCKING.contains(&state.js().as_str()) {
                continue;
            }
            if is_dismissed(run) {
                dismissed += 1;
                continue;
            }
            let revision = field(field(run, "metadata")?, "plan_revision")?;
            let revision = if revision.nullish() {
                "?".to_string()
            } else {
                revision.js()
            };
            blockers.push(crate::obj![
                ("kind", "workflow"),
                ("project_id", id.clone()),
                ("title", field(ticket, "title")?.clone()),
                (
                    "detail",
                    format!(
                        "workflow {} (plan r{revision}) is {}",
                        field(run, "id")?.js(),
                        state.js().replace('_', " ")
                    )
                ),
                ("run_id", field(run, "id")?.clone()),
                ("state", state.clone()),
                ("ticket_id", field(ticket, "id")?.clone()),
                (
                    "next",
                    blocker_next(&state.js(), &crate::refs::short_id(&field(run, "id")?.js()))
                ),
            ]);
        }
    }
    Ok(crate::obj![
        ("projects", J::Arr(out_projects)),
        ("blockers", J::Arr(blockers)),
        ("dismissed", dismissed)
    ])
}

/// Whether the developer dismissed this run in exactly its current stop (ADR 0075): the
/// dismissal names the state and revision it covers, so a run that moves on and stops again
/// is shown again.
pub fn is_dismissed(run: &J) -> bool {
    let dismissed = run.get("metadata").get("dismissed");
    dismissed.truthy()
        && dismissed.get("state") == run.get("state")
        && dismissed.get("revision").to_number() == run.get("revision").to_number()
}

/// What a stopped workflow's developer can do: the way forward, then how to set it aside.
/// Nothing here waits: every other ticket and project stays usable (ADR 0075).
pub fn blocker_next(state: &str, run: &str) -> String {
    let forward = match state {
        "paused" => "Repair it (g on the ticket) or plan the ticket again (p)",
        "testing_blocked" => "Fix the check (g on the ticket) or plan the ticket again (p)",
        _ => "Plan the ticket again (p)",
    };
    format!("{forward}, or hide this with: dismiss {run}. Everything else stays usable.")
}

/// The newest recorded reason in a page of a run's events, skipping the dismissal itself. The
/// page's order does not matter: the event with the highest sequence wins (a `before` page comes
/// back in ascending order). Used to say why a workflow stopped; empty when none was recorded.
pub fn stop_reason(events: &J) -> String {
    let Some(events) = events.as_arr() else {
        return String::new();
    };
    let mut newest: Option<(f64, String)> = None;
    for event in events {
        if event.get("type").as_str() == Some("run.dismissed") {
            continue;
        }
        let Some(reason) = event.get("payload").get("reason").as_str() else {
            continue;
        };
        if reason.trim().is_empty() {
            continue;
        }
        let sequence = event.get("sequence").to_number();
        if newest.as_ref().is_none_or(|(seen, _)| sequence > *seen) {
            newest = Some((sequence, reason.trim().to_string()));
        }
    }
    newest.map(|(_, reason)| reason).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_uses_the_newest_baseline_including_a_new_failure_after_a_pass() {
        let project = crate::js::parse(r#"{"project":{"id":"p","name":"P","revision":1},"repositories":[{"repository_id":"app","local_path":"/app"}],"manifest":null}"#).unwrap();
        for (new_status, old_status) in [("passed", "blocked"), ("failed", "passed")] {
            let baseline = |run: &str, status: &str, repository: &str| {
                crate::obj![
                    ("run_id", run),
                    ("status", status),
                    ("manifest_revision", 1usize),
                    (
                        "identity",
                        crate::obj![("repository_id", repository), ("commit", "commit")]
                    )
                ]
            };
            let summary = home_summary(
                std::slice::from_ref(&project),
                &[(
                    "p".into(),
                    J::Arr(vec![
                        baseline("other", "blocked", "other"),
                        baseline("new", new_status, "app"),
                        baseline("old", old_status, "app"),
                    ]),
                )],
                &[],
                &[],
            )
            .unwrap();
            let chosen = summary
                .get("projects")
                .at(0)
                .get("repositories")
                .at(0)
                .get("baseline");
            assert_eq!(chosen.get("run_id").as_str(), Some("new"));
            assert_eq!(chosen.get("status").as_str(), Some(new_status));
        }
    }
}

#[cfg(test)]
mod dismissal_tests {
    use super::*;

    fn ticket() -> J {
        crate::js::parse(r#"{"id":"t1","project_id":"p","title":"Approve increment 4"}"#).unwrap()
    }
    fn run(state: &str, revision: u64, dismissed: Option<(&str, u64)>) -> J {
        let dismissed = dismissed
            .map(|(s, r)| format!(r#","dismissed":{{"state":"{s}","revision":{r},"at":"x"}}"#))
            .unwrap_or_default();
        crate::js::parse(&format!(
            r#"{{"id":"workflow-168dd248-3e11-4931-9007-ad96c6aa29ad","project_id":"p","state":"{state}","revision":{revision},"updated_at":"1","metadata":{{"kind":"workflow","ticket_id":"t1","plan_revision":4{dismissed}}}}}"#
        ))
        .unwrap()
    }
    fn summary(runs: &[J]) -> J {
        let project = crate::js::parse(
            r#"{"project":{"id":"p","name":"P","revision":1},"repositories":[],"manifest":null}"#,
        )
        .unwrap();
        home_summary(
            std::slice::from_ref(&project),
            &[("p".into(), J::Arr(vec![]))],
            &[("p".into(), J::Arr(vec![ticket()]))],
            runs,
        )
        .unwrap()
    }

    /// ADR 0075: a stopped workflow names the way forward and how to set it aside.
    #[test]
    fn a_failed_workflow_says_what_to_do_next() {
        let home = summary(&[run("failed", 7, None)]);
        let blocker = home.get("blockers").at(0);
        assert_eq!(blocker.get("state").as_str(), Some("failed"));
        let next = blocker.get("next").js();
        assert!(next.contains("Plan the ticket again (p)"), "{next}");
        assert!(next.contains("dismiss 168dd248"), "{next}");
        assert_eq!(home.get("dismissed").to_number(), 0.0);
    }

    /// A dismissal covers exactly the stop it was made in: the same state and revision.
    #[test]
    fn a_dismissed_stop_is_hidden_until_the_run_stops_again() {
        let home = summary(&[run("failed", 7, Some(("failed", 7)))]);
        assert_eq!(home.get("blockers").as_arr().unwrap().len(), 0);
        assert_eq!(home.get("dismissed").to_number(), 1.0);
        for moved_on in [
            run("failed", 9, Some(("failed", 7))),
            run("paused", 7, Some(("failed", 7))),
        ] {
            let home = summary(&[moved_on]);
            assert_eq!(home.get("blockers").as_arr().unwrap().len(), 1);
            assert_eq!(home.get("dismissed").to_number(), 0.0);
        }
    }

    #[test]
    fn the_stop_reason_is_the_newest_recorded_one() {
        // A `before` page comes back in ascending sequence order.
        let events = crate::js::parse(r#"[{"sequence":3,"type":"run.paused","payload":{"reason":"review deadline exceeded"}},{"sequence":7,"type":"run.failed","payload":{"reason":" writer settled without changing any file "}},{"sequence":8,"type":"run.dismissed","payload":{"state":"failed"}}]"#).unwrap();
        assert_eq!(
            stop_reason(&events),
            "writer settled without changing any file"
        );
        assert_eq!(stop_reason(&J::Null), "");
        assert!(crate::failures::next_step(&stop_reason(&events), None)
            .contains("paths the change needs"));
    }
}

#[cfg(test)]
mod next_step_tests {
    use super::*;

    #[test]
    fn every_board_state_names_a_short_next_step() {
        let states = [
            "queued",
            "running",
            "discovered",
            "exploring",
            "plan_ready",
            "approved",
            "implementing",
            "validating",
            "reviewing",
            "paused",
            "reviewed",
            "testing_blocked",
            "completed",
            "failed",
            "cancelled",
            "interrupted",
        ];
        for state in states {
            let step = next_step(&serde_json::json!({"kind": "ticket", "state": state}));
            assert!(step.chars().count() <= 24, "{state}: {step}");
            assert_ne!(step, "Enter: the ticket", "{state}");
        }
        assert_eq!(
            next_step(&serde_json::json!({"kind": "ticket"})),
            "Next: plan it (p)"
        );
        assert_eq!(
            next_step(&serde_json::json!({"kind": "prerequisite"})),
            "Next: set up tests"
        );
    }
}

#[cfg(test)]
mod stale_tests {
    use super::*;

    fn ticket(revision: u64) -> J {
        crate::js::parse(&format!(
            r#"{{"id":"t1","project_id":"p","title":"Greeting","revision":{revision}}}"#
        ))
        .unwrap()
    }
    fn run(state: &str, planned: Option<u64>) -> J {
        let planned = planned
            .map(|r| format!(r#","ticket_revision":{r}"#))
            .unwrap_or_default();
        crate::js::parse(&format!(
            r#"{{"id":"run-1","project_id":"p","state":"{state}","revision":2,"updated_at":"1","metadata":{{"kind":"workflow","ticket_id":"t1","plan_revision":1{planned}}}}}"#
        ))
        .unwrap()
    }
    fn card(board: &J, column: &str) -> Option<J> {
        board
            .get("columns")
            .as_arr()
            .unwrap()
            .iter()
            .find(|entry| entry.get("column").get("id").as_str() == Some(column))
            .and_then(|entry| entry.get("cards").as_arr().unwrap().first().cloned())
    }
    fn board(state: &str, planned: Option<u64>, current: u64) -> J {
        board_projection(&[], &[ticket(current)], &[run(state, planned)]).unwrap()
    }

    #[test]
    fn a_plan_for_an_earlier_ticket_revision_is_stale_and_waits_for_a_new_plan() {
        for state in ["approved", "plan_ready"] {
            let stale = board(state, Some(1), 2);
            let card = card(&stale, "plan").unwrap_or_else(|| panic!("{state} not in plan"));
            assert_eq!(card.get("stale").to_serde(), serde_json::json!(true));
            assert_eq!(card.get("state").as_str(), Some(state));
            assert_eq!(next_step(&card.to_serde()), "Stale: plan again (p)");
            let text = crate::format::format_board(&stale, false).unwrap();
            assert!(
                text.contains("stale: the ticket changed after this plan"),
                "{text}"
            );
        }
        for (state, planned, column) in [
            ("approved", Some(2), "implementation"),
            ("approved", None, "implementation"),
            ("implementing", Some(1), "implementation"),
        ] {
            let current = board(state, planned, 2);
            let card = card(&current, column).unwrap_or_else(|| panic!("{state} not in {column}"));
            assert!(card.get("stale").nullish(), "{state} {planned:?}");
            assert!(!crate::format::format_board(&current, false)
                .unwrap()
                .contains("stale: the ticket changed"));
        }
        let cancelled = board("cancelled", Some(1), 2);
        let card = card(&cancelled, "plan").unwrap();
        assert!(card.get("stale").nullish());
    }
}
