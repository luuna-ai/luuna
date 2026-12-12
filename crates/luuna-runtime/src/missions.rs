//! The Missions CLI owns ticket intent. SQLite retains only a revision-aware
//! projection and a durable delivery reservation for uncertain external writes.
//! Imported stores are never read: this module uses the explicitly enabled
//! project's private component workspace exclusively. The projection carries
//! the record's status (ADR 0082), and a ticket is closed and reopened through
//! its Missions record, never in SQLite.
use crate::{integrations, internal, projects::storage_error, ApiError, AppState};
use axum::http::StatusCode;
use luuna_domain::{
    Ticket, TicketSource, TicketStatus, TicketType, DEFAULT_TICKET_PRIORITY, RESERVED_LABEL_PREFIX,
};
use luuna_storage::{MissionsBinding, TicketRevision};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn conflict(message: &str) -> ApiError {
    ApiError(StatusCode::CONFLICT, message.into())
}
fn unavailable() -> ApiError {
    ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "Missions refused the request; check the project store before retrying".into(),
    )
}
/// A refusal Missions explained keeps its reason, so a client can show the
/// repair (for example `lu tickets doctor --fix`) instead of a bare refusal.
fn refused(error: luuna_components::ComponentError) -> ApiError {
    match error {
        luuna_components::ComponentError::Missions(reason) => ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("Missions refused the request: {reason}"),
        ),
        _ => unavailable(),
    }
}
fn malformed() -> ApiError {
    ApiError(StatusCode::UNPROCESSABLE_ENTITY, "Missions ticket metadata is invalid; restore its Luuna intent envelope before reconciliation".into())
}
/// The description of a bound issue is no longer the ticket's envelope, for
/// example after it was rewritten outside Luuna; it names its repair
/// (luuna-31d3).
fn invalid_envelope(ticket_id: &str) -> ApiError {
    ApiError(
        StatusCode::UNPROCESSABLE_ENTITY,
        format!(
            "Missions ticket metadata is invalid: the issue's description is no longer the Luuna intent envelope of ticket {ticket_id}; restore it with `lu tickets reconcile {ticket_id} --restore-envelope` (a plain-text description becomes the ticket's intent)"
        ),
    )
}

/// Stored as ordinary compatible Missions description text. Unknown imported
/// issues are never automatically interpreted or loaded into an agent context.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    luuna_ticket_schema: u32,
    ticket_id: String,
    project_id: String,
    intent: String,
    acceptance_criteria: Vec<String>,
    repository_ids: Vec<String>,
}
impl Intent {
    fn from_ticket(ticket: &Ticket) -> Self {
        Self {
            luuna_ticket_schema: 1,
            ticket_id: ticket.id.clone(),
            project_id: ticket.project_id.clone(),
            intent: ticket.intent.clone(),
            acceptance_criteria: ticket.acceptance_criteria.clone(),
            repository_ids: ticket.repository_ids.clone(),
        }
    }
}

async fn call(state: &AppState, project: &str, args: &[String]) -> Result<Value, ApiError> {
    call_checked(state, project, args)
        .await
        .map_err(|(error, _)| error)
}

/// `call`, also saying whether a failure is definite: Missions refused the
/// command and wrote nothing (`ComponentError::Missions` from the managed
/// call). Any other failure leaves the outcome unknown.
async fn call_checked(
    state: &AppState,
    project: &str,
    args: &[String],
) -> Result<Value, (ApiError, bool)> {
    let workspace = integrations::workspace(state, project).map_err(|e| (e, true))?;
    integrations::require_store(&workspace, "missions").map_err(|e| (e, true))?;
    let value = luuna_components::call_missions_in(&workspace, args)
        .await
        .map_err(|error| {
            let definite = matches!(error, luuna_components::ComponentError::Missions(_));
            (refused(error), definite)
        })?;
    let command = args.first().map(String::as_str).unwrap_or_default();
    crate::stores::commit_checkout_store(state, &workspace, "missions", Some(command)).await;
    Ok(value)
}

pub(crate) async fn query_issues(
    state: &AppState,
    project: &str,
    mut args: Vec<String>,
) -> Result<Vec<Value>, ApiError> {
    // Search already includes closed records and has no --all option.
    if args.first().is_some_and(|command| command == "list") {
        args.push("--all".into());
    }
    args.extend(["--limit=10001".into(), "--sort=id".into()]);
    let data = call(state, project, &args).await?;
    let result = data["issues"].as_array().cloned().ok_or_else(malformed)?;
    if result.len() > 10_000 {
        return Err(conflict(
            "Missions store exceeds the bounded ticket reconciliation limit",
        ));
    }
    Ok(result)
}

#[cfg(test)]
async fn issues(state: &AppState, project: &str) -> Result<Vec<Value>, ApiError> {
    query_issues(state, project, vec!["list".into()]).await
}

async fn delivery_records(state: &AppState, ticket: &Ticket) -> Result<Vec<Value>, ApiError> {
    let mut records = query_issues(
        state,
        &ticket.project_id,
        vec!["list".into(), format!("--label={}", marker(ticket))],
    )
    .await?;
    // Search the description identity as well, so removing a label does not
    // duplicate a successful create whose SQLite acknowledgement was lost.
    for issue in query_issues(
        state,
        &ticket.project_id,
        vec!["search".into(), ticket.id.clone()],
    )
    .await?
    {
        if !records.iter().any(|existing| existing["id"] == issue["id"]) {
            records.push(issue);
        }
    }
    records.retain(|issue| matches_delivery(issue, ticket));
    Ok(records)
}

async fn source_snapshot(
    state: &AppState,
    project: &str,
    id: &str,
) -> Result<(Value, Vec<Value>), ApiError> {
    let data = call(state, project, &["show".into(), id.into()]).await?;
    let issue = data
        .get("issue")
        .filter(|issue| issue["id"] == id)
        .cloned()
        .ok_or_else(malformed)?;
    let dependencies = issue["blockedBy"].as_array().cloned().unwrap_or_default();
    if dependencies.len() > 64 {
        return Err(conflict(
            "Missions ticket exceeds the bounded dependency reconciliation limit",
        ));
    }
    let mut snapshots = Vec::with_capacity(dependencies.len());
    for dependency in dependencies {
        let id = dependency.as_str().ok_or_else(malformed)?;
        let data = call(state, project, &["show".into(), id.into()]).await?;
        snapshots.push(
            data.get("issue")
                .filter(|issue| issue["id"] == id)
                .cloned()
                .ok_or_else(malformed)?,
        );
    }
    Ok((issue, snapshots))
}

fn source_hash(issue: &Value, all: &[Value]) -> Result<String, ApiError> {
    let dependencies: Vec<Value> = issue["blockedBy"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|id| {
            all.iter()
                .find(|other| other["id"] == *id)
                .cloned()
                .unwrap_or_else(|| json!({"id":id,"missing":true}))
        })
        .collect();
    // Hash the key-sorted form, so the digest does not depend on serde_json's map type.
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), sorted(value)))
                    .collect::<std::collections::BTreeMap<_, _>>()
                    .into_iter()
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    let bytes = serde_json::to_vec(&sorted(&json!({"issue":issue,"dependencies":dependencies})))
        .map_err(internal)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

/// The ticket's intent envelope, when a description still is one: valid JSON
/// of the current schema naming this ticket and project. Whether its content
/// passes ticket validation is a separate question.
fn intact_envelope(ticket: &Ticket, description: &str) -> Option<Intent> {
    serde_json::from_str::<Intent>(description)
        .ok()
        .filter(|intent| {
            intent.luuna_ticket_schema == 1
                && intent.ticket_id == ticket.id
                && intent.project_id == ticket.project_id
        })
}

