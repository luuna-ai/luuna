//! Standing approval policy (ADR 0103, ADR 0105). A person writes a project's
//! policy through `PUT /api/v1/projects/{id}/approval-policy` with an
//! acknowledgement; no other route and no runtime code writes it. The runtime
//! judges one exact plan revision against every rule in [`try_approve`]; when
//! all pass it records an ordinary approval through the same gates a person's
//! approval passes, named `policy:<hash prefix>`, and drives the plan
//! hands-off. Any failing rule leaves the plan waiting for a person.
use crate::{
    internal,
    projects::storage_error,
    writer::{autopilot::HandsOff, record_approval_locked, ApprovePlan, PolicyApproval},
    ApiError, AppState,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Utc};
use luuna_domain::{
    glob_covers, glob_matches, glob_touches, text_names_file, valid_policy_acknowledgement,
    valid_project_id, Approval, ApprovalPolicy, ApprovalPolicyRecord, BaselineStatus, PlanRevision,
    PolicyRuleResult, Ticket, POLICY_APPROVER_PREFIX,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};

/// Files listed under one writer path at the plan's base, at most.
const MAX_LISTED_FILES: usize = 50_000;
const LIST_TIMEOUT: Duration = Duration::from_secs(30);

/// `GET` view of a project's policy; revision 0 means none was ever set.
#[derive(Serialize)]
pub struct PolicyView {
    pub project_id: String,
    pub revision: u64,
    pub hash: Option<String>,
    pub policy: Option<ApprovalPolicy>,
    pub acknowledged_by: Option<String>,
    pub updated_at: Option<String>,
}

impl PolicyView {
    fn of(project_id: &str, record: Option<ApprovalPolicyRecord>) -> Self {
        match record {
            Some(r) => Self {
                project_id: r.project_id,
                revision: r.revision,
                hash: r.hash,
                policy: r.policy,
                acknowledged_by: Some(r.acknowledged_by),
                updated_at: Some(r.updated_at),
            },
            None => Self {
                project_id: project_id.to_owned(),
                revision: 0,
                hash: None,
                policy: None,
                acknowledged_by: None,
                updated_at: None,
            },
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetPolicy {
    pub expected_revision: u64,
    /// The person acknowledging the policy; never an agent or a policy.
    pub acknowledged_by: String,
    pub policy: Option<ApprovalPolicy>,
}

/// The result of judging one plan revision against the project's policy.
#[derive(Serialize, Clone, Debug)]
pub struct ApprovalOutcome {
    pub approved: bool,
    /// Capacity is not a failed policy rule; no person needs to retry it.
    pub deferred: bool,
    pub plan_id: String,
    pub plan_revision: u64,
    pub plan_hash: String,
    pub policy_id: String,
    pub policy_revision: u64,
    pub policy_hash: String,
    /// `policy:<hash prefix>` when approved.
    pub approved_by: Option<String>,
    pub rules: Vec<PolicyRuleResult>,
    /// The names of the rules that failed; a person approves instead.
    pub failing: Vec<String>,
    pub approval: Option<Approval>,
    pub run_id: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ApproveByPolicy {}

fn unprocessable(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::UNPROCESSABLE_ENTITY, message.into())
}

fn project_not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "project not found".into())
}

/// `GET /api/v1/projects/{id}/approval-policy`.
pub async fn get_policy(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
) -> Result<Json<PolicyView>, ApiError> {
    if !valid_project_id(&project_id) {
        return Err(project_not_found());
    }
    let store = state.store.lock().map_err(internal)?;
    store
        .get_project(&project_id)
        .map_err(internal)?
        .ok_or_else(project_not_found)?;
    let record = store.approval_policy(&project_id).map_err(internal)?;
    Ok(Json(PolicyView::of(&project_id, record)))
}

/// `PUT /api/v1/projects/{id}/approval-policy`: the only way a policy is
/// written, by a person who acknowledges it by name.
pub async fn put_policy(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    Json(request): Json<SetPolicy>,
) -> Result<Json<PolicyView>, ApiError> {
    if !valid_project_id(&project_id) {
        return Err(project_not_found());
    }
    if !valid_policy_acknowledgement(&request.acknowledged_by) {
        return Err(unprocessable(
            "acknowledged_by must name the person acknowledging the policy; agents and policies cannot",
        ));
    }
    if let Some(policy) = &request.policy {
        policy
            .validate()
            .map_err(|e| unprocessable(e.to_string()))?;
        expiry(policy).map_err(unprocessable)?;
    }
    let _components = state.component_locks.lock().await;
    let record = {
        let mut store = state.store.lock().map_err(internal)?;
        store
            .set_approval_policy(
                &project_id,
                request.expected_revision,
                request.policy,
                &request.acknowledged_by,
            )
            .map_err(storage_error)?
    };
    luuna_storage::write_approval_policy_file(&state.config.data_dir, &record).map_err(internal)?;
    Ok(Json(PolicyView::of(&project_id, Some(record))))
}

/// `POST /api/v1/plans/{id}/approvals/policy`: judge the plan's latest
/// revision against its project's policy. 201 when the policy approved it,
/// 200 with the failing rules when a person must approve.
pub async fn approve_by_policy(
    State(state): State<AppState>,
    Path(plan_id): Path<String>,
    Json(_request): Json<ApproveByPolicy>,
) -> Result<(StatusCode, Json<ApprovalOutcome>), ApiError> {
    match try_approve(&state, &plan_id).await? {
        Some(outcome) if outcome.approved => Ok((StatusCode::CREATED, Json(outcome))),
        Some(outcome) => Ok((StatusCode::OK, Json(outcome))),
        None => Err(unprocessable(
            "the plan's project has no approval policy; a person approves it",
        )),
    }
}

fn expiry(policy: &ApprovalPolicy) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(&policy.expires_at)
        .map(|t| t.with_timezone(&Utc))
        .map_err(|_| "approval policy: expires_at must be an RFC 3339 time".to_owned())
}

