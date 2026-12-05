//! A project's tickets as a board. Reads come from the Missions store; every change is a
//! Missions command (`update`, `create`, `close`, `reopen`), exactly what `lu tickets` does.
use crate::board::{same_name, Board, Card, Column};
use crate::project::Project;
use crate::{fail, Result};
use luuna_missions::command::{self, Invocation};
use luuna_missions::store::Store;
use luuna_missions::Ticket;
use std::collections::BTreeMap;

/// Columns and the Missions status each stands for.
pub const COLUMNS: [(&str, &str); 3] = [
    ("Open", "open"),
    ("In progress", "in_progress"),
    ("Closed", "closed"),
];

/// How many closed tickets a board shows by default (the most recently updated).
pub const CLOSED_SHOWN: usize = 20;

/// Every ticket with an id.
pub fn read(project: &Project) -> Result<Vec<Ticket>> {
    let store = Store::open(project.missions())
        .map_err(|e| crate::Error(format!("{}: {e}", project.name)))?;
    let mut tickets = store
        .read_tickets()
        .map_err(|e| crate::Error(format!("{}: {e}", project.name)))?;
    tickets.retain(|t| !t.id.is_empty());
    Ok(tickets)
}

/// The project's board. `closed_limit` caps the Closed column (None shows every one).
pub fn board(project: &Project, closed_limit: Option<usize>) -> Result<Board> {
    let tickets = read(project)?;
    let mut columns: Vec<Column> = COLUMNS
        .iter()
        .map(|(name, _)| Column {
            name: (*name).into(),
            cards: Vec::new(),
            hidden: 0,
        })
        .collect();
    let mut sorted: Vec<&Ticket> = tickets.iter().collect();
    // Most urgent first; the newest first among equals. Closed: the newest first.
    sorted.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then(b.updated_at.cmp(&a.updated_at))
    });
    for t in &sorted {
        let at = COLUMNS
            .iter()
            .position(|(_, s)| *s == t.status)
            .unwrap_or(0);
        let mut tags = t.labels.clone().unwrap_or_default();
        tags.retain(|l| !l.is_empty());
        columns[at].cards.push(Card {
            id: t.id.clone(),
            title: t.title.clone(),
            done: t.status == "closed",
            priority: t.priority,
            kind: t.ticket_type.clone(),
            assignee: t.assignee.clone(),
            tags,
        });
    }
    let updated: BTreeMap<&str, &str> = tickets
        .iter()
        .map(|t| (t.id.as_str(), t.updated_at.as_str()))
        .collect();
    let closed = &mut columns[2];
    closed
        .cards
        .sort_by(|a, b| updated.get(b.id.as_str()).cmp(&updated.get(a.id.as_str())));
    if let Some(limit) = closed_limit {
        if closed.cards.len() > limit {
            closed.hidden = closed.cards.len() - limit;
            closed.cards.truncate(limit);
        }
    }
    Ok(Board {
        project: project.name.clone(),
        root: project.root.clone(),
        file: project.board_file(),
        columns,
    })
}

/// The Missions status a column name means, if any.
pub fn status_of(column: &str) -> Option<&'static str> {
    COLUMNS
        .iter()
        .find(|(name, status)| same_name(name, column) || same_name(status, column))
        .map(|(_, status)| *status)
}

fn need_status(column: &str) -> Result<&'static str> {
    status_of(column).map_or_else(
        || {
            fail(format!(
                "there is no column {column}: use Open, In progress or Closed"
            ))
        },
        Ok,
    )
}

/// Runs one Missions command in the project's store and returns its stdout.
pub fn missions(
    project: &Project,
    args: &[&str],
    env: &BTreeMap<String, String>,
) -> Result<String> {
    let invocation = Invocation::new(&project.root, args.iter().copied())
        .with_env(env.clone())
        .with_store_dir(project.missions());
    let outcome = command::run(&invocation).map_err(|e| crate::Error(e.to_string()))?;
    if outcome.exit_code != 0 {
        let mut message = String::from_utf8_lossy(&outcome.stderr).trim().to_string();
        if message.is_empty() {
            message = String::from_utf8_lossy(&outcome.stdout).trim().to_string();
        }
        return fail(format!(
            "tickets {}: {message}",
            args.first().copied().unwrap_or("")
        ));
    }
    Ok(String::from_utf8_lossy(&outcome.stdout).into_owned())
}

/// Moves a ticket to the status `status` ("open", "in_progress" or "closed").
pub fn set_status(
    project: &Project,
    ticket: &Ticket,
    status: &str,
    env: &BTreeMap<String, String>,
) -> Result<()> {
    if ticket.status == status {
        return Ok(());
    }
    if status == "closed" {
        missions(project, &["close", &ticket.id], env)?;
    } else {
        // Leaving closed clears the close reason and time (Missions `update`).
        missions(project, &["update", &ticket.id, "--status", status], env)?;
    }
    Ok(())
}

pub fn find<'a>(tickets: &'a [Ticket], id: &str) -> Result<&'a Ticket> {
    tickets
        .iter()
        .find(|t| t.id == id)
        .map_or_else(|| fail(format!("no ticket {id} in this project")), Ok)
}

pub fn move_to(
    project: &Project,
    id: &str,
    column: &str,
    env: &BTreeMap<String, String>,
) -> Result<()> {
    let status = need_status(column)?;
    let tickets = read(project)?;
    set_status(project, find(&tickets, id)?, status, env)
}

/// Files a new ticket in `column`; returns its id.
pub fn add(
    project: &Project,
    column: &str,
    title: &str,
    env: &BTreeMap<String, String>,
) -> Result<String> {
    let status = need_status(column)?;
    let out = missions(
        project,
        &["create", &format!("--title={title}"), "--json"],
        env,
    )?;
    let id = serde_json::from_str::<serde_json::Value>(out.trim())
        .ok()
        .and_then(|v| v.get("id").and_then(|i| i.as_str()).map(str::to_string))
        .map_or_else(|| fail(format!("tickets create gave no id: {out}")), Ok)?;
    if status != "open" {
        let tickets = read(project)?;
        set_status(project, find(&tickets, &id)?, status, env)?;
    }
    Ok(id)
}

pub fn rename(
    project: &Project,
    id: &str,
    title: &str,
    env: &BTreeMap<String, String>,
) -> Result<()> {
    // `--title=` keeps a title that starts with "--" from reading as a flag.
    missions(project, &["update", id, &format!("--title={title}")], env).map(|_| ())
}
