//! The panel layout of ADR 0100: a LazyGit-style column of side panels, each a short list
//! from a snapshot the workbench already read, beside the main pane and a command log.
//! Display only; the panels open sections with the same keys and read nothing themselves.
use super::super::{agent_files, rows, scoped_home, snapshot, Screen};
use crate::{
    app::AppState,
    layout::{Areas, LayoutConfig},
    protocol::safe_text,
    theme::Theme,
};
use ratatui::{
    layout::Rect,
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
    Frame,
};
use serde_json::Value;

/// The section each panel opens and the keymap action that opens it.
pub(super) fn panel_target(id: &str) -> (Screen, &'static str) {
    match id {
        "status" => (Screen::Home, "home"),
        "project" => (Screen::Project, "projects"),
        "repositories" => (Screen::Orbit, "orbit"),
        "git" => (Screen::Git, "git"),
        "tickets" => (Screen::Missions, "missions"),
        "memory" => (Screen::Memory, "memory"),
        "prompts" => (Screen::Prompts, "prompts"),
        "intent" => (Screen::Intent, "intent"),
        "runs" => (Screen::Runs, "runs"),
        _ => (Screen::Config, "config"),
    }
}

/// The list section a screen belongs to, so a ticket keeps the Tickets panel focused.
pub(super) fn section_of(screen: Screen) -> Screen {
    match screen {
        Screen::Ticket | Screen::Plan => Screen::Missions,
        Screen::MemoryDetail => Screen::Memory,
        Screen::PromptDetail => Screen::Prompts,
        Screen::RunDetail => Screen::Runs,
        Screen::Switch => Screen::Git,
        other => other,
    }
}

fn title_of(id: &str) -> &'static str {
    crate::layout::PANELS
        .iter()
        .find(|(panel, _, _)| *panel == id)
        .map(|(_, title, _)| *title)
        .unwrap_or("Panel")
}

fn first_text(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        let text = match value.get(*key) {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Number(number)) => number.to_string(),
            _ => continue,
        };
        let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        if !line.trim().is_empty() {
            return safe_text(line.trim());
        }
    }
    String::new()
}

/// One row's name and its quieter detail (state, scope, branch, version).
pub(super) fn row_text(value: &Value) -> (String, String) {
    let name = first_text(
        value,
        &[
            "title",
            "name",
            "statement",
            "summary",
            "content",
            "path",
            "repository_id",
            "repository",
            "id",
        ],
    );
    let meta = first_text(
        value,
        &[
            "state", "status", "scope", "branch", "version", "column", "kind",
        ],
    );
    (name, meta)
}

fn array(value: Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items,
        _ => Vec::new(),
    }
}

/// What a panel lists when it is not the focused section.
fn summary_rows(app: &AppState, id: &str) -> Vec<(String, String)> {
    match id {
        "status" => {
            let project = app
                .scope
                .as_ref()
                .and_then(|scope| scope.locked())
                .map(str::to_string)
                .or_else(|| app.context.get("project").cloned())
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| "no project".into());
            let mark = if app.connection == "connected" {
                "✓"
            } else {
                "·"
            };
            let mut lines = vec![(
                format!(
                    "{mark} {} → {}",
                    safe_text(&project),
                    safe_text(&app.connection)
                ),
                String::new(),
            )];
            let blockers = array(scoped_home(app)["blockers"].clone()).len();
            if blockers > 0 {
                lines.push((format!("{blockers} blocker(s)"), "see Home".into()));
            }
            lines
        }
        "tickets" => {
            let board = snapshot(app, "board");
            let mut lines = Vec::new();
            for column in array(board["columns"].clone()) {
                let name = first_text(&column, &["title", "name", "id"]);
                for card in array(column["cards"].clone()) {
                    lines.push((row_text(&card).0, name.clone()));
                }
            }
            lines
        }
        "git" => {
            let git = snapshot(app, "git");
            let mut lines = Vec::new();
            let branch = first_text(&git["panel"], &["branch"]);
            if !branch.is_empty() {
                lines.push((format!("⎇ {branch}"), first_text(&git, &["repository_id"])));
            }
            for file in array(git["panel"]["files"].clone()) {
                lines.push(row_text(&file));
            }
            lines
        }
        "repositories" => array(snapshot(app, "orbit")["repositories"].clone())
            .iter()
            .map(row_text)
            .collect(),
        "project" => {
            let project = snapshot(app, "project");
            let mut lines = Vec::new();
            let name = first_text(&project, &["name", "id"]);
            if !name.is_empty() {
                lines.push((name, String::new()));
            }
            for repository in array(project["repositories"].clone()) {
                lines.push(row_text(&repository));
            }
            lines
        }
        "memory" => array(snapshot(app, "memory"))
            .iter()
            .map(row_text)
            .collect(),
        "prompts" => array(snapshot(app, "prompts"))
            .iter()
            .map(row_text)
            .collect(),
        "intent" => array(snapshot(app, "intent-show")["nodes"].clone())
            .iter()
            .map(row_text)
            .collect(),
        "runs" => array(snapshot(app, "runs")).iter().map(row_text).collect(),
        _ => agent_files(app).iter().map(row_text).collect(),
    }
}

