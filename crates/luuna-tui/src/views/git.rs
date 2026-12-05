//! The Git tab and project switching (ADR 0096).
//!
//! The Git tab is a lazygit-style view of one registered checkout: the changed paths with their
//! staged and unstaged letters, the selected path's diff, branches, recent commits and stashes.
//! Single keys stage, commit, branch, fetch, pull, push and stash through `git-do`, the same
//! command an agent runs as `lu repos git-do`; nothing here discards work.
//!
//! Switching moves the whole window to another project's checkout once nothing is unfinished,
//! as running `lu` there would; one project per window (ADR 0074) still holds.
use super::*;
use crate::protocol::safe_text;

/// The checkout whose files are on screen: every action goes there. Before the first
/// answer it is the one chosen with [ and ], else the runtime's default.
pub(super) fn git_repository(app: &AppState) -> String {
    let shown = text(&snapshot(app, "git"), "repository_id");
    if shown.is_empty() {
        app.workbench.git_repository.clone().unwrap_or_default()
    } else {
        shown
    }
}

/// `git` read flags: the chosen repository, when one was chosen.
pub(super) fn git_flags(app: &AppState) -> Map<String, Value> {
    let mut flags = Map::new();
    if let Some(repository) = &app.workbench.git_repository {
        flags.insert("repository".into(), json!(repository));
    }
    flags
}

/// The changed path under the cursor.
fn git_file(app: &AppState) -> Option<Value> {
    rows(app).get(app.workbench.cursor).cloned()
}

fn has_unstaged(file: &Value) -> bool {
    text(file, "worktree") != "." || text(file, "kind") == "untracked"
}
fn has_staged(file: &Value) -> bool {
    !matches!(text(file, "index").as_str(), "." | "?") && text(file, "kind") != "conflicted"
}

fn act(app: &mut AppState, action: &str, flags: Map<String, Value>) {
    if app.active_request.is_some() {
        app.status = "Wait for this request, or Esc to stop waiting.".into();
        return;
    }
    let p = project(app);
    let mut flags = flags;
    let repository = git_repository(app);
    if !repository.is_empty() {
        flags.insert("repository".into(), json!(repository));
    }
    app.status = format!("git {action}…");
    app.invoke("git-do", vec![p, action.into()], flags, false);
    app.mode = Mode::Workbench;
}

/// Reads the selected path's diff: what is not staged yet, or what is staged when nothing else is.
pub(super) fn git_diff(app: &mut AppState) {
    let Some(file) = git_file(app) else {
        return;
    };
    let mut flags = git_flags(app);
    let repository = git_repository(app);
    if !repository.is_empty() {
        flags.insert("repository".into(), json!(repository));
    }
    if !has_unstaged(&file) {
        flags.insert("staged".into(), json!(true));
    }
    read(
        app,
        "git-diff",
        vec![project(app), text(&file, "path")],
        flags,
    );
}

