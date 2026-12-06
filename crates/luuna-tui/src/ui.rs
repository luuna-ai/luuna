use crate::{
    app::{AppState, Mode},
    protocol::safe_text,
    theme::{state_tone, Theme},
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, List, ListItem, ListState, Paragraph},
    Frame,
};
use unicode_width::UnicodeWidthChar;

pub fn render(frame: &mut Frame, app: &mut AppState, theme: Theme) {
    app.copy_area = None;
    draw(frame, app, theme);
    if app.copy_requested {
        app.copy_requested = false;
        let text = if app.mode == Mode::Result && app.copy_area.is_some() {
            // The response pane has its whole text, not just the scrolled window.
            app.output
                .lines()
                .map(str::trim_end)
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            let area = app.copy_area.unwrap_or_else(|| frame.area());
            crate::copy::buffer_text(frame.buffer_mut(), area)
        };
        app.copied = Some(text);
    }
}

fn draw(frame: &mut Frame, app: &mut AppState, theme: Theme) {
    let mut area = frame.area();
    app.approval_visible = false;
    frame.render_widget(Block::default().style(theme.base()), area);
    // The agent sidebar takes the right third when the terminal is wide enough (ADR 0097).
    if app.agent.open && app.mode != Mode::Guide && area.width >= 72 && area.height >= 8 {
        let width = (area.width / 3).clamp(32, 72);
        let [main, side] =
            Layout::horizontal([Constraint::Min(40), Constraint::Length(width)]).areas(area);
        render_agent(frame, app, theme, side);
        area = main;
    } else if app.agent.focused && app.mode != Mode::Guide && area.height >= 8 {
        // Too narrow to share: the focused pane takes the screen until Esc.
        render_agent(frame, app, theme, area);
        return;
    }
    if area.width < 20 || area.height < 8 {
        frame.render_widget(
            Paragraph::new("LUUNA\nEnlarge terminal\nCtrl+C quits").style(theme.base()),
            area,
        );
        return;
    }
    if app.mode == Mode::Guide && app.guide.is_some() {
        crate::views::guide::render(frame, app, theme);
        return;
    }
    // Every status the workbench shows also goes to the panel layout's command log.
    if !app.status.is_empty() && app.log.back() != Some(&app.status) {
        app.log.push_back(app.status.clone());
        while app.log.len() > 100 {
            app.log.pop_front();
        }
    }
    if crate::layout::installed().layout.style != crate::layout::Style::Classic {
        return render_panels_chrome(frame, app, theme, area);
    }
    let [menu, header, body, status, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" LUUNA ", theme.selected()),
            Span::styled(project_switcher(app), theme.accent()),
            Span::raw("  "),
            Span::styled(
                safe_text(&app.connection),
                theme.tone(state_tone(&app.connection)),
            ),
        ]))
        .style(theme.base()),
        header,
    );
    // The section bar shows the key that opens each section, so it never promises a key that
    // does nothing; it drops the rarer sections first when the terminal is narrow.
    let keymap = crate::keys::keymap();
    let mut menu_spans = Vec::new();
    let mut used = 0;
    for (label, _, action) in crate::views::NAV {
        if action.is_empty() {
            continue;
        }
        let key = keymap.hint(action);
        let width = key.chars().count() + label.chars().count() + 3;
        if used + width > usize::from(area.width) {
            break;
        }
        used += width;
        menu_spans.push(Span::styled(format!(" {key}"), theme.mnemonic()));
        menu_spans.push(Span::styled(format!(" {label} "), theme.chrome()));
    }
    let menu_line = Line::from(menu_spans);
    frame.render_widget(Paragraph::new(menu_line).style(theme.chrome()), menu);
    render_body(frame, app, theme, body);
    let status_text = if app.workbench.searching {
        format!("Search: {}  Enter apply · Esc close", app.workbench.query)
    } else {
        safe_text(&app.status)
    };
    frame.render_widget(
        Paragraph::new(status_text).style(if app.workbench.error.is_some() {
            theme.tone("danger")
        } else {
            theme.muted()
        }),
        status,
    );
    let hint = if app.mode == Mode::Workbench {
        if app.workbench.nav {
            " ↑↓ section  Enter open  Esc close  q quit".to_string()
        } else {
            format!(" {}", crate::views::hints(app.workbench.screen))
        }
    } else if area.width < 55 {
        if app
            .prompt
            .as_ref()
            .is_some_and(|p| p.kind == crate::app::PromptKind::Confirm)
        {
            " y yes  n no  Esc".to_string()
        } else if app.prompt.is_some() {
            " Enter answer PgUp/Dn Esc".to_string()
        } else if app.mode == Mode::Form {
            " Tab field ^S submit Esc".to_string()
        } else if app.mode == Mode::Result {
            " ↑↓ PgUp/Dn Esc q".to_string()
        } else {
            " ↑↓ Enter Tab q".to_string()
        }
    } else if app
        .prompt
        .as_ref()
        .is_some_and(|p| p.kind == crate::app::PromptKind::Confirm)
    {
        " y yes · n no · Esc abort".to_string()
    } else if app.prompt.is_some() {
        " Enter answer · PgUp/PgDn plan · Esc abort".to_string()
    } else if app.mode == Mode::Form {
        " Tab next · ←→ pick · Ctrl+S submit · Ctrl+J new line · Esc cancel".to_string()
    } else if app.mode == Mode::Result {
        " ↑↓ PgUp/PgDn scroll · Y copy · Esc back/abort · q quit".to_string()
    } else {
        " ↑↓ select · Enter open · Tab context · q quit".to_string()
    };
    frame.render_widget(Paragraph::new(hint).style(theme.chrome()), footer);
}