/// The projection of a Missions record and the snapshots of its blockers.
fn projection(ticket: &Ticket, issue: &Value, dependencies: &[Value]) -> Result<Ticket, ApiError> {
    let description = issue["description"]
        .as_str()
        .ok_or_else(|| invalid_envelope(&ticket.id))?;
    let intent =
        intact_envelope(ticket, description).ok_or_else(|| invalid_envelope(&ticket.id))?;
    let mut result = ticket.clone();
    result.source = TicketSource::Missions;
    result.title = issue["title"].as_str().ok_or_else(malformed)?.to_owned();
    result.intent = intent.intent;
    result.acceptance_criteria = intent.acceptance_criteria;
    result.repository_ids = intent.repository_ids;
    // Type, priority and labels are ordinary Missions fields (ADR 0058), read
    // as Missions writes them. Luuna's own delivery marker is not a label.
    result.ticket_type = match issue["type"].as_str() {
        None | Some("") => TicketType::Task,
        Some(kind) => TicketType::parse(kind).ok_or_else(malformed)?,
    };
    result.priority = match issue.get("priority") {
        None | Some(Value::Null) => DEFAULT_TICKET_PRIORITY,
        Some(value) => value
            .as_u64()
            .and_then(|p| u8::try_from(p).ok())
            .ok_or_else(malformed)?,
    };
    result.labels = issue["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|label| label.as_str().map(str::to_owned).ok_or_else(malformed))
        .filter(|label| {
            !label
                .as_ref()
                .is_ok_and(|label| label.starts_with(RESERVED_LABEL_PREFIX))
        })
        .collect::<Result<_, _>>()?;
    // Missions stores open, in_progress and closed (ADR 0082). Blocked is
    // derived, by the same test planning applies: a blocker that is not closed.
    let status = match issue.get("status") {
        None | Some(Value::Null) => "",
        Some(value) => value.as_str().ok_or_else(malformed)?,
    };
    result.status = match status {
        "closed" => TicketStatus::Closed,
        "" | "open" | "in_progress" if open_dependency(issue, dependencies) => {
            TicketStatus::Blocked
        }
        "in_progress" => TicketStatus::InProgress,
        "" | "open" => TicketStatus::Open,
        _ => return Err(malformed()),
    };
    result.validate().map_err(|_| malformed())?;
    Ok(result)
}

fn marker(ticket: &Ticket) -> String {
    marker_for(&ticket.id)
}
fn marker_for(ticket_id: &str) -> String {
    format!("{RESERVED_LABEL_PREFIX}{ticket_id}")
}

/// The component-ledger request of an edit. Type, priority and labels are
/// named only when they differ from the defaults, so an edit recorded before
/// they existed (ADR 0058) still matches its retry.
fn ledger_request(desired: &Ticket, description: &str) -> Value {
    let mut request = json!({"title": desired.title, "description": description});
    if !desired.ticket_type.is_task() {
        request["type"] = json!(desired.ticket_type);
    }
    if desired.priority != DEFAULT_TICKET_PRIORITY {
        request["priority"] = json!(desired.priority);
    }
    if !desired.labels.is_empty() {
        request["labels"] = json!(desired.labels);
    }
    request
}

/// Luuna's delivery marker first, then the ticket's own labels.
fn label_list(ticket: &Ticket) -> String {
    std::iter::once(marker(ticket))
        .chain(ticket.labels.iter().cloned())
        .collect::<Vec<_>>()
        .join(",")
}

pub(crate) fn source_labels(issue: &Value) -> Vec<&str> {
    issue["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn matches_delivery(issue: &Value, ticket: &Ticket) -> bool {
    let marker = marker(ticket);
    if issue["labels"]
        .as_array()
        .is_some_and(|labels| labels.iter().any(|label| label == &marker))
    {
        return true;
    }
    // An external edit can remove a label after a successful uncertain write.
    // The compatible description envelope provides a second stable identity;
    // do not create a duplicate just because one marker was edited away.
    issue["description"]
        .as_str()
        .and_then(|text| serde_json::from_str::<Intent>(text).ok())
        .is_some_and(|intent| {
            intent.ticket_id == ticket.id && intent.project_id == ticket.project_id
        })
}

/// Whether a blocker of `issue` is not closed in the dependency snapshots.
fn open_dependency(issue: &Value, all: &[Value]) -> bool {
    issue["blockedBy"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|dependency| {
            !all.iter()
                .any(|other| other["id"] == *dependency && other["status"] == "closed")
        })
}

fn ready(issue: &Value, all: &[Value]) -> Result<(), ApiError> {
    if !matches!(issue["status"].as_str(), Some("open" | "in_progress")) {
        return Err(conflict("Missions ticket is closed or has an unsupported state; reopen it and reconcile before planning"));
    }
    if open_dependency(issue, all) {
        return Err(conflict("Missions ticket has an unresolved dependency; resolve it and reconcile before planning"));
    }
    Ok(())
}

async fn deliver(state: &AppState, ticket: &Ticket) -> Result<Ticket, ApiError> {
    let binding = state
        .store
        .lock()
        .map_err(internal)?
        .reserve_missions_delivery(&ticket.id)
        .map_err(storage_error)?;
    if binding.source_id.is_some() {
        return Ok(ticket.clone());
    }
    let expected = &binding.original;
    let mut found = delivery_records(state, expected).await?;
    if found.len() > 1 {
        return Err(conflict("Missions contains duplicate Luuna delivery markers; reconcile the duplicate source records before retrying"));
    }
    if found.is_empty() {
        if binding.delivery_started {
            return Err(conflict("Missions delivery was already attempted but its source identity is missing; restore the source marker before retrying"));
        }
        // The reservation survives an exit after this command succeeded. The
        // next delivery searches the marker before creating another issue.
        let description =
            serde_json::to_string(&Intent::from_ticket(expected)).map_err(internal)?;
        state
            .store
            .lock()
            .map_err(internal)?
            .begin_missions_delivery(&ticket.id)
            .map_err(storage_error)?;
        let created = call_checked(
            state,
            &ticket.project_id,
            &[
                "create".into(),
                format!("--title={}", expected.title),
                format!("--description={description}"),
                format!("--type={}", expected.ticket_type.as_str()),
                format!("--priority={}", expected.priority),
                format!("--labels={}", label_list(expected)),
            ],
        )
        .await;
        let created = match created {
            Ok(created) => created,
            Err((error, definite)) => {
                if definite {
                    // Missions refused and wrote nothing: a retry with the
                    // same key may create again.
                    state
                        .store
                        .lock()
                        .map_err(internal)?
                        .abandon_missions_delivery(&ticket.id)
                        .map_err(storage_error)?;
                }
                return Err(error);
            }
        };
        if created["id"].as_str().is_none() {
            return Err(malformed());
        }
        found = delivery_records(state, expected).await?;
    }
    if found.len() != 1 {
        return Err(conflict("Missions delivery outcome is uncertain; inspect the source and retry with the same idempotency key"));
    }
    let id = found[0]["id"].as_str().ok_or_else(malformed)?;
    let (issue, dependencies) = source_snapshot(state, &ticket.project_id, id).await?;
    let projected = projection(expected, &issue, &dependencies)?;
    if !projected.same_content(expected) {
        return Err(conflict("Missions delivery changed before acknowledgement; restore the reserved content before retrying"));
    }
    let hash = source_hash(&issue, &dependencies)?;
    state
        .store
        .lock()
        .map_err(internal)?
        .complete_missions_delivery(&ticket.id, ticket.revision, id, &hash)
        .map_err(storage_error)
}

/// Called while activation owns the component lock and the project is frozen in
/// `initializing`. Preserves identifiers and revisions of every legacy ticket.
pub(crate) async fn migrate_project(state: &AppState, project: &str) -> Result<(), ApiError> {
    let tickets = state
        .store
        .lock()
        .map_err(internal)?
        .tickets(project)
        .map_err(internal)?;
    for ticket in tickets {
        if ticket.source == TicketSource::LuunaSqliteTemporary {
            deliver(state, &ticket).await?;
        } else {
            check_source(state, &ticket).await?;
        }
    }
    Ok(())
}

/// The create handler holds the global component lock. A failed command leaves
/// a durable reservation and can only be retried with the original request key.
pub(crate) async fn create_projection(
    state: &AppState,
    ticket: &Ticket,
    key: &str,
) -> Result<(Ticket, bool), ApiError> {
    let (stored, created) = state
        .store
        .lock()
        .map_err(internal)?
        .create_ticket(ticket, key)
        .map_err(storage_error)?;
    if stored.source == TicketSource::Missions {
        check_source(state, &stored).await?;
        return Ok((stored, false));
    }
    Ok((deliver(state, &stored).await?, created))
}

async fn current(
    state: &AppState,
    ticket: &Ticket,
) -> Result<(MissionsBinding, Value, Vec<Value>, String), ApiError> {
    let binding = state
        .store
        .lock()
        .map_err(internal)?
        .missions_binding(&ticket.id)
        .map_err(internal)?
        .ok_or_else(|| {
            conflict(
                "Missions ticket binding is missing; finish component activation before continuing",
            )
        })?;
    let source_id = binding.source_id.as_deref().ok_or_else(|| {
        conflict("Missions ticket delivery is incomplete; retry the original operation")
    })?;
    let (issue, all) = source_snapshot(state, &ticket.project_id, source_id).await?;
    let hash = source_hash(&issue, &all)?;
    Ok((binding, issue, all, hash))
}

async fn check_source(state: &AppState, ticket: &Ticket) -> Result<(), ApiError> {
    if ticket.source != TicketSource::Missions {
        return Err(conflict(
            "project ticket migration is incomplete; resume component activation",
        ));
    }
    let (binding, issue, all, hash) = current(state, ticket).await?;
    if binding.source_revision.as_deref() != Some(hash.as_str()) {
        return Err(conflict("Missions ticket changed outside Luuna; reconcile the source and create a new plan before continuing"));
    }
    ready(&issue, &all)
}

/// Guard planning, exact approval, scheduling, repairs and review consumption.
/// Callers serialize API mutations using component_locks; external CLI changes
/// are independently re-observed immediately before the transactional gate.
pub(crate) async fn ensure_current(state: &AppState, ticket: &Ticket) -> Result<(), ApiError> {
    if !integrations::enabled(state, &ticket.project_id)? {
        return Ok(());
    }
    check_source(state, ticket).await
}

pub(crate) async fn source(state: &AppState, ticket: &Ticket) -> Result<Value, ApiError> {
    if !integrations::enabled(state, &ticket.project_id)? {
        return Ok(
            json!({"source":"luuna_sqlite_temporary","source_id":null,"source_revision":null,"reconciliation_required":false,"workspace":null}),
        );
    }
    let (binding, issue, all, hash) = current(state, ticket).await?;
    let workspace = integrations::workspace(state, &ticket.project_id)?;
    Ok(
        json!({"source":"missions","source_id":binding.source_id,"source_revision":hash,
        "reconciliation_required":binding.source_revision.as_deref()!=Some(hash.as_str()),
        "workspace":workspace.path(),"status":issue["status"],"blocked":ready(&issue,&all).is_err()}),
    )
}

pub(crate) async fn reconcile(
    state: &AppState,
    ticket: &Ticket,
    expected_revision: u64,
) -> Result<Ticket, ApiError> {
    if !integrations::enabled(state, &ticket.project_id)? {
        return Err(conflict(
            "enable components before reconciling Missions tickets",
        ));
    }
    let (binding, issue, all, hash) = current(state, ticket).await?;
    store_reconciled(
        state,
        ticket,
        expected_revision,
        &binding,
        &issue,
        &all,
        &hash,
    )
}

/// Store the projection of an observed source at its fingerprint.
fn store_reconciled(
    state: &AppState,
    ticket: &Ticket,
    expected_revision: u64,
    binding: &MissionsBinding,
    issue: &Value,
    all: &[Value],
    hash: &str,
) -> Result<Ticket, ApiError> {
    let projected = projection(ticket, issue, all)?;
    state
        .store
        .lock()
        .map_err(internal)?
        .reconcile_missions_ticket(
            &projected,
            expected_revision,
            binding.source_id.as_deref().ok_or_else(malformed)?,
            hash,
        )
        .map_err(storage_error)
}

/// Bring a ticket up to its Missions record before work is spent on it
/// (luuna-31d3): a record edited outside Luuna is reconciled, so the work
/// binds the revision it will be checked against, and a ticket that is
/// closed, blocked, unbound or no longer readable is refused with its reason
/// before anything runs. Returns the ticket as it now stands. The caller holds
/// the component lock.
pub(crate) async fn reconcile_before_work(
    state: &AppState,
    ticket: &Ticket,
) -> Result<Ticket, ApiError> {
    if !integrations::enabled(state, &ticket.project_id)? {
        return Ok(ticket.clone());
    }
    if ticket.source != TicketSource::Missions {
        return Err(conflict(
            "project ticket migration is incomplete; resume component activation",
        ));
    }
    let (binding, issue, all, hash) = current(state, ticket).await?;
    let ticket = if binding.source_revision.as_deref() == Some(hash.as_str()) {
        ticket.clone()
    } else {
        store_reconciled(
            state,
            ticket,
            ticket.revision,
            &binding,
            &issue,
            &all,
            &hash,
        )?
    };
    ready(&issue, &all)?;
    Ok(ticket)
}

/// Restore the Luuna intent envelope of a ticket whose Missions description
/// is no longer one (luuna-31d3), then reconcile it. A plain-text description
/// (someone rewrote the issue outside Luuna) becomes the ticket's intent, as
/// adoption reads one; a damaged envelope, including one that no longer parses
/// as JSON, is rewritten from the ticket's last projection. An envelope that names another ticket or project is refused:
/// that issue is bound elsewhere. An intact envelope is never rewritten: the
/// ticket is only reconciled, and a failure elsewhere (say, too many labels)
/// is refused with its own reason. Rewriting the description is idempotent, so a
/// retry after an uncertain write simply finds the envelope restored. The
/// caller holds the component lock.
pub(crate) async fn restore_envelope(
    state: &AppState,
    ticket: &Ticket,
    expected_revision: u64,
) -> Result<Ticket, ApiError> {
    if !integrations::enabled(state, &ticket.project_id)? {
        return Err(conflict(
            "enable components before reconciling Missions tickets",
        ));
    }
    if ticket.revision != expected_revision {
        return Err(conflict(&format!(
            "ticket {} is at revision {}, not {expected_revision}; read it again before restoring its envelope",
            ticket.id, ticket.revision
        )));
    }
    let (binding, issue, all, hash) = current(state, ticket).await?;
    let intact = issue["description"]
        .as_str()
        .is_some_and(|description| intact_envelope(ticket, description).is_some());
    if intact {
        // The envelope itself is sound, so whatever fails lies elsewhere (an
        // outside edit Luuna refuses, such as too many labels): rewriting the
        // description would only destroy the outside content edits. Refuse
        // with the projection's own reason and write nothing.
        projection(ticket, &issue, &all)?;
        return store_reconciled(
            state,
            ticket,
            expected_revision,
            &binding,
            &issue,
            &all,
            &hash,
        );
    }
    let source_id = binding.source_id.as_deref().ok_or_else(malformed)?;
    let description = issue["description"].as_str().unwrap_or_default().trim();
    let mut restored = ticket.clone();
    let bound_elsewhere = || {
        conflict(&format!(
            "Missions issue {source_id} carries the envelope of another ticket or project; it is bound elsewhere, so its envelope is not overwritten"
        ))
    };
    match serde_json::from_str::<serde_json::Map<String, Value>>(description) {
        Ok(envelope) => {
            let names = |field: &str, expected: &str| {
                envelope
                    .get(field)
                    .and_then(Value::as_str)
                    .is_some_and(|value| value != expected)
            };
            if names("ticket_id", &ticket.id) || names("project_id", &ticket.project_id) {
                return Err(bound_elsewhere());
            }
        }
        // An envelope that no longer parses (a lost brace, a trailing comma)
        // is damaged metadata, not a new intent: keep the last projected
        // intent, unless what is left of it names another ticket or project.
        Err(_) if damaged_envelope(description) => {
            let names = |field: &str, expected: &str| {
                quoted_field(description, field).is_some_and(|value| value != expected)
            };
            if names("ticket_id", &ticket.id) || names("project_id", &ticket.project_id) {
                return Err(bound_elsewhere());
            }
        }
        // Plain text is the person's new intent; empty keeps the last one.
        Err(_) if !description.is_empty() => restored.intent = description.to_owned(),
        Err(_) => {}
    }
    restored.validate().map_err(|error| {
        ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "Missions issue {source_id}'s description cannot be the ticket's intent: {error}"
            ),
        )
    })?;
    let envelope = serde_json::to_string(&Intent::from_ticket(&restored)).map_err(internal)?;
    call(
        state,
        &ticket.project_id,
        &[
            "update".into(),
            source_id.into(),
            format!("--description={envelope}"),
        ],
    )
    .await?;
    reconcile(state, ticket, expected_revision).await
}

