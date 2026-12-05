//! A project's tickets as a board. Reads come from the Missions store; every change is a
//! Missions command (`update`, `create`, `close`), so it is exactly what `lu tickets` does.
use crate::board::{same_name, Board, Card, Column, Shape};
use crate::links::Link;
use crate::{fail, Result};
use luuna_missions::command::{self, Invocation};
use luuna_missions::store::Store;
use std::collections::BTreeMap;

/// Columns and the Missions status each stands for.
pub const COLUMNS: [(&str, &str); 3] = [
    ("Open", "open"),
    ("In progress", "in_progress"),
    ("Closed", "closed"),
];

/// How many closed tickets a board shows by default (the most recently updated).
pub const CLOSED_SHOWN: usize = 20;

fn store(link: &Link) -> Result<Store> {
    Store::open(link.path.join(".luuna").join("missions"))
        .map_err(|e| crate::Error(format!("{}: {e}", link.name)))
}

/// The link's tickets board. `closed_limit` caps the Closed column (None shows every one).
pub fn board(link: &Link, closed_limit: Option<usize>) -> Result<Board> {
    let id = format!("{}:tickets", link.name);
    let tickets = store(link)?
        .read_tickets()
        .map_err(|e| crate::Error(format!("{}: {e}", link.name)))?;
    let file = link
        .path
        .join(".luuna")
        .join("missions")
        .join("issues.jsonl");
    let mut columns: Vec<Column> = COLUMNS
        .iter()
        .map(|(name, _)| Column {
            name: (*name).into(),
            cards: Vec::new(),
            hidden: 0,
        })
        .collect();
    let mut sorted: Vec<_> = tickets.iter().filter(|t| !t.id.is_empty()).collect();
    // Most urgent first; the newest first among equals.
    sorted.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then(b.updated_at.cmp(&a.updated_at))
    });
    for t in sorted {
        let at = COLUMNS
            .iter()
            .position(|(_, s)| *s == t.status)
            .unwrap_or(0);
        let mut tags = t.labels.clone().unwrap_or_default();
        tags.retain(|l| !l.is_empty());
        columns[at].cards.push(Card {
            id: format!("{id}#{}", t.id),
            title: t.title.clone(),
            done: t.status == "closed",
            file: file.clone(),
            line: 0,
            tags,
            due: None,
            ticket: Some(t.id.clone()),
            priority: Some(t.priority),
            kind: Some(t.ticket_type.clone()).filter(|k| !k.is_empty()),
            assignee: Some(t.assignee.clone()).filter(|a| !a.is_empty()),
            body: String::new(),
        });
    }
    if let Some(limit) = closed_limit {
        let closed = &mut columns[2];
        closed.cards.sort_by(|a, b| {
            let when = |c: &Card| {
                tickets
                    .iter()
                    .find(|t| Some(&t.id) == c.ticket.as_ref())
                    .map(|t| t.updated_at.clone())
            };
            when(b).cmp(&when(a))
        });
        if closed.cards.len() > limit {
            closed.hidden = closed.cards.len() - limit;
            closed.cards.truncate(limit);
        }
    }
    Ok(Board {
        id,
        link: link.name.clone(),
        name: format!("{} tickets", link.name),
        shape: Shape::Tickets,
        path: link.path.join(".luuna").join("missions"),
        columns,
    })
}

/// The Missions status a column name means.
pub fn status_of(column: &str) -> Result<&'static str> {
    COLUMNS
        .iter()
        .find(|(name, status)| same_name(name, column) || same_name(status, column))
        .map(|(_, status)| *status)
        .map_or_else(
            || {
                fail(format!(
                    "tickets have no column {column}: use Open, In progress or Closed"
                ))
            },
            Ok,
        )
}

/// Runs one Missions command in the link's store and returns its stdout.
pub fn missions(link: &Link, args: &[&str], env: &BTreeMap<String, String>) -> Result<String> {
    let invocation = Invocation::new(&link.path, args.iter().copied())
        .with_env(env.clone())
        .with_store_dir(link.path.join(".luuna").join("missions"));
    let outcome = command::run(&invocation).map_err(|e| crate::Error(e.to_string()))?;
    if outcome.exit_code != 0 {
        let message = String::from_utf8_lossy(&outcome.stderr).trim().to_string();
        let message = if message.is_empty() {
            String::from_utf8_lossy(&outcome.stdout).trim().to_string()
        } else {
            message
        };
        return fail(format!(
            "tickets {}: {message}",
            args.first().copied().unwrap_or("")
        ));
    }
    Ok(String::from_utf8_lossy(&outcome.stdout).into_owned())
}

pub fn move_to(
    link: &Link,
    ticket: &str,
    column: &str,
    env: &BTreeMap<String, String>,
) -> Result<()> {
    let status = status_of(column)?;
    if status == "closed" {
        missions(link, &["close", ticket], env)?;
    } else {
        missions(link, &["update", ticket, "--status", status], env)?;
    }
    Ok(())
}

/// Files a new ticket in `column`; returns its id.
pub fn add(
    link: &Link,
    column: &str,
    title: &str,
    env: &BTreeMap<String, String>,
) -> Result<String> {
    let status = status_of(column)?;
    if status == "closed" {
        return fail("a new ticket cannot start closed");
    }
    let out = missions(link, &["create", "--title", title, "--json"], env)?;
    let id = serde_json::from_str::<serde_json::Value>(out.trim())
        .ok()
        .and_then(|v| v.get("id").and_then(|i| i.as_str()).map(str::to_string))
        .map_or_else(|| fail(format!("tickets create gave no id: {out}")), Ok)?;
    if status != "open" {
        missions(link, &["update", &id, "--status", status], env)?;
    }
    Ok(id)
}

pub fn rename(
    link: &Link,
    ticket: &str,
    title: &str,
    env: &BTreeMap<String, String>,
) -> Result<()> {
    missions(link, &["update", ticket, "--title", title], env).map(|_| ())
}
