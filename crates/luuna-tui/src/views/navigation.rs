//! Moving between screens, loading what each one shows, and choosing a project.
use super::*;

/// Opens a project's records. A scoped workbench (ADR 0074) opens only its own project.
pub fn choose_project(app: &mut AppState, id: &str) {
    if let Some(scope) = &app.scope {
        if scope.locked() != Some(id) {
            app.status = match scope.locked() {
                Some(locked) => format!(
                    "This workbench works only on {locked}. Run lu in {id}'s folder to work on it."
                ),
                None => scope.problem().unwrap_or_default(),
            };
            return;
        }
    }
    switch_project(app, id);
}
fn switch_project(app: &mut AppState, id: &str) {
    if project(app) != id {
        app.context.clear();
        app.context.insert("project".into(), id.into());
        app.snapshots.clear();
        app.snapshot_requests.clear();
        app.workbench.memory_ids.clear();
        app.workbench.prompt_selection = None;
        app.workbench.include_user = false;
        app.workbench.orbit_detail = None;
        app.workbench.selected = Value::Null;
        app.workbench.query.clear();
        app.last_read = None;
    }
}
/// Why a screen that needs a project shows nothing: the folder's problem, or no project chosen.
pub(super) fn no_project(app: &AppState) -> String {
    app.scope
        .as_ref()
        .and_then(|scope| scope.problem())
        .unwrap_or_else(|| "Select a project or record first (F9 Home).".into())
}
/// Looks the launch folder up again on the next Home read (after setup or removal).
pub fn rescope(app: &mut AppState) {
    if let Some(scope) = app.scope.as_mut() {
        scope.state = crate::scope::ScopeState::Resolving;
    }
}
/// Settles the launch folder's project from an unscoped Home read (ADR 0074). Returns true when
/// it locked and reloaded Home for that project, so the unscoped read is never shown.
pub(super) fn settle_scope(app: &mut AppState, home: &Value) -> bool {
    let Some(scope) = app.scope.as_mut() else {
        return false;
    };
    if scope.state != crate::scope::ScopeState::Resolving {
        return false;
    }
    let projects = home
        .get("projects")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    scope.state = crate::scope::resolve(&projects, &scope.dir);
    scope.known = crate::scope::known_projects(&projects);
    let locked = scope.locked().map(str::to_owned);
    app.snapshots.remove("home");
    match locked {
        Some(id) => {
            switch_project(app, &id);
            app.mode = Mode::Workbench;
            if app.workbench.screen == Screen::Home {
                load(app);
            }
            true
        }
        None => {
            app.context.clear();
            false
        }
    }
}
/// The reads Home makes after its own, one at a time, for the project overview.
pub const GLANCE: &[&str] = &["memory", "prompts", "intent-show", "agent-files"];
/// Sends Home's next overview read, if Home is still showing and a project is chosen.
pub(super) fn glance_next(app: &mut AppState) {
    if app.workbench.screen != Screen::Home
        || app.mode != Mode::Workbench
        || app.active_request.is_some()
    {
        return;
    }
    let p = project(app);
    if p.is_empty() || app.workbench.glance.is_empty() {
        return;
    }
    let name = app.workbench.glance.remove(0);
    let mut flags = Map::new();
    if name == "memory" {
        flags.insert("include-user".into(), json!(false));
    }
    // `read` puts the workbench back in front, so Home stays on screen while these run.
    read(app, name, vec![p], flags);
}
pub fn open(app: &mut AppState, screen: Screen) {
    if screen == Screen::Setup {
        app.workbench.nav = false;
        guide::begin(app, "init", Map::new());
        return;
    }
    if app.active_request.is_some() {
        app.status = "Wait for this request, or Esc to stop waiting.".into();
        return;
    }
    app.workbench.screen = screen;
    app.workbench.cursor = 0;
    app.scroll.reset();
    app.workbench.nav = false;
    app.workbench.query.clear();
    app.workbench.error = None;
    app.workbench.selected_id = None;
    app.mode = if screen == Screen::Commands {
        Mode::Catalog
    } else {
        Mode::Workbench
    };
    if screen == Screen::Commands {
        app.filter.clear();
        app.selected = 0;
    } else {
        load(app);
    }
}
pub(super) fn read(app: &mut AppState, name: &str, args: Vec<String>, flags: Map<String, Value>) {
    app.invoke(name, args, flags, true);
    app.mode = Mode::Workbench;
}
pub fn load(app: &mut AppState) {
    if app.active_request.is_some() {
        return;
    }
    let mut flags = Map::new();
    let p = project(app);
    let (name, args) = match app.workbench.screen {
        Screen::Home => {
            // An unsettled folder is looked up again on every Home read.
            if app
                .scope
                .as_ref()
                .is_some_and(|scope| scope.locked().is_none())
            {
                rescope(app);
            }
            app.workbench.glance = GLANCE.to_vec();
            ("home", vec![])
        }
        Screen::Project => ("project", vec![p.clone()]),
        Screen::Orbit => ("orbit", vec![p.clone()]),
        Screen::Git => {
            flags = git::git_flags(app);
            ("git", vec![p.clone()])
        }
        Screen::Missions => {
            if !p.is_empty() {
                flags.insert("project".into(), json!(p));
            }
            ("board", vec![])
        }
        Screen::Memory => {
            flags.insert("include-user".into(), json!(app.workbench.include_user));
            if !app.workbench.query.is_empty() {
                flags.insert("query".into(), json!(app.workbench.query));
            }
            ("memory", vec![p.clone()])
        }
        Screen::Prompts => ("prompts", vec![p.clone()]),
        Screen::Intent => ("intent-show", vec![p.clone()]),
        Screen::Config => ("agent-files", vec![p.clone()]),
        Screen::Runs => {
            if !p.is_empty() {
                flags.insert("project".into(), json!(p));
            }
            ("runs", vec![])
        }
        Screen::Ticket => (
            "show-ticket",
            vec![app.context.get("ticket").cloned().unwrap_or_default()],
        ),
        Screen::PromptDetail => (
            "render-prompt",
            vec![
                p.clone(),
                text(&app.workbench.selected, "name"),
                text(&app.workbench.selected, "version"),
            ],
        ),
        Screen::RunDetail => (
            EVIDENCE[app.workbench.evidence].0,
            vec![app.context.get("run").cloned().unwrap_or_default()],
        ),
        Screen::Plan => (
            "show-plan",
            vec![app.context.get("plan").cloned().unwrap_or_default()],
        ),
        _ => return,
    };
    if args.iter().any(String::is_empty) {
        app.status = no_project(app);
        return;
    }
    app.workbench.selected_id = rows(app).get(app.workbench.cursor).map(identity);
    read(app, name, args, flags);
}
pub(super) fn inspect(app: &mut AppState) {
    let v = selected(app);
    if v.is_null() {
        return;
    }
    match app.workbench.screen {
        Screen::Home => {
            let id = text(&v, "id");
            choose_project(app, &id);
            open(app, Screen::Project);
        }
        Screen::Missions => {
            let p = text(&v, "project_id");
            if !p.is_empty() {
                choose_project(app, &p);
            }
            let ticket = text(&v, "ticket_id");
            if ticket.is_empty() {
                app.context
                    .insert("repository".into(), text(&v, "repository_id"));
                open(app, Screen::Project);
            } else {
                app.context.remove("plan");
                app.context.insert("ticket".into(), ticket);
                let run = text(&v, "run_id");
                if !run.is_empty() {
                    app.context.insert("run".into(), run);
                } else {
                    app.context.remove("run");
                }
                open(app, Screen::Ticket);
            }
        }
        Screen::Memory => {
            app.workbench.selected = v;
            open(app, Screen::MemoryDetail);
        }
        Screen::Prompts => {
            app.workbench.selected = v;
            open(app, Screen::PromptDetail);
        }
        Screen::Runs => {
            app.context.remove("ticket");
            app.context.insert("run".into(), text(&v, "id"));
            let plan = text(&v["metadata"], "plan_id");
            if !plan.is_empty() {
                app.context.insert("plan".into(), plan);
            } else {
                app.context.remove("plan");
            }
            app.workbench.evidence = 0;
            open(app, Screen::RunDetail);
        }
        _ => {}
    }
}
pub fn back(app: &mut AppState) {
    if app.active_request.is_some() {
        app.abort();
        return;
    }
    if app.workbench.searching {
        app.workbench.searching = false;
        return;
    }
    if app.workbench.nav {
        app.workbench.nav = false;
        return;
    }
    if app.mode != Mode::Workbench {
        app.mode = Mode::Workbench;
        app.form = None;
        return;
    }
    let screen = match app.workbench.screen {
        Screen::Ticket => Screen::Missions,
        Screen::MemoryDetail => Screen::Memory,
        Screen::PromptDetail => Screen::Prompts,
        Screen::RunDetail => Screen::Runs,
        Screen::Plan => Screen::Ticket,
        Screen::Git => Screen::Orbit,
        Screen::Switch if app.workbench.switch_target.is_some() => {
            app.workbench.switch_target = None;
            return;
        }
        _ => {
            app.workbench.nav = true;
            return;
        }
    };
    open(app, screen);
}