/// Whether a description that does not parse is still shaped like a Luuna
/// intent envelope: JSON-looking text, or text naming the envelope's schema.
fn damaged_envelope(description: &str) -> bool {
    description.starts_with('{')
        || description.starts_with('[')
        || description.contains("\"luuna_ticket_schema\"")
}

/// The string value of `"field": "value"` in text that may not parse as JSON.
fn quoted_field<'a>(text: &'a str, field: &str) -> Option<&'a str> {
    let key = format!("\"{field}\"");
    let rest = text[text.find(&key)? + key.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start().strip_prefix('"')?;
    Some(&rest[..rest.find('"')?])
}

/// Edit the Missions-owned intent of an enabled project's ticket through the
/// Missions CLI, then reconcile the projection so its revision advances and
/// every plan made for the earlier revision is stale (ADR 0014 point 4 keeps
/// refusing them at the work and evidence boundaries). The edit runs under the
/// durable component-operation ledger: the intent is recorded before the CLI
/// write, a retry after an uncertain write finds the written title and
/// envelope in the source instead of writing twice, and a concurrent external
/// edit is refused rather than overwritten.
pub(crate) async fn update(
    state: &AppState,
    ticket: &Ticket,
    expected_revision: u64,
    changes: &TicketRevision,
) -> Result<Ticket, ApiError> {
    if !integrations::enabled(state, &ticket.project_id)? {
        return Err(conflict(
            "enable components before editing Missions tickets",
        ));
    }
    if ticket.revision != expected_revision {
        return Err(conflict(&format!(
            "revision conflict: expected {expected_revision}, current {}",
            ticket.revision
        )));
    }
    let (binding, issue, all, hash) = current(state, ticket).await?;
    let source_id = binding.source_id.clone().ok_or_else(malformed)?;
    // The edit applies to the projection Luuna reconciled last, not to whatever
    // the source holds now: a retry after an uncertain write must compute the
    // same desired content (and the same ledger request) as the first attempt,
    // which the already-written source could no longer yield.
    let before = ticket.clone();
    let mut desired = before.clone();
    changes.apply(&mut desired);
    desired
        .validate()
        .map_err(|error| ApiError(StatusCode::UNPROCESSABLE_ENTITY, error.to_string()))?;
    if desired.same_content(&before) {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the edit changes nothing; name a field with a new value".into(),
        ));
    }
    let registered: Vec<String> = state
        .store
        .lock()
        .map_err(internal)?
        .repositories(&ticket.project_id)
        .map_err(internal)?
        .into_iter()
        .map(|registration| registration.repository_id)
        .collect();
    if let Some(unknown) = desired
        .repository_ids
        .iter()
        .find(|id| !registered.contains(id))
    {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "repository {unknown} is not registered in project {}",
                ticket.project_id
            ),
        ));
    }
    let description = serde_json::to_string(&Intent::from_ticket(&desired)).map_err(internal)?;
    let key = format!("ticket-update:{}:{expected_revision}", ticket.id);
    // The source still holds exactly what Luuna reconciled last, so no earlier
    // attempt at this revision landed.
    let unchanged = binding.source_revision.as_deref() == Some(hash.as_str());
    let request = ledger_request(&desired, &description);
    let begin = || {
        state.store.lock().map_err(internal).map(|store| {
            store.begin_component_operation(
                &ticket.project_id,
                &key,
                "ticket.update",
                &request,
                &ticket.id,
            )
        })
    };
    let different = || {
        conflict("A different edit of this ticket revision was already recorded; refresh and edit the current revision")
    };
    let operation = match begin()? {
        Ok(operation) => operation,
        // A different edit began at this revision but never recorded an
        // outcome, and the source is unchanged, so it did not land (for
        // example Missions refused it): release it and begin this edit.
        // A completed edit, or one whose write may have landed, still wins.
        Err(_) if unchanged => {
            state
                .store
                .lock()
                .map_err(internal)?
                .abandon_component_operation(&ticket.project_id, &key)
                .map_err(internal)?;
            begin()?.map_err(|_| different())?
        }
        Err(_) => return Err(different()),
    };
    if let Some(response) = operation.response {
        return serde_json::from_value(response).map_err(internal);
    }
    let mut wanted_labels = vec![marker(&desired)];
    wanted_labels.extend(desired.labels.iter().cloned());
    let written = issue["title"].as_str() == Some(desired.title.as_str())
        && issue["description"].as_str() == Some(description.as_str())
        && projection(ticket, &issue, &all).is_ok_and(|now| {
            now.ticket_type == desired.ticket_type && now.priority == desired.priority
        })
        && source_labels(&issue) == wanted_labels;
    if !written {
        // A changed fingerprint with the requested content absent is an edit
        // made outside Luuna. (A changed fingerprint with the content present
        // is this edit's own uncertain write, resolved by its ledger entry
        // above: the lost response is reconciled below instead of refused.)
        if !unchanged {
            return Err(conflict(
                "Missions ticket changed outside Luuna; reconcile the source before editing it",
            ));
        }
        // An earlier attempt of this same edit (`operation.attempted`) that
        // left the source unchanged did not land, so it is simply retried.
        state
            .store
            .lock()
            .map_err(internal)?
            .mark_component_operation_attempted(&ticket.project_id, &key)
            .map_err(internal)?;
        let result = call_checked(
            state,
            &ticket.project_id,
            &[
                "update".into(),
                source_id,
                format!("--title={}", desired.title),
                format!("--description={description}"),
                format!("--type={}", desired.ticket_type.as_str()),
                format!("--priority={}", desired.priority),
                format!("--set-labels={}", label_list(&desired)),
            ],
        )
        .await;
        if let Err((error, definite)) = result {
            if definite {
                // Missions refused and wrote nothing: release the ledger row so
                // a later edit of this revision, with any content, can begin.
                state
                    .store
                    .lock()
                    .map_err(internal)?
                    .abandon_component_operation(&ticket.project_id, &key)
                    .map_err(internal)?;
            }
            return Err(error);
        }
    }
    // The source fingerprint changed, so the projection revision advances;
    // a plan bound to the previous revision is stale from here on.
    let reconciled = reconcile(state, ticket, expected_revision).await?;
    if !reconciled.same_content(&desired) {
        return Err(conflict(
            "Missions ticket changed during the edit; reconcile the source before continuing",
        ));
    }
    state
        .store
        .lock()
        .map_err(internal)?
        .complete_component_operation(
            &ticket.project_id,
            &key,
            &serde_json::to_value(&reconciled).map_err(internal)?,
        )
        .map_err(internal)?;
    Ok(reconciled)
}

/// Which way a status change goes (ADR 0082).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusChange {
    /// To closed.
    Close,
    /// To anything but closed: open, in progress, or blocked when one of the
    /// ticket's own blockers is still open (Missions close keeps them).
    Reopen,
}