fn frame_block(
    title: String,
    focused: bool,
    count: Option<String>,
    theme: Theme,
) -> Block<'static> {
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.border())
        .border_style(if focused {
            theme.focused()
        } else {
            theme.muted()
        })
        .title(Span::styled(
            title,
            if focused {
                theme.title()
            } else {
                theme.accent()
            },
        ))
        .style(theme.panel());
    if let Some(count) = count {
        block = block.title_bottom(
            Line::styled(
                count,
                if focused {
                    theme.focused()
                } else {
                    theme.muted()
                },
            )
            .right_aligned(),
        );
    }
    block
}

/// Draws the side panels and the command log, and returns where the main pane goes.
pub(super) fn render_side(
    frame: &mut Frame,
    app: &AppState,
    area: Rect,
    layout: &LayoutConfig,
    theme: Theme,
) -> Rect {
    let ids = &layout.panels;
    let current = section_of(app.workbench.screen);
    let focused = ids.iter().position(|id| panel_target(id).0 == current);
    let Areas {
        side, main, log, ..
    } = crate::layout::areas(area, layout, ids.len(), focused.unwrap_or(0));
    let keymap = crate::keys::keymap();
    for (index, (id, rect)) in ids.iter().zip(side.iter()).enumerate() {
        if rect.height == 0 || rect.width < 4 {
            continue;
        }
        let is_focused = focused == Some(index);
        let (screen, action) = panel_target(id);
        let key = keymap.hint(action);
        let title = format!("[{key}]-{}", title_of(id));
        // The focused section lists the same rows as the main pane, so its cursor matches.
        let list_screen = is_focused
            && screen == app.workbench.screen
            && !matches!(screen, Screen::Home | Screen::Project);
        let entries: Vec<(String, String)> = if list_screen {
            rows(app).iter().map(row_text).collect()
        } else {
            summary_rows(app, id)
        };
        let count = (!entries.is_empty() && *id != "status").then(|| {
            let at = if list_screen {
                app.workbench.cursor.min(entries.len() - 1) + 1
            } else {
                1
            };
            format!("{at} of {}", entries.len())
        });
        let block = frame_block(title, is_focused, count, theme);
        let inner = block.inner(*rect);
        frame.render_widget(block, *rect);
        if inner.height == 0 {
            continue;
        }
        if entries.is_empty() {
            let hint = if is_focused {
                "Nothing here yet".to_string()
            } else {
                format!("Press {key} to open")
            };
            frame.render_widget(Paragraph::new(hint).style(theme.muted()), inner);
            continue;
        }
        let width = usize::from(inner.width);
        let items: Vec<ListItem> = entries
            .iter()
            .map(|(name, meta)| {
                let mut spans = vec![Span::styled(format!(" {name}"), theme.panel())];
                let used = name.chars().count() + 1;
                if !meta.is_empty() && used + meta.chars().count() + 2 < width {
                    spans.push(Span::styled(format!("  {meta}"), theme.muted()));
                }
                ListItem::new(Line::from(spans))
            })
            .collect();
        let mut state = ListState::default().with_selected(if list_screen {
            Some(app.workbench.cursor.min(entries.len() - 1))
        } else {
            None
        });
        frame.render_stateful_widget(
            List::new(items).highlight_style(theme.selected()),
            inner,
            &mut state,
        );
    }
    if let Some(log) = log {
        let block = frame_block("Command log".into(), false, None, theme);
        let inner = block.inner(log);
        frame.render_widget(block, log);
        let mut lines: Vec<Line> = app
            .log
            .iter()
            .rev()
            .take(usize::from(inner.height))
            .rev()
            .map(|entry| Line::styled(safe_text(entry), theme.panel()))
            .collect();
        if lines.is_empty() {
            lines.push(Line::from(vec![
                Span::styled("Tip: ", theme.tone("attention")),
                Span::styled(
                    format!(
                        "number keys focus a panel, {} lists every key, {} every command.",
                        keymap.hint("help"),
                        keymap.hint("commands")
                    ),
                    theme.tone("success"),
                ),
            ]));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .style(theme.panel())
                .wrap(Wrap { trim: false }),
            inner,
        );
    }
    main
}