fn render_body(frame: &mut Frame, app: &mut AppState, theme: Theme, body: Rect) {
    let content = if app.prompt.is_some() {
        let [result, prompt] = Layout::vertical([
            Constraint::Min(3),
            Constraint::Length(4.min(body.height.saturating_sub(3))),
        ])
        .areas(body);
        render_prompt(frame, app, prompt, theme);
        result
    } else {
        body
    };
    app.approval_visible = content.height > 2 && content.width > 2;
    app.copy_area = Some(content);
    match app.mode {
        Mode::Workbench => crate::views::render::render(frame, app, content, theme),
        Mode::Catalog => render_catalog(frame, app, content, theme),
        Mode::Form => render_form(frame, app, content, theme),
        Mode::Result | Mode::Guide => render_result(frame, app, content, theme),
    }
}

/// One powerline segment: text on a colored block, then the arrow into the next block.
fn segment(spans: &mut Vec<Span<'static>>, text: String, style: Style, next: Style, theme: Theme) {
    spans.push(Span::styled(text, style));
    if theme.colored() {
        // The arrow takes this block's color on the next block's background.
        let arrow = Style::default()
            .fg(style.bg.unwrap_or(ratatui::style::Color::Reset))
            .bg(next.bg.unwrap_or(ratatui::style::Color::Reset));
        spans.push(Span::styled("\u{e0b0}", arrow));
    } else {
        spans.push(Span::raw(" > "));
    }
}

/// The section the workbench shows, in words, for the breadcrumb and status line.
fn section_name(app: &AppState) -> &'static str {
    use crate::views::Screen;
    if app.mode != Mode::Workbench {
        return match app.mode {
            Mode::Catalog => "Commands",
            Mode::Form => "Form",
            _ => "Result",
        };
    }
    match app.workbench.screen {
        Screen::Home => "Home",
        Screen::Project => "Project",
        Screen::Orbit => "Repositories",
        Screen::Missions | Screen::Ticket | Screen::Plan => "Tickets",
        Screen::Memory | Screen::MemoryDetail => "Memory",
        Screen::Prompts | Screen::PromptDetail => "Prompts",
        Screen::Intent => "Intent",
        Screen::Config => "Config",
        Screen::Runs | Screen::RunDetail => "Runs",
        Screen::Commands => "Commands",
        Screen::Help => "Help",
        Screen::Setup => "Setup",
        Screen::Git => "Git",
        Screen::Switch => "Switch project",
    }
}