/// Close or reopen an enabled project's ticket through its Missions record,
/// then reconcile, so the revision advances and plans made for the earlier
/// revision are stale. Setting a status is idempotent and the source is
/// observed before anything is written, so a retry never writes twice and the
/// change needs no component-operation ledger entry: the Missions write runs
/// only when the source is not already where the change leads. A move into or
/// out of closed is recorded as `ticket.closed` or `ticket.reopened`, with the
/// reason; a call that moves nothing records nothing.
pub(crate) async fn change_status(
    state: &AppState,
    ticket: &Ticket,
    expected_revision: u64,
    change: StatusChange,
    reason: Option<&str>,
) -> Result<Ticket, ApiError> {
    let reason = luuna_domain::ticket_status_reason(reason)
        .map_err(|error| ApiError(StatusCode::UNPROCESSABLE_ENTITY, error.to_string()))?;
    if !integrations::enabled(state, &ticket.project_id)? {
        return Err(conflict(
            "enable components before closing or reopening tickets",
        ));
    }
    if ticket.revision != expected_revision {
        return Err(conflict(&format!(
            "revision conflict: expected {expected_revision}, current {}",
            ticket.revision
        )));
    }
    let (binding, issue, all, _) = current(state, ticket).await?;
    let source_id = binding.source_id.clone().ok_or_else(malformed)?;
    // An unsupported status or envelope is refused here, before any write.
    let source = projection(ticket, &issue, &all)?;
    match change {
        StatusChange::Close if !source.status.is_closed() => {
            let mut args = vec!["close".to_owned(), source_id.clone()];
            if let Some(reason) = &reason {
                args.push(format!("--reason={reason}"));
            }
            call(state, &ticket.project_id, &args).await?;
        }
        StatusChange::Reopen if source.status.is_closed() => {
            call(
                state,
                &ticket.project_id,
                &["update".into(), source_id.clone(), "--status=open".into()],
            )
            .await?;
        }
        _ => {}
    }
    let reconciled = reconcile(state, ticket, expected_revision).await?;
    let (arrived, moved, event) = match change {
        StatusChange::Close => (
            reconciled.status.is_closed(),
            !ticket.status.is_closed(),
            "ticket.closed",
        ),
        StatusChange::Reopen => (
            !reconciled.status.is_closed(),
            ticket.status.is_closed(),
            "ticket.reopened",
        ),
    };
    if !arrived {
        return Err(conflict(
            "Missions ticket changed during the status change; reconcile the source before continuing",
        ));
    }
    if moved {
        let mut payload = json!({
            "ticket_id": ticket.id,
            "previous_revision": ticket.revision,
            "revision": reconciled.revision,
            "source_id": source_id,
            "status": reconciled.status.as_str(),
        });
        if let Some(reason) = reason {
            payload["reason"] = json!(reason);
        }
        state
            .store
            .lock()
            .map_err(internal)?
            .record_project_event(&ticket.project_id, event, payload)
            .map_err(storage_error)?;
    }
    Ok(reconciled)
}

/// Reconcile every ticket of an enabled project at its stored revision, for
/// a store edited outside Luuna (ADR 0082). One ticket's failure is reported
/// with its reason and the others go on; an unusable store refuses the whole
/// call before any ticket is read.
pub(crate) async fn reconcile_all(state: &AppState, project: &str) -> Result<Value, ApiError> {
    if !integrations::enabled(state, project)? {
        return Err(conflict(
            "enable components before reconciling Missions tickets",
        ));
    }
    let workspace = integrations::workspace(state, project)?;
    integrations::require_store(&workspace, "missions")?;
    let tickets = state
        .store
        .lock()
        .map_err(internal)?
        .tickets(project)
        .map_err(internal)?;
    let mut reconciled = Vec::new();
    let mut unchanged = 0usize;
    let mut failed = Vec::new();
    for ticket in tickets {
        match reconcile(state, &ticket, ticket.revision).await {
            Ok(after) if after.revision == ticket.revision => unchanged += 1,
            Ok(after) => reconciled.push(json!({
                "ticket_id": ticket.id,
                "previous_revision": ticket.revision,
                "revision": after.revision,
                "status": after.status.as_str(),
            })),
            Err(ApiError(_, reason)) => failed.push(json!({
                "ticket_id": ticket.id,
                "revision": ticket.revision,
                "reason": reason,
            })),
        }
    }
    Ok(json!({
        "project_id": project,
        "reconciled": reconciled,
        "unchanged": unchanged,
        "failed": failed,
    }))
}

/// `POST /projects/{id}/tickets/adopt`: one Missions issue by id, or every
/// open issue with `all` (never both).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdoptIssues {
    #[serde(default)]
    issue_id: Option<String>,
    #[serde(default)]
    all: bool,
}

/// The runtime ticket an adopted issue binds to: a stable id from the project
/// and the issue, so adopting the same issue again finds the same ticket.
pub(crate) fn adopted_ticket_id(project: &str, issue: &str) -> String {
    let digest = format!("{:x}", Sha256::digest(format!("{project}\n{issue}")));
    format!("ticket-adopted-{}", &digest[..32])
}

fn valid_issue_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

/// The ticket an existing issue describes. A description that is already the
/// envelope of this ticket (an interrupted adoption) is read back as it was.
fn adopted_ticket(
    state: &AppState,
    project: &str,
    issue: &Value,
    dependencies: &[Value],
) -> Result<Ticket, ApiError> {
    let issue_id = issue["id"].as_str().ok_or_else(malformed)?;
    let id = adopted_ticket_id(project, issue_id);
    let repository_ids: Vec<String> = state
        .store
        .lock()
        .map_err(internal)?
        .repositories(project)
        .map_err(internal)?
        .into_iter()
        .map(|registration| registration.repository_id)
        .collect();
    let timestamp = crate::explore::now();
    let title = issue["title"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_owned();
    let description = issue["description"].as_str().unwrap_or_default().trim();
    let intent = if description.is_empty() {
        title.clone()
    } else {
        description.to_owned()
    };
    let mut ticket = Ticket {
        schema_version: luuna_domain::SCHEMA_VERSION.into(),
        id: id.clone(),
        project_id: project.into(),
        revision: 1,
        source: TicketSource::LuunaSqliteTemporary,
        title,
        intent,
        acceptance_criteria: vec![format!(
            "Missions issue {issue_id} is resolved as described"
        )],
        repository_ids,
        purpose: Default::default(),
        ticket_type: TicketType::Task,
        priority: DEFAULT_TICKET_PRIORITY,
        labels: vec![],
        status: Default::default(),
        created_at: timestamp.clone(),
        updated_at: timestamp,
    };
    if let Some(envelope) = serde_json::from_str::<Intent>(description)
        .ok()
        .filter(|envelope| envelope.ticket_id == id && envelope.project_id == project)
    {
        ticket.intent = envelope.intent;
        ticket.acceptance_criteria = envelope.acceptance_criteria;
        ticket.repository_ids = envelope.repository_ids;
    }
    // Type, priority, labels and status as `projection` reads them; a field
    // the ticket model cannot hold refuses the adoption.
    let mut read = issue.clone();
    read["description"] =
        json!(serde_json::to_string(&Intent::from_ticket(&ticket)).map_err(internal)?);
    let projected = projection(&ticket, &read, dependencies).map_err(|_| {
        ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("Missions issue {issue_id} cannot be a runtime ticket: it needs a title of 1..200 bytes, a description of at most 16000 bytes, a registered repository, and type, priority and labels Luuna accepts"),
        )
    })?;
    ticket.ticket_type = projected.ticket_type;
    ticket.priority = projected.priority;
    ticket.labels = projected.labels;
    ticket.status = projected.status;
    Ok(ticket)
}

/// Read-only ownership check for discovery. Adoption still performs its own
/// conflict checks under the component lock. An envelope naming the prospective
/// adoption ID alone is not an existing binding: imported issues can carry that
/// intent before adoption. A foreign envelope, marker or durable binding is.
pub(crate) fn issue_is_bound(
    state: &AppState,
    project: &str,
    issue: &Value,
) -> Result<bool, ApiError> {
    let Some(issue_id) = issue["id"].as_str() else {
        return Ok(false);
    };
    if source_labels(issue)
        .iter()
        .any(|label| label.starts_with(RESERVED_LABEL_PREFIX))
        || issue["description"]
            .as_str()
            .and_then(|text| serde_json::from_str::<Intent>(text).ok())
            .is_some_and(|envelope| {
                envelope.ticket_id != adopted_ticket_id(project, issue_id)
                    || envelope.project_id != project
            })
    {
        return Ok(true);
    }
    let store = state.store.lock().map_err(internal)?;
    for ticket in store.tickets(project).map_err(internal)? {
        if ticket.id == adopted_ticket_id(project, issue_id)
            || store
                .missions_binding(&ticket.id)
                .map_err(internal)?
                .and_then(|binding| binding.source_id)
                .as_deref()
                == Some(issue_id)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Bind a new runtime ticket to an existing open Missions issue, with no new
/// Missions record: the issue's description becomes the ticket's intent
/// envelope and it gains the ticket's marker label. Adopting the same issue
/// again returns the same ticket; a closed issue, or one another ticket
/// already holds, is refused. The caller holds the component lock.
pub(crate) async fn adopt(
    state: &AppState,
    project: &str,
    issue_id: &str,
) -> Result<Ticket, ApiError> {
    if !valid_issue_id(issue_id) {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "Missions issue not found".into(),
        ));
    }
    let id = adopted_ticket_id(project, issue_id);
    let existing = state
        .store
        .lock()
        .map_err(internal)?
        .get_ticket(&id)
        .map_err(internal)?;
    if let Some(ticket) = &existing {
        let binding = state
            .store
            .lock()
            .map_err(internal)?
            .missions_binding(&ticket.id)
            .map_err(internal)?;
        if binding.as_ref().and_then(|b| b.source_id.as_deref()) == Some(issue_id) {
            return Ok(ticket.clone());
        }
    }
    let (issue, dependencies) =
        source_snapshot(state, project, issue_id)
            .await
            .map_err(|error| {
                if error.0 == StatusCode::SERVICE_UNAVAILABLE {
                    ApiError(
                        StatusCode::NOT_FOUND,
                        format!(
                        "Missions issue {issue_id} was not found in project {project}'s store ({})",
                        error.1
                    ),
                    )
                } else {
                    error
                }
            })?;
    // Another ticket's marker or envelope: the issue is already bound.
    let own = marker_for(&id);
    if let Some(other) = source_labels(&issue)
        .into_iter()
        .find(|label| label.starts_with(RESERVED_LABEL_PREFIX) && *label != own)
    {
        return Err(conflict(&format!(
            "Missions issue {issue_id} is already bound to runtime ticket {}",
            &other[RESERVED_LABEL_PREFIX.len()..]
        )));
    }
    if let Some(envelope) = issue["description"]
        .as_str()
        .and_then(|text| serde_json::from_str::<Intent>(text).ok())
    {
        if envelope.ticket_id != id {
            return Err(conflict(&format!(
                "Missions issue {issue_id} is already bound to runtime ticket {}",
                envelope.ticket_id
            )));
        }
    }
    let bound = {
        let store = state.store.lock().map_err(internal)?;
        let mut holder = None;
        for ticket in store.tickets(project).map_err(internal)? {
            if ticket.id != id
                && store
                    .missions_binding(&ticket.id)
                    .map_err(internal)?
                    .and_then(|b| b.source_id)
                    .as_deref()
                    == Some(issue_id)
            {
                holder = Some(ticket.id);
                break;
            }
        }
        holder
    };
    if let Some(holder) = bound {
        return Err(conflict(&format!(
            "Missions issue {issue_id} is already bound to runtime ticket {holder}"
        )));
    }
    if issue["status"].as_str() == Some("closed") {
        return Err(conflict(&format!(
            "Missions issue {issue_id} is closed; reopen it before adopting it"
        )));
    }
    let stored = match existing {
        Some(ticket) => ticket,
        None => {
            let ticket = adopted_ticket(state, project, &issue, &dependencies)?;
            state
                .store
                .lock()
                .map_err(internal)?
                .create_ticket(&ticket, &format!("adopt:{issue_id}"))
                .map_err(storage_error)?
                .0
        }
    };
    let binding = state
        .store
        .lock()
        .map_err(internal)?
        .reserve_missions_delivery(&stored.id)
        .map_err(storage_error)?;
    if binding.source_id.is_some() {
        return Ok(stored);
    }
    let expected = &binding.original;
    let description = serde_json::to_string(&Intent::from_ticket(expected)).map_err(internal)?;
    let written = issue["description"].as_str() == Some(description.as_str())
        && source_labels(&issue).contains(&own.as_str());
    if !written {
        if !binding.delivery_started {
            state
                .store
                .lock()
                .map_err(internal)?
                .begin_missions_delivery(&stored.id)
                .map_err(storage_error)?;
        }
        // Rewriting the same issue is idempotent, so an uncertain earlier
        // attempt is simply repeated: no record can be duplicated.
        let result = call_checked(
            state,
            project,
            &[
                "update".into(),
                issue_id.into(),
                format!("--description={description}"),
                format!("--set-labels={}", label_list(expected)),
            ],
        )
        .await;
        if let Err((error, definite)) = result {
            if definite {
                state
                    .store
                    .lock()
                    .map_err(internal)?
                    .abandon_missions_delivery(&stored.id)
                    .map_err(storage_error)?;
            }
            return Err(error);
        }
    }
    let (issue, dependencies) = source_snapshot(state, project, issue_id).await?;
    let projected = projection(expected, &issue, &dependencies)?;
    if !projected.same_content(expected) {
        return Err(conflict(
            "Missions issue changed during adoption; reconcile it and adopt again",
        ));
    }
    let hash = source_hash(&issue, &dependencies)?;
    state
        .store
        .lock()
        .map_err(internal)?
        .complete_missions_delivery(&stored.id, stored.revision, issue_id, &hash)
        .map_err(storage_error)
}