/// What the rules read, gathered under one store lock.
struct Inputs {
    plan: PlanRevision,
    ticket: Ticket,
    record: ApprovalPolicyRecord,
    policy: ApprovalPolicy,
    policy_hash: String,
    manifest: Option<(String, u32)>,
    repositories: BTreeMap<String, String>,
    baselines: BTreeMap<String, Option<luuna_domain::BaselineEvidence>>,
}

/// Judge the latest revision of `plan_id` against its project's policy and,
/// when every rule passes, approve it as the policy and enable hands-off.
/// `Ok(None)` when the project has no policy.
pub(crate) async fn try_approve(
    state: &AppState,
    plan_id: &str,
) -> Result<Option<ApprovalOutcome>, ApiError> {
    let settings = HandsOff {
        provider: state.config.provider.clone(),
        model: state.config.model.clone(),
    };
    try_approve_with(state, plan_id, settings).await
}

/// [`try_approve`], driving an approved plan with the provider and model a
/// caller (such as a scouting run's request) named.
pub(crate) async fn try_approve_with(
    state: &AppState,
    plan_id: &str,
    settings: HandsOff,
) -> Result<Option<ApprovalOutcome>, ApiError> {
    let _components = state.component_locks.lock().await;
    let plan_not_found = || ApiError(StatusCode::NOT_FOUND, "plan not found".into());
    if plan_id.is_empty() || plan_id.len() > 128 {
        return Err(plan_not_found());
    }
    let inputs = {
        let store = state.store.lock().map_err(internal)?;
        let plan = store
            .latest_plan(plan_id)
            .map_err(internal)?
            .ok_or_else(plan_not_found)?;
        let Some(record) = store.approval_policy(&plan.project_id).map_err(internal)? else {
            return Ok(None);
        };
        let (Some(policy), Some(policy_hash)) = (record.policy.clone(), record.hash.clone()) else {
            return Ok(None);
        };
        let ticket = store
            .get_ticket(&plan.ticket_id)
            .map_err(internal)?
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "ticket not found".into()))?;
        let manifest = store
            .current_manifest(&plan.project_id)
            .map_err(internal)?
            .map(|m| (m.hash, m.manifest.policy.max_task_repairs));
        let repositories = store
            .repositories(&plan.project_id)
            .map_err(internal)?
            .into_iter()
            .map(|r| (r.repository_id, r.local_path))
            .collect();
        let mut baselines = BTreeMap::new();
        for repository in plan.permissions.repositories.keys() {
            baselines.insert(
                repository.clone(),
                store
                    .latest_baseline(&plan.project_id, repository)
                    .map_err(internal)?,
            );
        }
        Inputs {
            plan,
            ticket,
            record,
            policy,
            policy_hash,
            manifest,
            repositories,
            baselines,
        }
    };
    crate::missions::ensure_current(state, &inputs.ticket).await?;
    let rules = evaluate(state, &inputs).await;
    let failing: Vec<String> = rules
        .iter()
        .filter(|r| !r.passed)
        .map(|r| r.rule.clone())
        .collect();
    let digest = inputs
        .policy_hash
        .strip_prefix("sha256:")
        .unwrap_or(&inputs.policy_hash);
    let approved_by = format!(
        "{POLICY_APPROVER_PREFIX}{}",
        &digest[..digest.len().min(12)]
    );
    let mut outcome = ApprovalOutcome {
        approved: false,
        deferred: false,
        plan_id: inputs.plan.id.clone(),
        plan_revision: inputs.plan.revision,
        plan_hash: inputs.plan.hash.clone(),
        policy_id: inputs.record.project_id.clone(),
        policy_revision: inputs.record.revision,
        policy_hash: inputs.policy_hash.clone(),
        approved_by: None,
        rules: rules.clone(),
        failing,
        approval: None,
        run_id: None,
    };
    if !outcome.failing.is_empty() {
        return Ok(Some(outcome));
    }
    let request = ApprovePlan {
        plan_revision: inputs.plan.revision,
        plan_hash: inputs.plan.hash.clone(),
        approved_by: approved_by.clone(),
        hands_off: Some(settings),
    };
    let policy = PolicyApproval {
        policy_id: Some(inputs.record.project_id.clone()),
        policy_hash: Some(inputs.policy_hash.clone()),
        rules,
    };
    let (approval, run) = match record_approval_locked(state, &inputs.plan.id, request, policy)
        .await
    {
        Ok(result) => result,
        Err(ApiError(StatusCode::CONFLICT, detail)) if detail.starts_with("approval_capacity:") => {
            outcome.deferred = true;
            return Ok(Some(outcome));
        }
        Err(error) => return Err(error),
    };
    outcome.approved = true;
    outcome.approved_by = Some(approved_by);
    outcome.approval = Some(approval);
    outcome.run_id = Some(run.id);
    Ok(Some(outcome))
}

