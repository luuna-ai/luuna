//! ADR 0096: the Git tab's keys and switching projects in one window. Synthetic fixtures.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use luuna_tui::{
    app::{AppState, Mode},
    protocol::{BridgeEvent, CommandDef},
    scope::{LaunchScope, ScopeState},
    theme::Theme,
    ui,
    views::{self, Screen},
};
use ratatui::{backend::TestBackend, Terminal};
use serde_json::{json, Value};

fn scoped(dir: &str) -> AppState {
    let mut app = AppState::default();
    app.commands =
        serde_json::from_str::<Vec<CommandDef>>(include_str!("fixtures/catalog.json")).unwrap();
    app.mode = Mode::Workbench;
    app.connection = "connected".into();
    app.scope = Some(LaunchScope {
        dir: dir.into(),
        state: ScopeState::Resolving,
        known: Vec::new(),
    });
    app
}

fn sent(app: &AppState) -> Value {
    serde_json::to_value(&app.queue.back().unwrap().fields).unwrap()
}

fn answer(app: &mut AppState, value: Value) {
    let id = app.active_request.clone().unwrap();
    app.queue.clear();
    let e: BridgeEvent = serde_json::from_value(
        json!({"v":1,"id":id,"event":"result","value":value,"formatted":"fixture"}),
    )
    .unwrap();
    app.apply(e);
}

fn press(app: &mut AppState, code: KeyCode) {
    app.key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn draw(app: &mut AppState) -> String {
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    terminal
        .draw(|f| ui::render(f, app, Theme { color: false }))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect()
}

fn home(one: &str, two: &str) -> Value {
    json!({"projects": [
        {"id":"one","name":"One","repositories":[{"repository_id":"app","local_path":one}]},
        {"id":"two","name":"Two","repositories":[{"repository_id":"app","local_path":two}]}
    ], "blockers": []})
}

fn locked(one: &str, two: &str) -> AppState {
    let mut app = scoped(one);
    views::open(&mut app, Screen::Home);
    answer(&mut app, home(one, two));
    answer(&mut app, home(one, two));
    // Home's overview then reads memory, prompts, intent and files (ADR 0098); answer them.
    while app.active_request.is_some() {
        answer(&mut app, json!({}));
    }
    assert_eq!(app.scope.as_ref().unwrap().locked(), Some("one"));
    app
}

fn git_view(files: Value) -> Value {
    json!({"project_id":"one","repository_id":"app","local_path":"/x","repositories":["app","api"],
        "observed_at":"now","error":null,"panel":{"branch":"main","head":"abc1234","upstream":null,
        "files":files,"files_omitted":0,"branches":[{"name":"main","current":true}],
        "log":[{"commit":"abc1234","author":"Fixture","when":"now","subject":"initial"}],
        "stashes":[],"in_progress":null}})
}

#[test]
fn the_git_tab_reads_the_checkout_and_single_keys_stage_and_commit() {
    let one = tempfile::tempdir().unwrap();
    let two = tempfile::tempdir().unwrap();
    let (one, two) = (one.path().to_string_lossy(), two.path().to_string_lossy());
    let mut app = locked(&one, &two);
    press(&mut app, KeyCode::Char('0'));
    assert_eq!(app.workbench.screen, Screen::Git);
    assert_eq!(sent(&app)["name"], "git");
    assert_eq!(sent(&app)["args"], json!(["one"]));
    answer(
        &mut app,
        git_view(json!([
            {"path":"src/a.rs","index":".","worktree":"M","kind":"changed"},
            {"path":"done.rs","index":"M","worktree":".","kind":"changed"}
        ])),
    );
    let painted = draw(&mut app);
    assert!(painted.contains("on main"), "{painted}");
    assert!(painted.contains(".M src/a.rs"), "{painted}");
    assert!(painted.contains("initial"), "{painted}");

    // Space stages the unstaged path under the cursor.
    press(&mut app, KeyCode::Char(' '));
    let request = sent(&app);
    assert_eq!(request["name"], "git-do");
    assert_eq!(request["args"], json!(["one", "stage"]));
    assert_eq!(request["flags"]["path"], json!(["src/a.rs"]));
    assert_eq!(request["flags"]["repository"], "app");
    // The action's answer is the tab as it is now.
    answer(
        &mut app,
        git_view(json!([
            {"path":"src/a.rs","index":"M","worktree":".","kind":"changed"},
            {"path":"done.rs","index":"M","worktree":".","kind":"changed"}
        ])),
    );
    assert_eq!(app.workbench.screen, Screen::Git);
    assert!(draw(&mut app).contains("M. src/a.rs"));
    // Space on a fully staged path unstages it.
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(sent(&app)["args"], json!(["one", "unstage"]));
    answer(&mut app, git_view(json!([])));
    // c with nothing staged says so instead of opening a form.
    press(&mut app, KeyCode::Char('c'));
    assert!(app.form.is_none());
    assert!(app.status.contains("Nothing is staged"), "{}", app.status);
    // ] moves to the next repository and reads it.
    press(&mut app, KeyCode::Char(']'));
    assert_eq!(sent(&app)["flags"]["repository"], "api");
    // Esc goes back to Repositories.
    answer(&mut app, git_view(json!([])));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.workbench.screen, Screen::Orbit);
}