/// Check the raw project store, not `list`: Missions' reader collapses duplicate
/// ids, including closed and already-bound records excluded from adoption.
/// This is only a batch preflight; the Missions lossless-write guards remain
/// authoritative for every write, including malformed records and field values.
fn refuse_duplicate_adoption(state: &AppState, project: &str) -> Result<(), ApiError> {
    let workspace = integrations::workspace(state, project)?;
    integrations::require_store(&workspace, "missions")?;
    let path = workspace.path().join(".luuna/missions/issues.jsonl");
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(unavailable()),
    };
    let mut first_lines = std::collections::HashMap::new();
    for (index, line) in bytes.split(|byte| *byte == b'\n').enumerate() {
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let Some(id) = record["id"].as_str() else {
            continue;
        };
        if let Some(first) = first_lines.insert(id.to_owned(), index + 1) {
            return Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "Missions refused the request: Refusing to adopt issues: lines {first} and {} of issues.jsonl both hold the ticket {id:?}. Run `lu tickets doctor --fix` to keep the newest copy of each ticket. Nothing was written.",
                    index + 1
                ),
            ));
        }
    }
    Ok(())
}

/// Every open or in-progress issue no ticket holds yet, adopted one by one;
/// one issue's refusal is reported with its reason and the others go on.
async fn adopt_open(state: &AppState, project: &str) -> Result<Value, ApiError> {
    refuse_duplicate_adoption(state, project)?;
    let mut adopted = Vec::new();
    let mut failed = Vec::new();
    for issue in query_issues(state, project, vec!["list".into()]).await? {
        let Some(issue_id) = issue["id"].as_str() else {
            continue;
        };
        if issue["status"].as_str() == Some("closed")
            || source_labels(&issue).iter().any(|label| {
                label.starts_with(RESERVED_LABEL_PREFIX)
                    && *label != marker_for(&adopted_ticket_id(project, issue_id))
            })
        {
            continue;
        }
        match adopt(state, project, issue_id).await {
            Ok(ticket) => adopted.push(serde_json::to_value(ticket).map_err(internal)?),
            Err(ApiError(_, reason)) => {
                failed.push(json!({"issue_id": issue_id, "reason": reason}))
            }
        }
    }
    Ok(json!({"project_id": project, "adopted": adopted, "failed": failed}))
}