fn rule(rule: &str, passed: bool, detail: impl Into<String>) -> PolicyRuleResult {
    PolicyRuleResult {
        rule: rule.to_owned(),
        passed,
        detail: detail.into(),
    }
}

/// Every writer path of the plan, by repository: its permissions, which
/// bound every task's paths.
fn writer_paths(plan: &PlanRevision) -> Vec<(String, String)> {
    plan.permissions
        .repositories
        .iter()
        .flat_map(|(repo, paths)| paths.iter().map(move |p| (repo.clone(), p.clone())))
        .collect()
}

/// Files that exist under `prefix` at `commit`; `None` when they cannot be
/// listed, which fails the rules that need them.
async fn files_under(
    state: &AppState,
    checkout: Option<&String>,
    commit: Option<&String>,
    prefix: &str,
) -> Option<Vec<String>> {
    let (checkout, commit) = (checkout?, commit?);
    let mut command = tokio::process::Command::new(&state.config.git_program);
    command
        .arg("-C")
        .arg(checkout)
        .args(["ls-tree", "-r", "-z", "--name-only", commit, "--", prefix])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(LIST_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let files: Vec<String> = output
        .stdout
        .split(|b| *b == 0)
        .filter(|f| !f.is_empty())
        .map(|f| String::from_utf8_lossy(f).into_owned())
        .collect();
    (files.len() <= MAX_LISTED_FILES).then_some(files)
}

/// The plan's budgets against the policy's maxima.
fn budget_rules(budgets: &luuna_domain::Budgets, policy: &ApprovalPolicy) -> Vec<PolicyRuleResult> {
    let mut rules = Vec::new();
    let cost_limit = (policy.max_cost_usd * 1_000_000.0).round() as u64;
    rules.push(rule(
        "max_cost_usd",
        budgets.cost_usd_micros <= cost_limit,
        format!(
            "plan budget {} USD, policy maximum {} USD",
            budgets.cost_usd_micros as f64 / 1_000_000.0,
            policy.max_cost_usd
        ),
    ));
    rules.push(rule(
        "max_attempts",
        budgets.max_attempts <= policy.max_attempts,
        format!(
            "plan {} attempts, policy maximum {}",
            budgets.max_attempts, policy.max_attempts
        ),
    ));
    rules.push(rule(
        "max_workers",
        budgets.max_workers <= policy.max_workers,
        format!(
            "plan {} workers, policy maximum {}",
            budgets.max_workers, policy.max_workers
        ),
    ));
    rules
}

async fn evaluate(state: &AppState, inputs: &Inputs) -> Vec<PolicyRuleResult> {
    let plan = &inputs.plan;
    let policy = &inputs.policy;
    let mut rules = Vec::new();

    let mut repositories: Vec<&String> = plan.permissions.repositories.keys().collect();
    repositories.extend(plan.tasks.iter().map(|t| &t.repository_id));
    repositories.sort();
    repositories.dedup();
    let outside: Vec<&String> = repositories
        .iter()
        .filter(|r| !policy.repositories.contains(r))
        .copied()
        .collect();
    rules.push(if outside.is_empty() {
        rule(
            "repositories",
            true,
            "every repository of the plan is allowed",
        )
    } else {
        rule(
            "repositories",
            false,
            format!("not allowed by the policy: {outside:?}"),
        )
    });

    let paths = writer_paths(plan);
    let uncovered: Vec<String> = paths
        .iter()
        .filter(|(_, p)| !policy.allowed_paths.iter().any(|g| glob_covers(g, p)))
        .map(|(r, p)| format!("{r}:{p}"))
        .collect();
    rules.push(if uncovered.is_empty() {
        rule(
            "allowed_paths",
            true,
            "every writer path is inside an allowed glob",
        )
    } else {
        rule(
            "allowed_paths",
            false,
            format!("writer paths outside allowed_paths: {uncovered:?}"),
        )
    });

    // The files each writer path holds at the plan's base.
    let needs_listing = !policy.forbidden_paths.is_empty() || !policy.forbid.is_empty();
    let mut listings: Vec<(String, String, Option<Vec<String>>)> = Vec::new();
    for (repo, path) in &paths {
        let files = if needs_listing && path != "." {
            files_under(
                state,
                inputs.repositories.get(repo),
                plan.base_commits.get(repo),
                path,
            )
            .await
        } else {
            Some(Vec::new())
        };
        listings.push((repo.clone(), path.clone(), files));
    }
    // With `only_named`, a file that merely lies in a writer's folder counts
    // only when the criteria of a task in its repository name it
    // (luuna-15d2): `crates/x` holding `crates/x/Cargo.toml` is not a
    // dependency change unless the plan says it is. The writer may still
    // edit any file in its folder, so the pre-push check refuses a
    // policy-approved candidate that changes a forbidden file
    // (`crate::policy::scan_repository`).
    let named = |repo: &str, file: &str| {
        plan.tasks
            .iter()
            .filter(|task| task.repository_id == repo)
            .flat_map(|task| &task.acceptance_criteria)
            .any(|criterion| text_names_file(criterion, file))
    };
    let touched = |globs: &[&str], only_named: bool| -> Vec<String> {
        let mut hits = Vec::new();
        for (repo, path, files) in &listings {
            let Some(files) = files else {
                hits.push(format!(
                    "{repo}:{path} (files at the base could not be listed)"
                ));
                continue;
            };
            for glob in globs {
                // The writer path is the file, lies under a match, holds the
                // glob's literal location or is the whole repository.
                let reached = glob_touches(glob, path, &[]);
                let mut held = files.iter().filter(|f| glob_matches(glob, f));
                let example = if only_named {
                    held.find(|f| named(repo, f))
                        .map(|f| format!(" ({f}, named in the plan's criteria)"))
                } else {
                    held.next().map(|f| format!(" ({f})"))
                };
                if reached || example.is_some() {
                    hits.push(format!(
                        "{repo}:{path} touches {glob}{}",
                        example.unwrap_or_default()
                    ));
                }
            }
        }
        hits
    };

    let forbidden: Vec<&str> = policy.forbidden_paths.iter().map(String::as_str).collect();
    let hits = if forbidden.is_empty() {
        Vec::new()
    } else {
        touched(&forbidden, false)
    };
    rules.push(if hits.is_empty() {
        rule(
            "forbidden_paths",
            true,
            "no writer path reaches a forbidden glob",
        )
    } else {
        rule("forbidden_paths", false, hits.join("; "))
    });

    rules.extend(budget_rules(&plan.budgets, policy));
    rules.push(match &inputs.manifest {
        Some((hash, repairs)) if *hash == plan.manifest_hash => {
            let repairs = plan.repair_allowance(*repairs);
            rule(
                "max_repairs",
                repairs <= policy.max_repairs,
                format!(
                    "plan allows {repairs} repairs, policy maximum {}",
                    policy.max_repairs
                ),
            )
        }
        _ => rule(
            "max_repairs",
            false,
            "the plan does not bind the project's current manifest",
        ),
    });

    let mut kinds = Vec::new();
    for kind in &policy.forbid {
        let hits = touched(kind.patterns(), true);
        if !hits.is_empty() {
            kinds.push(format!("{}: {}", kind.as_str(), hits.join(", ")));
        }
    }
    rules.push(if kinds.is_empty() {
        rule("forbid", true, "no forbidden kind of change is reachable")
    } else {
        rule("forbid", false, kinds.join("; "))
    });

    rules.push(if !policy.require_passing_baseline {
        rule("baseline", true, "the policy does not require a baseline")
    } else {
        let mut missing = Vec::new();
        for repo in plan.permissions.repositories.keys() {
            let ok = inputs
                .baselines
                .get(repo)
                .and_then(Option::as_ref)
                .is_some_and(|b| {
                    b.status == BaselineStatus::Passed
                        && b.identity.manifest_hash == plan.manifest_hash
                        && plan.base_commits.get(repo) == Some(&b.identity.commit)
                });
            if !ok {
                missing.push(repo.clone());
            }
        }
        if missing.is_empty() {
            rule(
                "baseline",
                true,
                "a passing baseline binds each repository's planned base",
            )
        } else {
            rule(
                "baseline",
                false,
                format!("no passing baseline at the plan's base for {missing:?}"),
            )
        }
    });

    rules.push(match expiry(policy) {
        Ok(at) if Utc::now() < at => {
            rule("expiry", true, format!("expires at {}", policy.expires_at))
        }
        Ok(_) => rule("expiry", false, format!("expired at {}", policy.expires_at)),
        Err(error) => rule("expiry", false, error),
    });

    rules.push(rule(
        "ticket_revision",
        plan.ticket_revision == inputs.ticket.revision,
        format!(
            "plan binds ticket revision {}, current {}",
            plan.ticket_revision, inputs.ticket.revision
        ),
    ));
    rules
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> ApprovalPolicy {
        ApprovalPolicy {
            schema: luuna_domain::APPROVAL_POLICY_SCHEMA.into(),
            repositories: vec!["app".into()],
            allowed_paths: vec!["src/**".into()],
            forbidden_paths: Vec::new(),
            max_cost_usd: 2.5,
            max_attempts: 3,
            max_workers: 2,
            max_repairs: 1,
            forbid: Vec::new(),
            require_passing_baseline: false,
            expires_at: "2099-01-01T00:00:00Z".into(),
        }
    }

    fn failing(budgets: luuna_domain::Budgets) -> Vec<String> {
        budget_rules(&budgets, &policy())
            .into_iter()
            .filter(|r| !r.passed)
            .map(|r| r.rule)
            .collect()
    }

    #[test]
    fn each_budget_is_bounded_by_its_maximum() {
        let within = luuna_domain::Budgets {
            max_workers: 2,
            max_attempts: 3,
            timeout_seconds: 600,
            cost_usd_micros: 2_500_000,
        };
        assert!(failing(within.clone()).is_empty());
        let over = |f: fn(&mut luuna_domain::Budgets)| {
            let mut b = within.clone();
            f(&mut b);
            failing(b)
        };
        assert_eq!(over(|b| b.max_workers = 3), ["max_workers"]);
        assert_eq!(over(|b| b.max_attempts = 4), ["max_attempts"]);
        assert_eq!(over(|b| b.cost_usd_micros = 2_500_001), ["max_cost_usd"]);
    }
}