/// The panel layout's frame (ADR 0100): a powerline breadcrumb on top, the panels, a powerline
/// status line with the mode, and LazyGit-style key hints at the bottom.
fn render_panels_chrome(frame: &mut Frame, app: &mut AppState, theme: Theme, area: Rect) {
    // The tab layout (ADR 0100 amendment 2) frames the workbench in dashed lines with the
    // section tabs on top; it needs room for its frame, so small terminals get the plain chrome.
    let tabs = crate::layout::installed().layout.style == crate::layout::Style::Tabs
        && area.width >= 60
        && area.height >= 16;
    let [top, rest] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
    let (tab_row, body, status, footer) = if tabs {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_set(DASHED)
            .border_style(theme.focused())
            .title(Span::styled(
                format!(" {} ", section_name(app)),
                theme.tone("attention").add_modifier(Modifier::BOLD),
            ))
            .style(theme.panel());
        let inner = block.inner(rest);
        frame.render_widget(block, rest);
        let [tab_row, rule_top, body, status, rule_bottom, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        for row in [rule_top, rule_bottom] {
            rule(frame, row, theme);
        }
        let pad = |r: Rect| Rect {
            x: r.x + 1,
            width: r.width.saturating_sub(2),
            ..r
        };
        (Some(pad(tab_row)), body, pad(status), pad(footer))
    } else {
        let [body, status, footer] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(rest);
        (None, body, status, footer)
    };
    let lavender = theme.selected();
    let mint = theme.chrome();
    let clear = theme.panel();
    let project = match &app.scope {
        Some(scope) => scope
            .locked()
            .map(safe_text)
            .unwrap_or_else(|| safe_text(&scope.dir.display().to_string())),
        None => app
            .context
            .get("project")
            .filter(|id| !id.is_empty())
            .map(|id| safe_text(id))
            .unwrap_or_else(|| "no project".into()),
    };
    let mut spans = Vec::new();
    segment(&mut spans, " luuna ".into(), lavender, mint, theme);
    segment(&mut spans, format!(" {project} "), mint, clear, theme);
    if !tabs {
        spans.push(Span::styled(
            format!(" {}", section_name(app)),
            theme.accent(),
        ));
    }
    let connection = safe_text(&app.connection);
    let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    let pad = usize::from(top.width).saturating_sub(used + connection.chars().count() + 1);
    spans.push(Span::raw(" ".repeat(pad)));
    spans.push(Span::styled(
        connection.clone(),
        theme.tone(state_tone(&app.connection)),
    ));
    frame.render_widget(Paragraph::new(Line::from(spans)).style(theme.base()), top);
    if let Some(row) = tab_row {
        frame.render_widget(
            Paragraph::new(crate::views::render::tab_bar(app, row.width, theme)),
            row,
        );
    }
    render_body(frame, app, theme, body);
    // Status line: mode block, section, then what the workbench last said.
    let mode = if app.workbench.searching {
        "SEARCH"
    } else if app.prompt.is_some() {
        "CONFIRM"
    } else {
        match app.mode {
            Mode::Form => "FORM",
            Mode::Catalog => "COMMAND",
            Mode::Result | Mode::Guide => "VIEW",
            Mode::Workbench => "NORMAL",
        }
    };
    let mut spans = Vec::new();
    segment(&mut spans, format!(" {mode} "), mint, clear, theme);
    let message = if app.workbench.searching {
        format!(" Search: {}  Enter apply · Esc close", app.workbench.query)
    } else {
        format!(" {}", safe_text(&app.status))
    };
    spans.push(Span::styled(
        message,
        if app.workbench.error.is_some() {
            theme.tone("danger")
        } else {
            theme.muted()
        },
    ));
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(theme.base()),
        status,
    );
    let hints = if app.mode == Mode::Workbench && !app.workbench.nav {
        crate::views::hints(app.workbench.screen)
            .split("  ")
            .filter(|item| !item.is_empty())
            .map(|item| match item.split_once(' ') {
                Some((key, label)) => format!("{}: {key}", capitalize(label)),
                None => item.to_string(),
            })
            .collect::<Vec<_>>()
            .join(" | ")
    } else if app.mode == Mode::Form {
        "Next: tab | Pick: ←→ | Submit: ctrl+s | Cancel: esc".into()
    } else if app.prompt.is_some() {
        "Answer: enter | Abort: esc".into()
    } else {
        "Select: ↑↓ | Open: enter | Copy: Y | Back: esc | Quit: q".into()
    };
    let version = concat!("luuna v", env!("CARGO_PKG_VERSION"));
    let width = usize::from(footer.width);
    let hints: String = hints
        .chars()
        .take(width.saturating_sub(version.len() + 2))
        .collect();
    let pad = width.saturating_sub(hints.chars().count() + version.len());
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(hints, theme.accent()),
            Span::raw(" ".repeat(pad)),
            Span::styled(version, theme.muted()),
        ]))
        .style(theme.base()),
        footer,
    );
}

