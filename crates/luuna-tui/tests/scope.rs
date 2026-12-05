//! ADR 0074: the workbench works on the launch folder's project only. Synthetic fixtures.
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

fn home() -> Value {
    json!({
        "projects": [
            {"id":"luuna","name":"Luuna","revision":0,"tickets":15,"active_workflows":0,"repositories":[{"repository_id":"app","local_path":"/fixture/github/luuna/luuna","baseline":null}]},
            {"id":"daily-workspace","name":"Daily Workspace","revision":3,"tickets":4,"active_workflows":0,"repositories":[{"repository_id":"app","local_path":"/fixture/daily","baseline":null}]}
        ],
        "blockers": [
            {"project_id":"daily-workspace","title":"Approve Increment 4","state":"failed","detail":"workflow w (plan r4) is failed"}
        ]
    })
}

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

#[test]
fn the_launch_folder_locks_the_workbench_and_home_shows_only_its_project() {
    let mut app = scoped("/fixture/github/luuna/luuna/crates");
    views::open(&mut app, Screen::Home);
    // The first Home read is unscoped: it is how the folder's project is found.
    assert_eq!(sent(&app)["name"], "home");
    assert_eq!(sent(&app)["flags"], json!({}));
    answer(&mut app, home());
    assert_eq!(app.scope.as_ref().unwrap().locked(), Some("luuna"));
    assert_eq!(
        app.context.get("project").map(String::as_str),
        Some("luuna")
    );
    // Home is read again for that project only, and the unscoped answer is never shown.
    assert_eq!(sent(&app)["name"], "home");
    assert_eq!(sent(&app)["flags"]["project"], "luuna");
    answer(&mut app, home());
    let painted = draw(&mut app);
    assert!(painted.contains("luuna"), "{painted}");
    assert!(!painted.contains("daily-workspace"), "{painted}");
    assert!(!painted.contains("Approve Increment 4"), "{painted}");
    assert!(!painted.contains("switches project"), "{painted}");
    assert!(!painted.contains("1 of"), "{painted}");
    assert!(!painted.contains("Projects"), "{painted}");
}

#[test]
fn a_locked_workbench_never_lists_opens_or_acts_on_another_project() {
    let mut app = scoped("/fixture/daily");
    views::open(&mut app, Screen::Home);
    answer(&mut app, home());
    answer(&mut app, home());
    // Home's overview reads (memory, prompts, intent, agent files) go one after another, and
    // Home stays on screen while they run.
    let mut overview = Vec::new();
    while let Some(id) = app.active_request.clone() {
        assert_eq!(app.mode, Mode::Workbench, "Home left the screen for a read");
        let name = app.pending[&id].fields["name"].as_str().unwrap().to_owned();
        overview.push(name);
        answer(&mut app, json!([]));
    }
    assert_eq!(
        overview,
        ["memory", "prompts", "intent-show", "agent-files"]
    );
    assert_eq!(
        app.scope.as_ref().unwrap().locked(),
        Some("daily-workspace")
    );

    views::choose_project(&mut app, "luuna");
    assert_eq!(
        app.context.get("project").map(String::as_str),
        Some("daily-workspace")
    );
    assert!(
        app.status.contains("only on daily-workspace"),
        "{}",
        app.status
    );

    for name in ["projects", "register", "import", "scaffold"] {
        assert!(
            app.filtered().iter().all(|c| c.name != name),
            "{name} offered"
        );
        app.invoke(name, vec![], Default::default(), true);
        assert!(app.active_request.is_none(), "{name} was sent");
    }
    app.invoke("tickets", vec!["luuna".into()], Default::default(), true);
    assert!(
        app.active_request.is_none(),
        "another project's tickets were read"
    );

    // Reads that list every project unless told are told which one.
    for screen in [Screen::Runs, Screen::Missions] {
        views::open(&mut app, screen);
        assert_eq!(
            sent(&app)["flags"]["project"],
            "daily-workspace",
            "{screen:?}"
        );
        answer(&mut app, json!([]));
    }
    views::open(&mut app, Screen::Memory);
    assert_eq!(sent(&app)["args"], json!(["daily-workspace"]));
}

#[test]
fn a_folder_without_a_project_shows_nothing_and_offers_setup() {
    let mut app = scoped("/somewhere/else");
    views::open(&mut app, Screen::Home);
    answer(&mut app, home());
    assert_eq!(app.scope.as_ref().unwrap().state, ScopeState::Unregistered);
    assert!(!app.context.contains_key("project"));
    let painted = draw(&mut app);
    assert!(painted.contains("not part of a Luuna project"), "{painted}");
    assert!(!painted.contains("daily-workspace"), "{painted}");
    assert!(!painted.contains("Luuna (1"), "{painted}");

    views::open(&mut app, Screen::Runs);
    assert!(
        app.active_request.is_none(),
        "every project's runs were read"
    );
    views::open(&mut app, Screen::Missions);
    assert!(
        app.active_request.is_none(),
        "every project's board was read"
    );

    // Home run from the command list never shows every project's summary as a result.
    let home = app.commands.iter().position(|c| c.name == "home").unwrap();
    app.mode = Mode::Catalog;
    app.filter.clear();
    app.selected = app
        .filtered()
        .iter()
        .position(|c| c.name == "home")
        .unwrap_or(home);
    app.begin("home");
    if app.form.is_some() {
        app.submit();
    }
    assert!(
        app.active_request.is_none(),
        "an unscoped Home was sent from a form"
    );
    assert!(
        app.status.contains("not part of a Luuna project"),
        "{}",
        app.status
    );

    // Refreshing Home looks the folder up again.
    views::open(&mut app, Screen::Home);
    assert_eq!(app.scope.as_ref().unwrap().state, ScopeState::Resolving);
}