pub(crate) async fn adopt_issues(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Path(project): axum::extract::Path<String>,
    axum::Json(request): axum::Json<AdoptIssues>,
) -> Result<axum::Json<Value>, ApiError> {
    if !luuna_domain::valid_project_id(&project) {
        return Err(ApiError(StatusCode::NOT_FOUND, "project not found".into()));
    }
    let _components = state.component_locks.lock().await;
    state
        .store
        .lock()
        .map_err(internal)?
        .get_project(&project)
        .map_err(internal)?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "project not found".into()))?;
    if !integrations::enabled(&state, &project)? {
        return Err(conflict(
            "enable components before adopting Missions issues",
        ));
    }
    match (request.issue_id, request.all) {
        (Some(issue), false) => {
            let ticket = adopt(&state, &project, issue.trim()).await?;
            Ok(axum::Json(json!({
                "project_id": project,
                "adopted": [ticket],
                "failed": [],
            })))
        }
        (None, true) => Ok(axum::Json(adopt_open(&state, &project).await?)),
        _ => Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "name exactly one of issue_id or all".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RuntimeConfig;
    use axum::extract::{Path, State};
    use luuna_domain::{DirtyState, RepositoryIdentity, RepositoryObservation, SCHEMA_VERSION};

    fn config(path: &std::path::Path) -> RuntimeConfig {
        RuntimeConfig {
            data_dir: path.join("private"),
            pi_program: "node".into(),
            git_program: "git".into(),
            pi_launcher_args: vec![],
            provider: None,
            model: None,
            token: "synthetic-missions-token-at-least-32-bytes".into(),
            max_run_seconds: 10,
        }
    }
    fn legacy() -> Ticket {
        Ticket {
            schema_version: SCHEMA_VERSION.into(),
            id: "ticket-legacy".into(),
            project_id: "missions-fixture".into(),
            revision: 1,
            source: TicketSource::LuunaSqliteTemporary,
            title: "Original title".into(),
            intent: "Implement the test feature".into(),
            acceptance_criteria: vec!["The isolated check passes".into()],
            repository_ids: vec!["app".into()],
            purpose: luuna_domain::TicketPurpose::Feature,
            ticket_type: Default::default(),
            priority: luuna_domain::DEFAULT_TICKET_PRIORITY,
            labels: vec![],
            status: Default::default(),
            created_at: "2026-10-21T00:00:00.000Z".into(),
            updated_at: "2026-10-21T00:00:00.000Z".into(),
        }
    }
    fn new_state(config: RuntimeConfig) -> AppState {
        let components = luuna_components::Components::discover().expect(
            "This explicit integration test requires pinned Bun and all component submodules",
        );
        AppState::open(config).unwrap().with_components(components)
    }
    fn register(state: &AppState) {
        let observation = RepositoryObservation {
            local_path: state
                .config
                .data_dir
                .join("unused-developer-root")
                .to_string_lossy()
                .into_owned(),
            identity: RepositoryIdentity {
                remote: Some("https://example.invalid/test.git".into()),
                push_remote: None,
                root_commits: vec!["1".repeat(40)],
                shallow: false,
            },
            head_commit: "1".repeat(40),
            branch: Some("main".into()),
            remote_default_branch: None,
            local_branches: vec!["main".into()],
            dirty: DirtyState::default(),
            git_version: "git version 2.43.0".into(),
            observed_at: "2026-10-21T00:00:00Z".into(),
        };
        state
            .store
            .lock()
            .unwrap()
            .register_project(
                "missions-fixture",
                "Fixture",
                &[("app".into(), observation)],
            )
            .unwrap();
    }

    /// A Missions refusal (it wrote nothing) must not poison the ticket's
    /// edit ledger: the next edit of the same revision, with other content,
    /// proceeds. A row an older build left (attempted, no outcome) heals when
    /// the source is unchanged, and stays a conflict when it is not.
    #[tokio::test]
    async fn missions_refused_edit_releases_its_ledger_row() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(config(directory.path()))
            .unwrap()
            .without_components();
        register(&state);
        let original = legacy();
        let project = &original.project_id;
        state
            .store
            .lock()
            .unwrap()
            .begin_component_enable(project)
            .unwrap();
        call(&state, project, &["init".into()]).await.unwrap();
        state
            .store
            .lock()
            .unwrap()
            .finish_component_enable(project)
            .unwrap();
        let (created, _) = create_projection(&state, &original, "refused-request")
            .await
            .unwrap();
        let store = integrations::workspace(&state, project)
            .unwrap()
            .path()
            .join(".luuna/missions/issues.jsonl");
        let bytes = std::fs::read(&store).unwrap();
        let edit = |title: &str| TicketRevision {
            title: Some(title.into()),
            ..Default::default()
        };
        let key = format!("ticket-update:{}:1", created.id);
        let row = |state: &AppState| {
            state
                .store
                .lock()
                .unwrap()
                .component_operation_response(project, &key)
                .unwrap()
        };

        // Half 1: Missions refuses (a duplicated line); the row is released.
        std::fs::write(&store, [bytes.as_slice(), &bytes].concat()).unwrap();
        let refused = update(&state, &created, 1, &edit("First try"))
            .await
            .unwrap_err();
        assert_eq!(refused.0, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            refused.1.contains("lu tickets doctor --fix"),
            "{}",
            refused.1
        );
        assert!(state
            .store
            .lock()
            .unwrap()
            .uncertain_component_operations(project)
            .unwrap()
            .is_empty());
        std::fs::write(&store, &bytes).unwrap();
        let edited = update(&state, &created, 1, &edit("Second try"))
            .await
            .unwrap();
        assert_eq!(edited.title, "Second try");
        assert_eq!(edited.revision, 2);
        assert!(row(&state).is_some());

        // Half 2: a poisoned row from an older build (a different request,
        // attempted, no outcome) at revision 2 while the source is unchanged.
        let key2 = format!("ticket-update:{}:2", created.id);
        let poison = |state: &AppState| {
            let store = state.store.lock().unwrap();
            store
                .begin_component_operation(
                    project,
                    &key2,
                    "ticket.update",
                    &json!({"title":"never landed"}),
                    &created.id,
                )
                .unwrap();
            store
                .mark_component_operation_attempted(project, &key2)
                .unwrap();
        };
        poison(&state);
        let healed = update(&state, &edited, 2, &edit("Healed")).await.unwrap();
        assert_eq!(healed.title, "Healed");
        assert_eq!(healed.revision, 3);

        // The same row with the source changed since (it may have landed)
        // stays a conflict and is kept.
        let key3 = format!("ticket-update:{}:3", created.id);
        {
            let store = state.store.lock().unwrap();
            store
                .begin_component_operation(
                    project,
                    &key3,
                    "ticket.update",
                    &json!({"title":"maybe landed"}),
                    &created.id,
                )
                .unwrap();
            store
                .mark_component_operation_attempted(project, &key3)
                .unwrap();
        }
        let source_id = source(&state, &healed).await.unwrap()["source_id"]
            .as_str()
            .unwrap()
            .to_owned();
        call(
            &state,
            project,
            &["update".into(), source_id, "--title=Outside".into()],
        )
        .await
        .unwrap();
        let kept = update(&state, &healed, 3, &edit("Mine")).await.unwrap_err();
        assert_eq!(kept.0, StatusCode::CONFLICT);
        assert!(kept.1.contains("already recorded"), "{}", kept.1);
        assert_eq!(
            state
                .store
                .lock()
                .unwrap()
                .uncertain_component_operations(project)
                .unwrap(),
            ["ticket.update"]
        );
    }

    /// An issue filed straight into Missions becomes a runtime ticket bound to
    /// that same record: no new record, the marker label added, the same
    /// ticket on a second adoption, and closed or already-bound issues refused.
    #[tokio::test]
    async fn adopting_an_existing_issue_binds_the_same_record() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(config(directory.path()))
            .unwrap()
            .without_components();
        register(&state);
        let project = "missions-fixture";
        state
            .store
            .lock()
            .unwrap()
            .begin_component_enable(project)
            .unwrap();
        call(&state, project, &["init".into()]).await.unwrap();
        state
            .store
            .lock()
            .unwrap()
            .finish_component_enable(project)
            .unwrap();
        let filed = call(
            &state,
            project,
            &[
                "create".into(),
                "--title=Filed by an agent".into(),
                "--description=Do the thing".into(),
                "--type=bug".into(),
                "--priority=1".into(),
                "--labels=runtime".into(),
            ],
        )
        .await
        .unwrap();
        let issue_id = filed["id"].as_str().unwrap().to_owned();

        let ticket = adopt(&state, project, &issue_id).await.unwrap();
        assert_eq!(ticket.source, TicketSource::Missions);
        assert_eq!(ticket.title, "Filed by an agent");
        assert_eq!(ticket.intent, "Do the thing");
        assert_eq!(ticket.ticket_type, TicketType::parse("bug").unwrap());
        assert_eq!(ticket.priority, 1);
        assert_eq!(ticket.labels, ["runtime"]);
        assert_eq!(ticket.repository_ids, ["app"]);
        let all = issues(&state, project).await.unwrap();
        assert_eq!(all.len(), 1, "no new Missions record");
        assert!(source_labels(&all[0]).contains(&marker(&ticket).as_str()));
        assert_eq!(
            source(&state, &ticket).await.unwrap()["source_id"],
            issue_id
        );
        ensure_current(&state, &ticket).await.unwrap();

        // Idempotent by issue id.
        let again = adopt(&state, project, &issue_id).await.unwrap();
        assert_eq!(again.id, ticket.id);
        assert_eq!(issues(&state, project).await.unwrap().len(), 1);
        assert_eq!(
            state.store.lock().unwrap().tickets(project).unwrap().len(),
            1
        );

        // A ticket created through the runtime already holds its record.
        let (created, _) = create_projection(&state, &legacy(), "adopt-created")
            .await
            .unwrap();
        let created_issue = source(&state, &created).await.unwrap()["source_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let held = adopt(&state, project, &created_issue).await.unwrap_err();
        assert_eq!(held.0, StatusCode::CONFLICT);
        assert!(held.1.contains(&created.id), "{}", held.1);

        // A closed issue is refused, and adopt-all skips it.
        let closed = call(
            &state,
            project,
            &["create".into(), "--title=Done already".into()],
        )
        .await
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        call(&state, project, &["close".into(), closed.clone()])
            .await
            .unwrap();
        let refused = adopt(&state, project, &closed).await.unwrap_err();
        assert_eq!(refused.0, StatusCode::CONFLICT);
        assert!(refused.1.contains("closed"), "{}", refused.1);
        call(
            &state,
            project,
            &["create".into(), "--title=Another open one".into()],
        )
        .await
        .unwrap();
        let summary = adopt_open(&state, project).await.unwrap();
        assert_eq!(summary["failed"], json!([]));
        // Issues are adopted in id order, and ids are random, so compare as a set.
        let mut adopted: Vec<&str> = summary["adopted"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["title"].as_str().unwrap())
            .collect();
        adopted.sort_unstable();
        assert_eq!(adopted, ["Another open one", "Filed by an agent"]);
        assert_eq!(issues(&state, project).await.unwrap().len(), 4);
        assert_eq!(
            state.store.lock().unwrap().tickets(project).unwrap().len(),
            3
        );
    }

    /// One union-merge duplicate refuses the public batch before any ticket or
    /// delivery reservation, even when that record would not be a candidate.
    #[tokio::test]
    async fn adopt_all_refuses_duplicates_before_writing() {
        for excluded in ["open", "closed", "bound"] {
            let directory = tempfile::tempdir().unwrap();
            let state = AppState::open(config(directory.path()))
                .unwrap()
                .without_components();
            register(&state);
            let project = "missions-fixture";
            state
                .store
                .lock()
                .unwrap()
                .begin_component_enable(project)
                .unwrap();
            call(&state, project, &["init".into()]).await.unwrap();
            state
                .store
                .lock()
                .unwrap()
                .finish_component_enable(project)
                .unwrap();
            let mut ids = Vec::new();
            for title in ["First candidate", "Second candidate", "Duplicate"] {
                let issue = call(
                    &state,
                    project,
                    &["create".into(), format!("--title={title}")],
                )
                .await
                .unwrap();
                ids.push(issue["id"].as_str().unwrap().to_owned());
            }
            let duplicate = &ids[2];
            match excluded {
                "closed" => {
                    call(&state, project, &["close".into(), duplicate.clone()])
                        .await
                        .unwrap();
                }
                "bound" => {
                    call(
                        &state,
                        project,
                        &[
                            "update".into(),
                            duplicate.clone(),
                            format!("--set-labels={}", marker_for("another-ticket")),
                        ],
                    )
                    .await
                    .unwrap();
                }
                _ => {}
            }
            let path = integrations::workspace(&state, project)
                .unwrap()
                .path()
                .join(".luuna/missions/issues.jsonl");
            let healthy = std::fs::read(&path).unwrap();
            let row = healthy
                .split(|byte| *byte == b'\n')
                .find(|line| {
                    serde_json::from_slice::<Value>(line)
                        .is_ok_and(|record| record["id"].as_str() == Some(duplicate.as_str()))
                })
                .unwrap();
            let mut duplicated = healthy.clone();
            duplicated.extend_from_slice(row);
            duplicated.push(b'\n');
            std::fs::write(&path, &duplicated).unwrap();

            let error = adopt_issues(
                State(state.clone()),
                Path(project.into()),
                axum::Json(AdoptIssues {
                    issue_id: None,
                    all: true,
                }),
            )
            .await
            .unwrap_err();
            assert_eq!(error.0, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(error.1.matches(duplicate).count(), 1, "{}", error.1);
            assert!(error.1.contains("lu tickets doctor --fix"), "{}", error.1);
            assert_eq!(std::fs::read(&path).unwrap(), duplicated);
            {
                let store = state.store.lock().unwrap();
                assert!(store.tickets(project).unwrap().is_empty());
                for id in &ids {
                    assert!(store
                        .missions_binding(&adopted_ticket_id(project, id))
                        .unwrap()
                        .is_none());
                }
                assert!(store
                    .uncertain_component_operations(project)
                    .unwrap()
                    .is_empty());
            }

            // Repair this isolated fixture by removing the identical extra row.
            // Doctor is a user command, not a managed runtime Missions call.
            std::fs::write(&path, &healthy).unwrap();
            let count = if excluded == "open" { 3 } else { 2 };
            for _ in 0..2 {
                let response = adopt_issues(
                    State(state.clone()),
                    Path(project.into()),
                    axum::Json(AdoptIssues {
                        issue_id: None,
                        all: true,
                    }),
                )
                .await
                .unwrap()
                .0;
                assert_eq!(response["adopted"].as_array().unwrap().len(), count);
                assert_eq!(response["failed"], json!([]));
                let store = state.store.lock().unwrap();
                assert_eq!(store.tickets(project).unwrap().len(), count);
                for id in &ids[..count] {
                    assert_eq!(
                        store
                            .missions_binding(&adopted_ticket_id(project, id))
                            .unwrap()
                            .unwrap()
                            .source_id
                            .as_deref(),
                        Some(id.as_str())
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn adopt_all_keeps_issue_local_failures_independent() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(config(directory.path()))
            .unwrap()
            .without_components();
        register(&state);
        let project = "missions-fixture";
        state
            .store
            .lock()
            .unwrap()
            .begin_component_enable(project)
            .unwrap();
        call(&state, project, &["init".into()]).await.unwrap();
        state
            .store
            .lock()
            .unwrap()
            .finish_component_enable(project)
            .unwrap();
        for title in ["Eligible".to_owned(), "x".repeat(201)] {
            call(
                &state,
                project,
                &["create".into(), format!("--title={title}")],
            )
            .await
            .unwrap();
        }
        let summary = adopt_open(&state, project).await.unwrap();
        assert_eq!(summary["adopted"].as_array().unwrap().len(), 1);
        assert_eq!(summary["adopted"][0]["title"], "Eligible");
        assert_eq!(summary["failed"].as_array().unwrap().len(), 1);
        assert!(summary["failed"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("cannot be a runtime ticket"));
    }

    /// A create Missions refused (it wrote nothing) is not left "started":
    /// the retry with the same key creates the ticket instead of reporting a
    /// lost source identity. From the runtime, create's own refusals are
    /// pre-validated inputs, so the refusal is simulated at the ledger: a
    /// started delivery with no record refuses, and once `deliver` releases
    /// it (as it does on a definite refusal) the same key creates.
    #[tokio::test]
    async fn missions_refused_create_can_be_retried_with_its_key() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(config(directory.path()))
            .unwrap()
            .without_components();
        register(&state);
        let original = legacy();
        let project = &original.project_id;
        state
            .store
            .lock()
            .unwrap()
            .begin_component_enable(project)
            .unwrap();
        call(&state, project, &["init".into()]).await.unwrap();
        state
            .store
            .lock()
            .unwrap()
            .finish_component_enable(project)
            .unwrap();
        let (stored, _) = state
            .store
            .lock()
            .unwrap()
            .create_ticket(&original, "refused-create")
            .unwrap();
        {
            let mut store = state.store.lock().unwrap();
            store.reserve_missions_delivery(&stored.id).unwrap();
            store.begin_missions_delivery(&stored.id).unwrap();
        }
        let stuck = create_projection(&state, &original, "refused-create")
            .await
            .unwrap_err();
        assert!(stuck.1.contains("already attempted"), "{}", stuck.1);
        assert!(state
            .store
            .lock()
            .unwrap()
            .abandon_missions_delivery(&stored.id)
            .unwrap());
        let (created, _) = create_projection(&state, &original, "refused-create")
            .await
            .unwrap();
        assert_eq!(created.source, TicketSource::Missions);
        assert_eq!(issues(&state, project).await.unwrap().len(), 1);
        // Once bound, nothing can release the delivery.
        assert!(!state
            .store
            .lock()
            .unwrap()
            .abandon_missions_delivery(&stored.id)
            .unwrap());
    }

    /// An uncertain edit whose content did land is still reconciled from its
    /// ledger row, never released and replaced.
    #[tokio::test]
    async fn an_uncertain_edit_that_landed_still_reconciles() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(config(directory.path()))
            .unwrap()
            .without_components();
        register(&state);
        let original = legacy();
        let project = &original.project_id;
        state
            .store
            .lock()
            .unwrap()
            .begin_component_enable(project)
            .unwrap();
        call(&state, project, &["init".into()]).await.unwrap();
        state
            .store
            .lock()
            .unwrap()
            .finish_component_enable(project)
            .unwrap();
        let (created, _) = create_projection(&state, &original, "landed-request")
            .await
            .unwrap();
        let changes = TicketRevision {
            title: Some("Landed".into()),
            ..Default::default()
        };
        let mut desired = created.clone();
        changes.apply(&mut desired);
        let description = serde_json::to_string(&Intent::from_ticket(&desired)).unwrap();
        let key = format!("ticket-update:{}:1", created.id);
        {
            let store = state.store.lock().unwrap();
            store
                .begin_component_operation(
                    project,
                    &key,
                    "ticket.update",
                    &ledger_request(&desired, &description),
                    &created.id,
                )
                .unwrap();
            store
                .mark_component_operation_attempted(project, &key)
                .unwrap();
        }
        let source_id = source(&state, &created).await.unwrap()["source_id"]
            .as_str()
            .unwrap()
            .to_owned();
        call(
            &state,
            project,
            &[
                "update".into(),
                source_id,
                format!("--title={}", desired.title),
                format!("--description={description}"),
                format!("--set-labels={}", label_list(&desired)),
            ],
        )
        .await
        .unwrap();
        let reconciled = update(&state, &created, 1, &changes).await.unwrap();
        assert_eq!(reconciled.title, "Landed");
        assert_eq!(reconciled.revision, 2);
        // A different edit at the same revision is still refused.
        let other = TicketRevision {
            title: Some("Other".into()),
            ..Default::default()
        };
        assert_eq!(
            update(&state, &created, 1, &other).await.unwrap_err().0,
            StatusCode::CONFLICT
        );
    }

    #[tokio::test]
    async fn native_projection_edit_and_reconciliation_need_no_legacy_handle() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(config(directory.path()))
            .unwrap()
            .without_components();
        register(&state);
        let original = legacy();
        let project = &original.project_id;
        state
            .store
            .lock()
            .unwrap()
            .begin_component_enable(project)
            .unwrap();
        call(&state, project, &["init".into()]).await.unwrap();
        state
            .store
            .lock()
            .unwrap()
            .finish_component_enable(project)
            .unwrap();
        let (created, fresh) = create_projection(&state, &original, "native-request")
            .await
            .unwrap();
        assert!(fresh);
        assert_eq!(created.source, TicketSource::Missions);
        let (replayed, fresh) = create_projection(&state, &original, "native-request")
            .await
            .unwrap();
        assert!(!fresh);
        assert_eq!(replayed.id, created.id);
        assert_eq!(issues(&state, project).await.unwrap().len(), 1);
        let changed = update(
            &state,
            &created,
            1,
            &TicketRevision {
                title: Some("Native edit".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(changed.title, "Native edit");
        assert_eq!(changed.revision, 2);
        assert_eq!(
            update(&state, &changed, 1, &TicketRevision::default())
                .await
                .unwrap_err()
                .0,
            StatusCode::CONFLICT
        );
        ensure_current(&state, &changed).await.unwrap();
        let source_id = source(&state, &changed).await.unwrap()["source_id"]
            .as_str()
            .unwrap()
            .to_owned();
        call(
            &state,
            project,
            &[
                "update".into(),
                source_id.clone(),
                "--title=External edit".into(),
            ],
        )
        .await
        .unwrap();
        assert_eq!(
            ensure_current(&state, &changed).await.unwrap_err().0,
            StatusCode::CONFLICT
        );
        let reconciled = reconcile(&state, &changed, 2).await.unwrap();
        assert_eq!(reconciled.title, "External edit");
        assert_eq!(reconciled.revision, 3);
        call(
            &state,
            project,
            &["update".into(), source_id, "--status=closed".into()],
        )
        .await
        .unwrap();
        let closed = reconcile(&state, &reconciled, 3).await.unwrap();
        assert_eq!(
            ensure_current(&state, &closed).await.unwrap_err().0,
            StatusCode::CONFLICT
        );
        let store = integrations::workspace(&state, project)
            .unwrap()
            .path()
            .join(".luuna/missions/issues.jsonl");
        let bytes = std::fs::read(&store).unwrap();
        std::fs::write(&store, b"invalid").unwrap();
        assert_eq!(
            source(&state, &closed).await.unwrap_err().0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(std::fs::read(&store).unwrap(), b"invalid");
        // A ticket left twice by a union merge: the refusal keeps Missions'
        // reason and names the repair instead of a bare "check the store".
        std::fs::write(&store, [bytes.as_slice(), &bytes].concat()).unwrap();
        let first: Value =
            serde_json::from_slice(bytes.split(|b| *b == b'\n').next().unwrap()).unwrap();
        let duplicated = first["id"].as_str().unwrap().to_owned();
        let refused = call(
            &state,
            project,
            &["update".into(), duplicated, "--title=x".into()],
        )
        .await
        .unwrap_err();
        assert_eq!(refused.0, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            refused
                .1
                .starts_with("Missions refused the request: Refusing to rewrite issues.jsonl"),
            "{}",
            refused.1
        );
        assert!(
            refused.1.contains("lu tickets doctor --fix"),
            "{}",
            refused.1
        );
        std::fs::write(store, bytes).unwrap();
        // The authenticated HTTP boundary also dispatches to the native path.
        use axum::{
            body::{to_bytes, Body},
            http::Request,
        };
        use tower::ServiceExt;
        let body = json!({
            "idempotency_key":"native-http", "title":"Native HTTP ticket",
            "intent":"Run through authenticated routes",
            "acceptance_criteria":["Native delivery remains idempotent"],
            "repository_ids":["app"]
        });
        let mut first_id = None;
        for (authenticated, expected) in [
            (false, StatusCode::UNAUTHORIZED),
            (true, StatusCode::CREATED),
            (true, StatusCode::OK),
        ] {
            let mut request = Request::builder()
                .method("POST")
                .uri(format!("/api/v1/projects/{project}/tickets"))
                .header("content-type", "application/json");
            if authenticated {
                request = request.header("authorization", format!("Bearer {}", state.config.token));
            }
            let response = crate::router(state.clone())
                .oneshot(request.body(Body::from(body.to_string())).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            if authenticated {
                let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
                let ticket: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(ticket["source"], "missions");
                let id = ticket["id"].as_str().unwrap().to_owned();
                if let Some(first) = &first_id {
                    assert_eq!(&id, first);
                }
                first_id = Some(id);
            }
        }
        assert_eq!(issues(&state, project).await.unwrap().len(), 2);
    }

    #[tokio::test]
    #[ignore = "requires pinned Bun and real component checkouts; run with --ignored"]
    async fn missions_real_migration_external_edit_reconciliation_and_dependency_gate() {
        let directory = tempfile::tempdir().unwrap();
        let state = new_state(config(directory.path()));
        register(&state);
        let original = legacy();
        state
            .store
            .lock()
            .unwrap()
            .create_ticket(&original, "legacy-request")
            .unwrap();
        let _ = integrations::enable(State(state.clone()), Path(original.project_id.clone()))
            .await
            .unwrap();
        let migrated = state
            .store
            .lock()
            .unwrap()
            .get_ticket(&original.id)
            .unwrap()
            .unwrap();
        assert_eq!(migrated.source, TicketSource::Missions);
        assert_eq!(migrated.id, original.id);
        assert_eq!(migrated.revision, 1);
        assert_eq!(migrated.created_at, original.created_at);
        let (replayed, created) = create_projection(&state, &original, "legacy-request")
            .await
            .unwrap();
        assert!(!created);
        assert_eq!(replayed.id, migrated.id);
        assert_eq!(issues(&state, &original.project_id).await.unwrap().len(), 1);
        let status = source(&state, &migrated).await.unwrap();
        let source_id = status["source_id"].as_str().unwrap();
        call(
            &state,
            &original.project_id,
            &[
                "update".into(),
                source_id.into(),
                "--title=Edited through the external CLI".into(),
            ],
        )
        .await
        .unwrap();
        assert_eq!(
            source(&state, &migrated).await.unwrap()["reconciliation_required"],
            true
        );
        assert_eq!(
            ensure_current(&state, &migrated).await.unwrap_err().0,
            StatusCode::CONFLICT
        );
        let reconciled = reconcile(&state, &migrated, 1).await.unwrap();
        assert_eq!(reconciled.revision, 2);
        assert_eq!(reconciled.title, "Edited through the external CLI");
        assert_eq!(
            reconcile(&state, &reconciled, 1).await.unwrap_err().0,
            StatusCode::CONFLICT
        );
        ensure_current(&state, &reconciled).await.unwrap();
        let blocker = call(
            &state,
            &original.project_id,
            &["create".into(), "--title=External dependency".into()],
        )
        .await
        .unwrap();
        call(
            &state,
            &original.project_id,
            &[
                "block".into(),
                source_id.into(),
                "--by".into(),
                blocker["id"].as_str().unwrap().into(),
            ],
        )
        .await
        .unwrap();
        let blocked = reconcile(&state, &reconciled, 2).await.unwrap();
        assert_eq!(
            ensure_current(&state, &blocked).await.unwrap_err().0,
            StatusCode::CONFLICT
        );
        call(
            &state,
            &original.project_id,
            &[
                "update".into(),
                blocker["id"].as_str().unwrap().into(),
                "--status=closed".into(),
            ],
        )
        .await
        .unwrap();
        // A dependency revision is part of the source fingerprint too.
        assert_eq!(
            ensure_current(&state, &blocked).await.unwrap_err().0,
            StatusCode::CONFLICT
        );
        let ready = reconcile(&state, &blocked, 3).await.unwrap();
        ensure_current(&state, &ready).await.unwrap();
        assert!(!state.config.data_dir.join("unused-developer-root").exists());
    }

    #[tokio::test]
    async fn missions_real_type_priority_and_labels_are_missions_fields() {
        let directory = tempfile::tempdir().unwrap();
        let state = new_state(config(directory.path()));
        register(&state);
        let mut original = legacy();
        original.ticket_type = TicketType::Bug;
        original.priority = 1;
        original.labels = vec!["ui".into()];
        state
            .store
            .lock()
            .unwrap()
            .create_ticket(&original, "legacy-request")
            .unwrap();
        let _ = integrations::enable(State(state.clone()), Path(original.project_id.clone()))
            .await
            .unwrap();
        let migrated = state
            .store
            .lock()
            .unwrap()
            .get_ticket(&original.id)
            .unwrap()
            .unwrap();
        assert_eq!(migrated.ticket_type, TicketType::Bug);
        assert_eq!(migrated.priority, 1);
        assert_eq!(migrated.labels, vec!["ui".to_owned()]);
        let source_id = source(&state, &migrated).await.unwrap()["source_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let shown = call(
            &state,
            &migrated.project_id,
            &["show".into(), source_id.clone()],
        )
        .await
        .unwrap();
        assert_eq!(shown["issue"]["type"], "bug");
        assert_eq!(shown["issue"]["priority"], 1);
        assert_eq!(shown["issue"]["labels"], json!([marker(&migrated), "ui"]));
        // An edit of the triage fields goes through Missions and keeps the marker.
        let changes = TicketRevision {
            ticket_type: Some(TicketType::Feature),
            priority: Some(3),
            labels: Some(vec!["docs".into(), "later".into()]),
            ..Default::default()
        };
        let edited = update(&state, &migrated, 1, &changes).await.unwrap();
        assert_eq!(edited.revision, 2);
        assert_eq!(edited.ticket_type, TicketType::Feature);
        assert_eq!(edited.priority, 3);
        assert_eq!(edited.labels, vec!["docs".to_owned(), "later".to_owned()]);
        let shown = call(&state, &migrated.project_id, &["show".into(), source_id])
            .await
            .unwrap();
        assert_eq!(
            shown["issue"]["labels"],
            json!([marker(&migrated), "docs", "later"])
        );
        ensure_current(&state, &edited).await.unwrap();
        // Clearing them returns every field to its default.
        let cleared = TicketRevision {
            ticket_type: Some(TicketType::Task),
            priority: Some(DEFAULT_TICKET_PRIORITY),
            labels: Some(vec![]),
            ..Default::default()
        };
        let plain = update(&state, &edited, 2, &cleared).await.unwrap();
        assert_eq!(plain.revision, 3);
        assert!(plain.labels.is_empty());
        assert!(plain.ticket_type.is_task());
        assert_eq!(plain.priority, DEFAULT_TICKET_PRIORITY);
        // An edit that names only the current values changes nothing.
        assert_eq!(
            update(&state, &plain, 3, &cleared).await.unwrap_err().0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    #[tokio::test]
    #[ignore = "requires pinned Bun and real component checkouts; run with --ignored"]
    async fn missions_real_uncertain_ticket_edit_reconciles_on_retry() {
        let directory = tempfile::tempdir().unwrap();
        let state = new_state(config(directory.path()));
        register(&state);
        let original = legacy();
        state
            .store
            .lock()
            .unwrap()
            .create_ticket(&original, "legacy-request")
            .unwrap();
        let _ = integrations::enable(State(state.clone()), Path(original.project_id.clone()))
            .await
            .unwrap();
        let migrated = state
            .store
            .lock()
            .unwrap()
            .get_ticket(&original.id)
            .unwrap()
            .unwrap();
        let changes = TicketRevision {
            title: Some("Edited by Luuna, response lost".into()),
            ..Default::default()
        };
        // The first attempt wrote to Missions and lost its response before
        // reconciling: the ledger holds the attempted intent and the source
        // holds the requested content while the projection still holds the
        // pre-edit fingerprint.
        let mut desired = migrated.clone();
        changes.apply(&mut desired);
        let description = serde_json::to_string(&Intent::from_ticket(&desired)).unwrap();
        let key = format!("ticket-update:{}:1", migrated.id);
        state
            .store
            .lock()
            .unwrap()
            .begin_component_operation(
                &migrated.project_id,
                &key,
                "ticket.update",
                &json!({"title": desired.title, "description": description}),
                &migrated.id,
            )
            .unwrap();
        state
            .store
            .lock()
            .unwrap()
            .mark_component_operation_attempted(&migrated.project_id, &key)
            .unwrap();
        let source_id = source(&state, &migrated).await.unwrap()["source_id"]
            .as_str()
            .unwrap()
            .to_owned();
        call(
            &state,
            &migrated.project_id,
            &[
                "update".into(),
                source_id,
                format!("--title={}", desired.title),
                format!("--description={description}"),
            ],
        )
        .await
        .unwrap();
        // The retry of the same edit is reconciled, not refused as an external edit.
        let edited = update(&state, &migrated, 1, &changes).await.unwrap();
        assert_eq!(edited.revision, 2);
        assert_eq!(edited.title, "Edited by Luuna, response lost");
        // A genuinely external edit of the new revision is still refused.
        call(
            &state,
            &migrated.project_id,
            &[
                "update".into(),
                source(&state, &edited).await.unwrap()["source_id"]
                    .as_str()
                    .unwrap()
                    .into(),
                "--title=Edited outside Luuna".into(),
            ],
        )
        .await
        .unwrap();
        let other = TicketRevision {
            title: Some("Another Luuna edit".into()),
            ..Default::default()
        };
        assert_eq!(
            update(&state, &edited, 2, &other).await.unwrap_err().0,
            StatusCode::CONFLICT
        );
    }

    #[tokio::test]
    #[ignore = "requires pinned Bun and real component checkouts; run with --ignored"]
    async fn missions_real_uncertain_create_reconciles_after_runtime_restart() {
        let directory = tempfile::tempdir().unwrap();
        let settings = config(directory.path());
        let state = new_state(settings.clone());
        register(&state);
        let original = legacy();
        state
            .store
            .lock()
            .unwrap()
            .create_ticket(&original, "retry-key")
            .unwrap();
        state
            .store
            .lock()
            .unwrap()
            .reserve_missions_delivery(&original.id)
            .unwrap();
        state
            .store
            .lock()
            .unwrap()
            .begin_missions_delivery(&original.id)
            .unwrap();
        state
            .store
            .lock()
            .unwrap()
            .begin_component_enable(&original.project_id)
            .unwrap();
        let workspace = integrations::workspace(&state, &original.project_id).unwrap();
        std::fs::create_dir_all(workspace.path()).unwrap();
        call(&state, &original.project_id, &["init".into()])
            .await
            .unwrap();
        let description = serde_json::to_string(&Intent::from_ticket(&original)).unwrap();
        let created = call(
            &state,
            &original.project_id,
            &[
                "create".into(),
                format!("--title={}", original.title),
                format!("--description={description}"),
                format!("--labels={}", marker(&original)),
            ],
        )
        .await
        .unwrap();
        // The second identity survives removal of the label by an external CLI.
        call(
            &state,
            &original.project_id,
            &[
                "update".into(),
                created["id"].as_str().unwrap().into(),
                "--set-labels=".into(),
            ],
        )
        .await
        .unwrap();
        // Simulate loss after successful CLI create but before SQLite acknowledgement.
        drop(state);
        let restarted = new_state(settings);
        let _ = integrations::enable(State(restarted.clone()), Path(original.project_id.clone()))
            .await
            .unwrap();
        assert_eq!(
            issues(&restarted, &original.project_id)
                .await
                .unwrap()
                .len(),
            1
        );
        let ticket = restarted
            .store
            .lock()
            .unwrap()
            .get_ticket(&original.id)
            .unwrap()
            .unwrap();
        assert_eq!(ticket.source, TicketSource::Missions);
        assert_eq!(ticket.revision, 1);
        ensure_current(&restarted, &ticket).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires pinned Bun and real component checkouts; run with --ignored"]
    async fn missions_real_uncertain_missing_duplicate_and_unavailable_fail_closed() {
        let directory = tempfile::tempdir().unwrap();
        let state = new_state(config(directory.path()));
        register(&state);
        let original = legacy();
        let _ = integrations::enable(State(state.clone()), Path(original.project_id.clone()))
            .await
            .unwrap();
        state
            .store
            .lock()
            .unwrap()
            .create_ticket(&original, "uncertain")
            .unwrap();
        state
            .store
            .lock()
            .unwrap()
            .reserve_missions_delivery(&original.id)
            .unwrap();
        state
            .store
            .lock()
            .unwrap()
            .begin_missions_delivery(&original.id)
            .unwrap();
        assert_eq!(
            deliver(&state, &original).await.unwrap_err().0,
            StatusCode::CONFLICT
        );
        assert!(issues(&state, &original.project_id)
            .await
            .unwrap()
            .is_empty());
        let description = serde_json::to_string(&Intent::from_ticket(&original)).unwrap();
        for _ in 0..2 {
            call(
                &state,
                &original.project_id,
                &[
                    "create".into(),
                    format!("--title={}", original.title),
                    format!("--description={description}"),
                    format!("--labels={}", marker(&original)),
                ],
            )
            .await
            .unwrap();
        }
        assert_eq!(
            deliver(&state, &original).await.unwrap_err().0,
            StatusCode::CONFLICT
        );
        assert_eq!(issues(&state, &original.project_id).await.unwrap().len(), 2);
        let mut unavailable = state.clone();
        unavailable.components = None;
        let mut next = original.clone();
        next.id = "ticket-unavailable".into();
        // Missing legacy tools no longer makes a valid native store unavailable.
        let (native, created) = create_projection(&unavailable, &next, "unavailable")
            .await
            .unwrap();
        assert!(created);
        assert_eq!(native.source, TicketSource::Missions);
        assert_eq!(issues(&state, &original.project_id).await.unwrap().len(), 3);
    }
}

#[cfg(test)]
#[path = "missions_source_hash_tests.rs"]
mod source_hash_tests;

#[cfg(test)]
#[path = "missions_status_tests.rs"]
mod status_tests;