/// Dashed frame lines for the tab layout, after the owner's oh-my-posh settings screen.
const DASHED: ratatui::symbols::border::Set = ratatui::symbols::border::Set {
    top_left: "╭",
    top_right: "╮",
    bottom_left: "╰",
    bottom_right: "╯",
    vertical_left: "╎",
    vertical_right: "╎",
    horizontal_top: "╌",
    horizontal_bottom: "╌",
};

/// A dashed rule across a framed row, joined to the frame's sides.
fn rule(frame: &mut Frame, row: Rect, theme: Theme) {
    let row = Rect {
        x: row.x.saturating_sub(1),
        width: row.width + 2,
        ..row
    };
    let inner = usize::from(row.width.saturating_sub(2));
    frame.render_widget(
        Paragraph::new(format!("├{}┤", "╌".repeat(inner))).style(theme.focused()),
        row,
    );
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn panel(title: impl Into<Line<'static>>, theme: Theme) -> Block<'static> {
    Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(theme.border())
        .border_style(theme.focused())
        .style(theme.panel())
}

fn render_catalog(frame: &mut Frame, app: &mut AppState, area: Rect, theme: Theme) {
    let commands = app.filtered();
    let context = if app.filter.is_empty() {
        "all contexts"
    } else {
        &app.filter
    };
    let title = format!(" Actions / {context} / {} ", commands.len());
    let items = commands
        .iter()
        .map(|command| {
            ListItem::new(Line::from(vec![
                Span::styled(format!("{:<19} ", safe_text(&command.name)), theme.accent()),
                Span::raw(safe_text(&command.action)),
            ]))
        })
        .collect::<Vec<_>>();
    let list = List::new(items)
        .block(panel(title, theme))
        .highlight_style(theme.selected())
        .highlight_symbol("▸ ");
    app.selected = app.selected.min(commands.len().saturating_sub(1));
    let mut state = ListState::default().with_selected(Some(app.selected));
    frame.render_stateful_widget(list, area, &mut state);
}

fn render_form(frame: &mut Frame, app: &mut AppState, area: Rect, theme: Theme) {
    let Some(form) = &app.form else {
        return;
    };
    let block = panel(format!(" {} ", safe_text(&form.command.action)), theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let current = form.fields.get(form.cursor);
    let typing =
        current.is_some_and(|f| !f.fixed || f.choice_index().is_none() && !f.value.is_empty());
    let [fields_area, edit_area, hint_area] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(match (typing, inner.height >= 12) {
            (false, _) => 0,
            (true, true) => 5,
            (true, false) => 1,
        }),
        Constraint::Length(2.min(inner.height.saturating_sub(2))),
    ])
    .areas(inner);
    // Labels in one column, as wide as the longest (capped), so values line up.
    let column = form
        .fields
        .iter()
        .map(|f| f.label.chars().count())
        .max()
        .unwrap_or(0)
        .min(30)
        .min(usize::from(inner.width) / 3)
        + 2;
    let mut rows: Vec<(Option<usize>, Line<'static>)> = Vec::new();
    for (index, field) in form.fields.iter().enumerate() {
        if field.advanced && !form.fields[..index].iter().any(|f| f.advanced) {
            rows.push((None, Line::raw("")));
            rows.push((None, Line::styled("  More options", theme.muted())));
        }
        let focused = index == form.cursor;
        let label: String = safe_text(&field.label)
            .chars()
            .take(column.saturating_sub(2))
            .collect();
        let mut spans = vec![
            Span::styled(
                if focused { "▸ " } else { "  " },
                if focused {
                    theme.title()
                } else {
                    theme.panel()
                },
            ),
            Span::styled(
                format!("{label:<column$}"),
                if focused {
                    theme.title()
                } else {
                    theme.panel()
                },
            ),
        ];
        let inline = field.fixed
            && field.choices.len() <= 6
            && (field.value.is_empty() || field.choice_index().is_some());
        if inline {
            // A short fixed list shows every choice, the picked one bracketed.
            let picked = field.choice_index();
            for (i, (value, _)) in field.choices.iter().enumerate() {
                let text = safe_text(value);
                spans.push(if Some(i) == picked {
                    Span::styled(format!("[{text}]"), theme.selected())
                } else {
                    Span::styled(format!(" {text} "), theme.muted())
                });
                spans.push(Span::raw(" "));
            }
        } else if field.value.is_empty() {
            spans.push(Span::styled(
                if field.argument {
                    "required"
                } else {
                    "optional"
                },
                theme.muted(),
            ));
            if focused && !field.choices.is_empty() {
                spans.push(Span::styled(
                    format!("  ←→ {} to pick from", field.choices.len()),
                    theme.muted(),
                ));
            }
        } else {
            let value = if field.choice_index().is_some() {
                safe_text(&crate::refs::short_id(&field.value))
            } else {
                safe_text(&field.value).replace('\n', " ↵ ")
            };
            let arrows = focused && field.choices.len() > 1;
            spans.push(Span::styled(
                if arrows {
                    format!("◂ {value} ▸")
                } else {
                    value
                },
                theme.panel(),
            ));
            // A picked record shows its name beside its short id (ADR 0042).
            if let Some(name) = field
                .choice_index()
                .map(|i| &field.choices[i].1)
                .filter(|l| !l.is_empty())
            {
                spans.push(Span::styled(
                    format!("  {}", safe_text(name)),
                    theme.muted(),
                ));
            }
        }
        let style = if focused {
            theme.selected()
        } else {
            theme.panel()
        };
        let mut line = Line::from(spans);
        if focused && !inline {
            line = line.style(style);
        }
        rows.push((Some(index), line));
    }
    let available = usize::from(fields_area.height).max(1);
    let at = rows
        .iter()
        .position(|(i, _)| *i == Some(form.cursor))
        .unwrap_or(0);
    let top = at.saturating_sub(available.saturating_sub(1));
    let lines: Vec<Line> = rows
        .into_iter()
        .skip(top)
        .take(available)
        .map(|(_, l)| l)
        .collect();
    frame.render_widget(Paragraph::new(lines).style(theme.panel()), fields_area);
    let Some(field) = current else {
        return;
    };
    if typing && edit_area.height > 0 {
        let value = wrapped_lines(
            &format!("> {}_", safe_text(&field.value)),
            edit_area.width.max(1),
        );
        let top = value.len().saturating_sub(usize::from(edit_area.height));
        frame.render_widget(
            Paragraph::new(
                value
                    .into_iter()
                    .skip(top)
                    .map(Line::raw)
                    .collect::<Vec<_>>(),
            )
            .style(theme.title()),
            edit_area,
        );
    }
    let how = if field.fixed {
        "←→ or a letter picks. "
    } else if !field.choices.is_empty() {
        "←→ picks, or type. "
    } else {
        ""
    };
    frame.render_widget(
        Paragraph::new(safe_text(&format!("{how}{}", field.hint)))
            .style(theme.muted())
            .wrap(ratatui::widgets::Wrap { trim: true }),
        hint_area,
    );
}

fn render_result(frame: &mut Frame, app: &mut AppState, area: Rect, theme: Theme) {
    let title = if app.active_request.is_some() {
        " Runtime / working · Esc stops waiting "
    } else {
        " Runtime / authoritative response "
    };
    let block = panel(title, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let rows = wrapped_lines(&app.output, inner.width.max(1));
    let maximum = rows
        .len()
        .saturating_sub(usize::from(inner.height))
        .min(usize::from(u16::MAX)) as u16;
    let shown = app.scroll.clamp(maximum);
    let lines = rows
        .into_iter()
        .skip(usize::from(shown))
        .take(usize::from(inner.height))
        .map(Line::raw)
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines).style(theme.panel()), inner);
    if app.output_omitted && inner.height > 0 {
        frame.render_widget(
            Paragraph::new("Earlier display omitted; use events/artifact replay")
                .style(theme.tone("attention")),
            Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
        );
    }
}

fn render_prompt(frame: &mut Frame, app: &AppState, area: Rect, theme: Theme) {
    let Some(prompt) = &app.prompt else {
        return;
    };
    let title = if prompt.kind == crate::app::PromptKind::Hash {
        " Exact plan approval · review above "
    } else {
        " Runtime question "
    };
    let confirm = prompt.kind == crate::app::PromptKind::Confirm;
    let suffix = if prompt.kind == crate::app::PromptKind::Document {
        "^S submit"
    } else if confirm {
        "y yes · n no"
    } else {
        "Enter submit"
    };
    let width = area.width.saturating_sub(2).max(1);
    let question = wrapped_lines(&prompt.question, width)
        .into_iter()
        .next()
        .unwrap_or_default();
    let answer = if confirm {
        "> [y] Yes   [n] No".to_string()
    } else {
        format!("> {}", safe_text(&prompt.value))
    };
    let input = wrapped_lines(&answer, width)
        .into_iter()
        .last()
        .unwrap_or_default();
    let text = format!("{question}\n{input}");
    frame.render_widget(
        Paragraph::new(text)
            .block(panel(format!("{title}{suffix} "), theme))
            .style(theme.accent().add_modifier(Modifier::BOLD)),
        area,
    );
}

/// Cell-aware terminal wrapping is separate from payload storage, so API strings stay unchanged.
pub fn wrapped_lines(text: &str, width: u16) -> Vec<String> {
    let clean = safe_text(text);
    let width = usize::from(width).max(1);
    let mut rows = Vec::new();
    for source in clean.split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for c in source.chars() {
            let cells = UnicodeWidthChar::width(c).unwrap_or(0);
            if cells > width {
                continue;
            }
            if used + cells > width {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push(c);
            used += cells;
        }
        rows.push(row);
    }
    rows
}

/// The project the workbench works on (ADR 0074): the launch folder's, never switched here.
pub fn project_switcher(app: &AppState) -> String {
    if let Some(scope) = &app.scope {
        let dir = safe_text(&scope.dir.display().to_string());
        return match &scope.state {
            crate::scope::ScopeState::Locked(id) => format!(" ▸ {} · {dir}", safe_text(id)),
            crate::scope::ScopeState::Resolving => format!(" ▸ finding the project of {dir}"),
            crate::scope::ScopeState::Unregistered => {
                format!(" ▸ {dir} is not a Luuna project (s sets it up)")
            }
            crate::scope::ScopeState::Ambiguous(_) => {
                format!(" ▸ {dir} holds several projects (run lu in one)")
            }
        };
    }
    match app.context.get("project").filter(|id| !id.is_empty()) {
        Some(id) => format!(" ▸ {}", safe_text(id)),
        None => " ▸ no project".into(),
    }
}

/// The agent sidebar: transcript above, the message being typed below (ADR 0097).
fn render_agent(frame: &mut Frame, app: &AppState, theme: Theme, area: Rect) {
    use crate::sidebar::Entry;
    let agent = &app.agent;
    let border = if agent.focused {
        theme.focused()
    } else {
        theme.chrome()
    };
    let state = if agent.busy {
        " · working (Esc stops)"
    } else {
        ""
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title(format!(" Agent · {}{state} ", agent.mode.label()));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    // The message wraps at the pane's width; once it outgrows its rows, its end stays in view.
    let typed = if agent.input.is_empty() {
        Vec::new()
    } else {
        wrapped_lines(
            &format!("{}{}", agent.input, if agent.focused { "▏" } else { "" }),
            inner.width.max(1),
        )
    };
    let input_rows = (typed.len().max(1) as u16 + 1)
        .min((inner.height / 2).max(3))
        .max(3);
    let [log, input] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(input_rows)]).areas(inner);
    let mut lines: Vec<Line> = Vec::new();
    for entry in &agent.entries {
        let (label, style, text) = match entry {
            Entry::You(t) => ("you", theme.accent(), t),
            Entry::Agent(t) => ("pi", theme.title(), t),
            Entry::Tool(t) => ("·", theme.muted(), t),
            Entry::Note(t) => ("", theme.muted(), t),
            Entry::Error(t) => ("!", theme.tone("danger"), t),
        };
        // Rows are wrapped here, at the width they are drawn in, so the scroll offset counts
        // exactly the rows the pane shows.
        let indent = if label.is_empty() {
            0
        } else {
            label.chars().count() + 1
        };
        let body_width = (log.width as usize).saturating_sub(indent).max(1) as u16;
        let body_style = match entry {
            Entry::Agent(_) | Entry::You(_) => theme.base(),
            _ => style,
        };
        for (i, row) in wrapped_lines(text, body_width).into_iter().enumerate() {
            let head = if i == 0 && !label.is_empty() {
                format!("{label} ")
            } else {
                " ".repeat(indent)
            };
            lines.push(Line::from(vec![
                Span::styled(head, style.add_modifier(Modifier::BOLD)),
                Span::styled(row, body_style),
            ]));
        }
        lines.push(Line::raw(""));
    }
    let total = lines.len().min(u16::MAX as usize) as u16;
    let paragraph = Paragraph::new(lines);
    let bottom = total.saturating_sub(log.height);
    let offset = bottom.saturating_sub(agent.scroll);
    frame.render_widget(paragraph.scroll((offset, 0)).style(theme.base()), log);
    let prompt = if agent.input.is_empty() && agent.focused {
        Paragraph::new("Ask, or /help · Tab: Ask/Act · Enter sends").style(theme.muted())
    } else if agent.input.is_empty() {
        Paragraph::new("F12 or Ctrl+G to type here").style(theme.muted())
    } else {
        let shown = usize::from(input_rows.saturating_sub(1)).max(1);
        let tail = typed[typed.len().saturating_sub(shown)..].join("\n");
        Paragraph::new(tail).style(theme.base())
    };
    frame.render_widget(
        prompt.block(Block::default().borders(Borders::TOP).border_style(border)),
        input,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{CommandDef, MAX_OUTPUT};
    use ratatui::{backend::TestBackend, Terminal};
    use unicode_width::UnicodeWidthStr;
    #[test]
    fn every_size_renders_catalog_forms_results_and_prompt_without_overflow() {
        for (width, height) in [(40, 12), (60, 24), (80, 24), (20, 6), (8, 3)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut app = AppState::default();
            app.commands = (0..61)
                .map(|i| CommandDef {
                    name: format!("action-{i}"),
                    action: "Long action title 界界界".repeat(5),
                    context: "runtime".into(),
                    ..Default::default()
                })
                .collect();
            app.selected = 60;
            terminal
                .draw(|f| render(f, &mut app, Theme { color: true }))
                .unwrap();
            let visible = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            if width >= 20 && height >= 8 {
                assert!(visible.contains("action-60"));
                assert!(visible.contains("q"));
            }
            app.mode = Mode::Result;
            app.output = "界 wide unbroken text ".repeat(1000);
            app.scroll.to_bottom();
            terminal
                .draw(|f| render(f, &mut app, Theme { color: false }))
                .unwrap();
            if width >= 20 && height >= 8 {
                assert!(app.scroll.displayed() < u16::MAX);
            }
            app.output = "x".repeat(MAX_OUTPUT);
            terminal
                .draw(|f| render(f, &mut app, Theme { color: true }))
                .unwrap();
            assert_eq!(
                terminal.backend().buffer().content.len(),
                usize::from(width) * usize::from(height)
            );
        }
    }
    #[test]
    fn the_agent_sidebar_opens_beside_the_workbench_and_keeps_its_newest_line_in_view() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        let mut app = AppState::default();
        app.mode = Mode::Workbench;
        app.key(KeyEvent::new(KeyCode::F(12), KeyModifiers::NONE));
        assert!(app.agent.open && app.agent.focused && app.text_entry());
        // Typed letters go to the pane, not to the workbench's keys ('q' would quit).
        for c in "quit".chars() {
            app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert!(!app.quit);
        assert_eq!(app.agent.input, "quit");
        for i in 0..80 {
            app.agent.note(&format!(
                "note-{i:02} 界 wide text that wraps around the pane"
            ));
        }
        terminal
            .draw(|f| render(f, &mut app, Theme { color: true }))
            .unwrap();
        let visible: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(visible.contains("Agent · Ask"), "{visible}");
        assert!(visible.contains("note-79"));
        assert!(!visible.contains("note-00"));
        // Long words that wrap early still leave the newest text in view.
        app.agent
            .note(&format!("{} LASTWORD", "abcdefghijklmnopqrs ".repeat(60)));
        terminal
            .draw(|f| render(f, &mut app, Theme { color: true }))
            .unwrap();
        let visible: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(visible.contains("LASTWORD"), "{visible}");
        // A long message keeps its newest characters and the cursor in view.
        app.agent.input = format!("{}TAILEND", "word ".repeat(200));
        terminal
            .draw(|f| render(f, &mut app, Theme { color: true }))
            .unwrap();
        let visible: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(visible.contains("TAILEND▏"), "{visible}");
        app.agent.input.clear();
        // Ctrl+G is the same key; Esc leaves the pane and the workbench gets its keys back.
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.agent.open && !app.agent.focused && !app.text_entry());
        app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert!(app.agent.focused);
        app.key(KeyEvent::new(KeyCode::F(12), KeyModifiers::NONE));
        assert!(!app.agent.open);
        // Narrow terminals keep the workbench whole.
        let mut small = Terminal::new(TestBackend::new(60, 20)).unwrap();
        app.agent.toggle();
        small
            .draw(|f| render(f, &mut app, Theme { color: false }))
            .unwrap();
    }
    #[test]
    fn wide_unicode_and_ansi_do_not_overflow() {
        for line in wrapped_lines("界界界\x1b]0;hidden\x07ab\ncombining e\u{301}", 4) {
            assert!(line.width() <= 4);
            assert!(!line.contains("hidden"));
        }
    }

    #[test]
    fn every_plan_line_is_reviewable_at_forty_by_twelve() {
        use crate::app::PendingPrompt;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        let mut app = AppState::default();
        app.mode = Mode::Result;
        app.output = (0..30).map(|i| format!("plan-line-{i:02}\n")).collect();
        app.prompt = Some(PendingPrompt {
            request_id: "p".into(),
            prompt_id: "h".into(),
            kind: crate::app::PromptKind::Hash,
            question: "Type the complete hash".into(),
            value: String::new(),
        });
        for i in 0..30 {
            terminal
                .draw(|f| render(f, &mut app, Theme { color: false }))
                .unwrap();
            let visible = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(app.approval_visible);
            assert!(
                visible.contains(&format!("plan-line-{i:02}")),
                "missing line {i}"
            );
            app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
    }
}