#[test]
fn switching_asks_first_waits_for_unfinished_work_and_reopens_in_the_other_checkout() {
    let one = tempfile::tempdir().unwrap();
    let two = tempfile::tempdir().unwrap();
    let (one, two) = (one.path().to_string_lossy(), two.path().to_string_lossy());
    let mut app = locked(&one, &two);
    press(&mut app, KeyCode::Char('w'));
    assert_eq!(app.workbench.screen, Screen::Switch);
    let painted = draw(&mut app);
    assert!(painted.contains("One  (open here)"), "{painted}");
    assert!(painted.contains("Two"), "{painted}");

    // The open project is not a target.
    press(&mut app, KeyCode::Enter);
    assert!(app.status.contains("open in this window"), "{}", app.status);
    press(&mut app, KeyCode::Down);
    app.workbench.memory_ids.insert("mem-1".into());
    press(&mut app, KeyCode::Enter);
    let painted = draw(&mut app);
    assert!(painted.contains("Open Two"), "{painted}");
    assert!(painted.contains("already saved"), "{painted}");
    assert!(painted.contains("1 memories"), "{painted}");
    assert!(app.switch_to.is_none());

    // Unfinished work blocks the switch.
    app.active_request = Some("ui-x".into());
    press(&mut app, KeyCode::Char('y'));
    assert!(app.switch_to.is_none());
    app.active_request = None;
    app.workbench.switch_target = Some("two".into());
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(
        app.switch_to.as_deref(),
        Some(std::path::Path::new(two.as_ref()))
    );

    // The main loop reopens the window there: nothing of the old project is kept.
    let dir = app.switch_to.take().unwrap();
    app.reopen(dir, "Opened".into());
    assert!(app.context.is_empty());
    assert!(app.workbench.memory_ids.is_empty());
    assert_eq!(app.workbench.screen, Screen::Home);
    assert_eq!(sent(&app)["name"], "home");
    answer(&mut app, home(&one, &two));
    assert_eq!(app.scope.as_ref().unwrap().locked(), Some("two"));
}

#[test]
fn the_repository_does_not_change_while_a_git_action_is_pending() {
    let one = tempfile::tempdir().unwrap();
    let two = tempfile::tempdir().unwrap();
    let (one, two) = (one.path().to_string_lossy(), two.path().to_string_lossy());
    let mut app = locked(&one, &two);
    press(&mut app, KeyCode::Char('0'));
    answer(&mut app, git_view(json!([])));
    press(&mut app, KeyCode::Char('f'));
    assert_eq!(sent(&app)["args"], json!(["one", "fetch"]));
    press(&mut app, KeyCode::Char(']'));
    assert!(
        app.status.contains("then change repository"),
        "{}",
        app.status
    );
    answer(&mut app, git_view(json!([])));
    // The next action still goes to the repository whose files are shown.
    press(&mut app, KeyCode::Char('a'));
    assert_eq!(sent(&app)["flags"]["repository"], "app");
}

#[test]
fn a_failed_git_action_reads_the_checkout_again_and_keeps_the_failure() {
    let one = tempfile::tempdir().unwrap();
    let two = tempfile::tempdir().unwrap();
    let (one, two) = (one.path().to_string_lossy(), two.path().to_string_lossy());
    let mut app = locked(&one, &two);
    press(&mut app, KeyCode::Char('0'));
    answer(&mut app, git_view(json!([])));
    press(&mut app, KeyCode::Char('S'));
    assert_eq!(sent(&app)["args"], json!(["one", "stash-pop"]));
    // A stash pop with conflicts fails after it has changed the checkout.
    let id = app.active_request.clone().unwrap();
    app.queue.clear();
    let failed: BridgeEvent = serde_json::from_value(json!({"v":1,"id":id,"event":"error",
        "message":"CONFLICT (content): Merge conflict in a.txt","outcome":"refused"}))
    .unwrap();
    app.apply(failed);
    assert_eq!(sent(&app)["name"], "git", "the tab is read again");
    answer(
        &mut app,
        git_view(json!([{"path":"a.txt","index":"U","worktree":"U","kind":"conflicted"}])),
    );
    let screen = draw(&mut app);
    assert!(screen.contains("a.txt"), "{screen}");
    assert!(app.status.contains("Merge conflict"), "{}", app.status);
    assert!(app.workbench.error.is_some());
}
