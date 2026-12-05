//! ADR 0100: the panel layout and the dusk theme, drawn through the real renderer with the
//! settings installed as the workbench installs them. Synthetic fixtures.
use luuna_tui::{
    app::{AppState, Mode},
    layout::{self, Installed, LayoutConfig},
    protocol::CommandDef,
    theme::{self, Palette, Theme},
    ui,
    views::Screen,
};
use ratatui::{backend::TestBackend, buffer::Buffer, style::Color, Terminal};
use serde_json::json;

fn install() {
    layout::install(Installed {
        layout: LayoutConfig {
            style: layout::Style::Panels,
            ..LayoutConfig::default()
        },
        commands: Vec::new(),
    });
    theme::install(Palette::DUSK, Some(true));
}

fn app() -> AppState {
    install();
    let mut app = AppState::default();
    app.commands =
        serde_json::from_str::<Vec<CommandDef>>(include_str!("fixtures/catalog.json")).unwrap();
    app.mode = Mode::Workbench;
    app.connection = "connected".into();
    app.status = "Read 2 tickets".into();
    app.context.insert("project".into(), "demo".into());
    app.snapshots.insert(
        "home".into(),
        json!({"projects":[{"id":"demo","name":"Demo","repositories":[]}],"blockers":[]}),
    );
    let columns = ["Backlog", "Implementation"].iter().enumerate().map(|(i, title)| json!({
        "column": {"id": i.to_string(), "title": title},
        "cards": if i == 0 { json!([{"title":"Greeting ticket","state":"plan_ready"},{"title":"Fix login","state":"open"}]) } else { json!([]) }
    })).collect::<Vec<_>>();
    app.snapshots
        .insert("board".into(), json!({"columns": columns}));
    app.snapshots.insert(
        "memory".into(),
        json!([{"id":"mem-1","scope":"project","content":"Use structured errors"}]),
    );
    app.snapshots
        .insert("prompts".into(), json!([{"name":"review","version":2}]));
    app.snapshots
        .insert("runs".into(), json!([{"id":"run-1","state":"plan_ready"}]));
    app
}

fn draw(app: &mut AppState, w: u16, h: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal
        .draw(|f| ui::render(f, app, Theme { color: true }))
        .unwrap();
    terminal.backend().buffer().clone()
}

fn text(buffer: &Buffer) -> String {
    let width = usize::from(buffer.area.width);
    buffer
        .content
        .chunks(width)
        .map(|row| {
            row.iter()
                .map(|c| c.symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Writes the frame as colored HTML when LUUNA_PANELS_HTML names a file (for a screenshot).
fn html(buffer: &Buffer, name: &str) {
    let Some(dir) = std::env::var_os("LUUNA_PANELS_HTML") else {
        return;
    };
    let hex = |c: Color, default: &str| match c {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        _ => default.to_string(),
    };
    let mut out = String::from("<html><body style=\"margin:0;background:linear-gradient(135deg,#120f1c,#2a1640 60%,#140f22)\"><pre style=\"font:15px/1.25 'DejaVu Sans Mono',monospace;margin:12px\">");
    let width = usize::from(buffer.area.width);
    for row in buffer.content.chunks(width) {
        for cell in row {
            let symbol = match cell.symbol() {
                "<" => "&lt;".to_string(),
                ">" => "&gt;".to_string(),
                "&" => "&amp;".to_string(),
                "\u{e0b0}" => "\u{25b6}".to_string(),
                other => other.to_string(),
            };
            let bold = if cell.modifier.contains(ratatui::style::Modifier::BOLD) {
                "font-weight:bold;"
            } else {
                ""
            };
            out.push_str(&format!(
                "<span style=\"color:{};background:{};{bold}\">{symbol}</span>",
                hex(cell.fg, "#e6e1f0"),
                hex(cell.bg, "transparent")
            ));
        }
        out.push('\n');
    }
    out.push_str("</pre></body></html>");
    std::fs::write(std::path::Path::new(&dir).join(format!("{name}.html")), out).unwrap();
}

#[test]
fn the_default_workbench_is_side_panels_a_main_pane_and_a_command_log() {
    let mut app = app();
    app.workbench.screen = Screen::Missions;
    let buffer = draw(&mut app, 140, 40);
    html(&buffer, "tickets");
    let screen = text(&buffer);
    for expected in [
        "[1]-Status",
        "[4]-Tickets",
        "[5]-Memory",
        "[6]-Prompts",
        "[8]-Intent",
        "[7]-Runs",
        "[0]-Git",
        " Tickets ",
        "Command log",
        "Read 2 tickets",
        "NORMAL",
        "luuna v",
        "Use structured errors",
        "review",
    ] {
        assert!(screen.contains(expected), "{expected:?} missing:\n{screen}");
    }
    // Unfocused panels list what was read; the focused one matches the main pane.
    assert!(screen.contains("✓ demo → connected"), "{screen}");
    // The theme keeps the terminal's own background.
    assert!(buffer
        .content
        .iter()
        .filter(|c| c.symbol() == "│")
        .all(|c| c.bg == Color::Reset));
    // Rounded single-line frames, not the double lines of the DOS-style presets.
    assert!(!screen.contains('║'));
    assert!(screen.contains('╭'));
}

#[test]
fn panels_fit_small_terminals_without_losing_the_focused_section() {
    let mut app = app();
    app.workbench.screen = Screen::Memory;
    for (w, h) in [(80, 24), (60, 12), (200, 60)] {
        let screen = text(&draw(&mut app, w, h));
        assert!(screen.contains("Memory"), "{w}x{h}:\n{screen}");
        assert!(screen.contains("NORMAL"), "{w}x{h}:\n{screen}");
    }
    let buffer = draw(&mut app, 140, 40);
    html(&buffer, "memory");
}

#[test]
fn an_80_by_24_terminal_keeps_room_for_the_board_cards() {
    let mut app = app();
    app.workbench.screen = Screen::Missions;
    let screen = text(&draw(&mut app, 80, 24));
    // The card's detail lines come from the board renderer, not the side panel's summary.
    assert!(screen.contains("approve plan"), "{screen}");
    let body = ratatui::layout::Rect::new(0, 0, 80, 21);
    let areas = layout::areas(body, &layout::installed().layout, 7, 1);
    assert!(areas.main.height >= layout::MAIN_MIN);
    assert!(
        areas.log.is_none(),
        "the log goes before the main pane gets too short"
    );
}