/// The Git tab's keys; false for keys the generic handler keeps (movement, refresh, Esc).
pub(super) fn git_key(app: &mut AppState, code: KeyCode) -> bool {
    let p = project(app);
    if p.is_empty() {
        if matches!(code, KeyCode::Char(_)) && !matches!(code, KeyCode::Char('r')) {
            app.status = no_project(app);
            return true;
        }
        return false;
    }
    let repository = git_repository(app);
    let paths = |file: &Value| {
        let mut flags = Map::new();
        flags.insert("path".into(), json!([text(file, "path")]));
        flags
    };
    match code {
        KeyCode::Enter | KeyCode::Char('d') => git_diff(app),
        // Space stages the selected path, or unstages it when it is fully staged.
        KeyCode::Char(' ') => {
            let Some(file) = git_file(app) else {
                app.status = "Nothing to stage: the checkout is clean.".into();
                return true;
            };
            if has_unstaged(&file) {
                act(app, "stage", paths(&file));
            } else if has_staged(&file) {
                act(app, "unstage", paths(&file));
            }
        }
        KeyCode::Char('a') => act(app, "stage", Map::new()),
        KeyCode::Char('u') => act(app, "unstage", Map::new()),
        KeyCode::Char('c') => {
            let staged = rows(app).iter().any(has_staged);
            if !staged {
                app.status =
                    "Nothing is staged. Space stages the selected path; a stages every change."
                        .into();
                return true;
            }
            prefill(
                app,
                "git-do",
                vec![
                    ("project", p),
                    ("action", "commit".into()),
                    ("repository", repository),
                ],
            );
        }
        KeyCode::Char('b') => prefill(
            app,
            "git-do",
            vec![
                ("project", p),
                ("action", "switch".into()),
                ("repository", repository),
            ],
        ),
        KeyCode::Char('n') => prefill(
            app,
            "git-do",
            vec![
                ("project", p),
                ("action", "create-branch".into()),
                ("repository", repository),
            ],
        ),
        KeyCode::Char('f') => act(app, "fetch", Map::new()),
        KeyCode::Char('p') => act(app, "pull", Map::new()),
        KeyCode::Char('P') => act(app, "push", Map::new()),
        KeyCode::Char('s') => act(app, "stash", Map::new()),
        KeyCode::Char('S') => act(app, "stash-pop", Map::new()),
        // Another repository only once nothing is pending: an answer for this one
        // must never be shown while the next action goes to the other.
        KeyCode::Char(']') | KeyCode::Char('[') if app.active_request.is_some() => {
            app.status =
                "Wait for this request, or Esc to stop waiting, then change repository.".into();
        }
        KeyCode::Char(']') | KeyCode::Char('[') => {
            let repositories: Vec<String> = snapshot(app, "git")["repositories"]
                .as_array()
                .map(|r| {
                    r.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if repositories.len() < 2 {
                app.status = "This project has one repository.".into();
                return true;
            }
            let at = repositories
                .iter()
                .position(|r| *r == repository)
                .unwrap_or(0);
            let n = repositories.len();
            let next = if code == KeyCode::Char(']') {
                (at + 1) % n
            } else {
                (at + n - 1) % n
            };
            app.workbench.git_repository = Some(repositories[next].clone());
            app.workbench.cursor = 0;
            app.snapshots.remove("git-diff");
            load(app);
        }
        _ => return false,
    }
    true
}

/// After a failed `git-do`: Git may have changed the checkout before failing (a stash pop
/// with conflicts), so the tab is read again and the failure stays on screen.
pub(super) fn git_failed(app: &mut AppState) {
    app.workbench.git_failure = Some(app.status.clone());
    load(app);
}

/// After `git-do`: the result is the Git tab as it is now, so it replaces the read.
pub(super) fn git_done(app: &mut AppState, value: &Value) {
    let shown = text(value, "repository_id");
    if !shown.is_empty() {
        app.workbench.git_repository = Some(shown);
    }
    if let Some(request) = app.snapshot_requests.get("git-do").cloned() {
        app.snapshot_requests.insert("git".into(), request);
    }
    app.snapshots.insert("git".into(), value.clone());
    app.snapshots.remove("git-diff");
    let result = text(value, "result");
    if !result.is_empty() {
        app.status = safe_text(result.lines().last().unwrap_or(&result));
    }
    if app.workbench.screen != Screen::Git {
        open(app, Screen::Git);
    }
    let count = rows(app).len();
    app.workbench.cursor = app.workbench.cursor.min(count.saturating_sub(1));
}

/// The projects this window can switch to, as rows: id, name, checkout and whether it is open.
pub(super) fn switch_rows(app: &AppState) -> Vec<Value> {
    let Some(scope) = &app.scope else {
        return Vec::new();
    };
    let current = scope.locked().unwrap_or_default();
    scope
        .known
        .iter()
        .map(|p| json!({"id": p.id, "name": p.name, "checkout": p.checkout, "current": p.id == current}))
        .collect()
}

/// What switching keeps and what it drops, for the confirmation.
pub(super) fn switch_summary(app: &AppState, target: &Value) -> Vec<String> {
    let mut lines = vec![
        format!(
            "Open {} ({}) in this window?",
            text(target, "name"),
            text(target, "checkout")
        ),
        "Kept: every ticket, memory, prompt and intent change is already saved in this project's .luuna/ store, and runs, plans and evidence are saved by the runtime.".into(),
        "Runs that are still going keep running; come back with lu in this folder, or switch back.".into(),
    ];
    let memories = app.workbench.memory_ids.len();
    let prompt = app.workbench.prompt_selection.is_some();
    if memories > 0 || prompt {
        lines.push(format!(
            "Dropped: the plan context you picked but have not sent ({memories} memories{}).",
            if prompt { " and a prompt" } else { "" }
        ));
    }
    lines.push("y opens it · Esc stays here".into());
    lines
}

/// The Switch screen's keys: Enter asks, y confirms.
pub(super) fn switch_key(app: &mut AppState, code: KeyCode) -> bool {
    match code {
        KeyCode::Enter => {
            let Some(target) = switch_rows(app).get(app.workbench.cursor).cloned() else {
                app.status = "No other registered project yet. Set one up with s on Home.".into();
                return true;
            };
            if target["current"] == json!(true) {
                app.status = "That is the project open in this window.".into();
                return true;
            }
            if let Some(blocker) = app.switch_blocker() {
                app.status = blocker.into();
                return true;
            }
            app.workbench.switch_target = Some(text(&target, "id"));
            true
        }
        KeyCode::Char('y') => {
            let Some(id) = app.workbench.switch_target.take() else {
                return false;
            };
            if let Some(blocker) = app.switch_blocker() {
                app.status = blocker.into();
                return true;
            }
            let target = switch_rows(app)
                .into_iter()
                .find(|row| text(row, "id") == id);
            match target {
                Some(row) if std::path::Path::new(&text(&row, "checkout")).is_dir() => {
                    app.switch_to = Some(text(&row, "checkout").into());
                }
                Some(row) => {
                    app.status = format!(
                        "{}'s checkout {} is not on this machine; sync it from its own folder first.",
                        text(&row, "name"),
                        text(&row, "checkout")
                    );
                }
                None => app.status = "That project is no longer listed.".into(),
            }
            true
        }
        KeyCode::Char('n') if app.workbench.switch_target.is_some() => {
            app.workbench.switch_target = None;
            true
        }
        _ => false,
    }
}
