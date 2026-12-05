//! The Git tab (lazygit-style: files, diff, branches, log, stashes) and the Switch project list.
use super::*;

fn file_line(file: &Value, theme: Theme) -> Line<'static> {
    let index = text(file, "index");
    let worktree = text(file, "worktree");
    let kind = text(file, "kind");
    let tone = match kind.as_str() {
        "conflicted" => theme.tone("danger"),
        "untracked" => theme.tone("attention"),
        _ if worktree == "." => theme.tone("success"),
        _ => theme.tone("active"),
    };
    let mut path = text(file, "path");
    let original = text(file, "original");
    if !original.is_empty() {
        path = format!("{original} → {path}");
    }
    Line::from(vec![
        Span::styled(format!("{index}{worktree} "), tone),
        Span::raw(path),
    ])
}

fn summary(view: &Value) -> String {
    let panel = &view["panel"];
    let mut parts = vec![text(view, "repository_id")];
    let branch = text(panel, "branch");
    parts.push(if branch.is_empty() {
        format!("detached at {}", text(panel, "head"))
    } else {
        format!("on {branch}")
    });
    match panel.get("upstream").filter(|u| u.is_object()) {
        Some(u) => parts.push(format!(
            "{} ↑{} ↓{}",
            text(u, "name"),
            text(u, "ahead"),
            text(u, "behind")
        )),
        None => parts.push("no upstream (P pushes and sets it)".into()),
    }
    let files = array(panel, "files");
    let staged = files
        .iter()
        .filter(|f| {
            !matches!(text(f, "index").as_str(), "." | "?") && text(f, "kind") != "conflicted"
        })
        .count();
    parts.push(format!("{} changed, {staged} staged", files.len()));
    let repositories = array(view, "repositories").len();
    if repositories > 1 {
        parts.push(format!("[ ] {repositories} repositories"));
    }
    parts.join(" · ")
}

pub(super) fn render_git(frame: &mut Frame, app: &mut AppState, area: Rect, theme: Theme) {
    let view = snapshot(app, "git");
    let [top, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
    if view.is_null() {
        let line = if app.active_request.is_some() {
            "Reading the checkout…".to_string()
        } else {
            format!(
                "Not loaded yet. {} refreshes.",
                crate::keys::keymap().hint("refresh")
            )
        };
        frame.render_widget(Paragraph::new(line).style(theme.muted()), top);
        return;
    }
    frame.render_widget(
        Paragraph::new(cell(&summary(&view), usize::from(top.width))).style(theme.muted()),
        top,
    );
    let error = text(&view, "error");
    if !error.is_empty() {
        let lines = vec![
            Line::styled(format!("! {error}"), theme.tone("danger")),
            field("Checkout", text(&view, "local_path"), theme),
        ];
        paragraph(frame, lines, body, &mut app.scroll, theme);
        return;
    }
    let panel = view["panel"].clone();
    let files = rows(app);
    let wide = body.width >= 90;
    let (left, right) = if wide {
        let [l, r] = Layout::horizontal([Constraint::Percentage(42), Constraint::Percentage(58)])
            .areas(body);
        (l, r)
    } else {
        let [l, r] =
            Layout::vertical([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(body);
        (l, r)
    };
    let [files_area, refs_area] =
        Layout::vertical([Constraint::Percentage(60), Constraint::Percentage(40)]).areas(left);
    // Files.
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.muted())
        .title(Line::styled(" Files ", theme.title()));
    let inner = block.inner(files_area);
    frame.render_widget(block, files_area);
    if files.is_empty() {
        let mut lines = vec![Line::styled("Clean: nothing to commit.", theme.muted())];
        if let Some(what) = panel.get("in_progress").and_then(Value::as_str) {
            lines.push(Line::styled(
                format!("! {what} is in progress"),
                theme.tone("attention"),
            ));
        }
        frame.render_widget(Paragraph::new(lines), inner);
    } else {
        let items = files
            .iter()
            .map(|f| ListItem::new(clip(file_line(f, theme), usize::from(inner.width))))
            .collect::<Vec<_>>();
        let mut state =
            ListState::default().with_selected(Some(app.workbench.cursor.min(files.len() - 1)));
        frame.render_stateful_widget(
            List::new(items)
                .highlight_style(theme.selected())
                .highlight_symbol("> "),
            inner,
            &mut state,
        );
    }
    // Branches and stashes.
    let mut refs = vec![Line::styled("Branches", theme.title())];
    for branch in array(&panel, "branches").iter().take(12) {
        let current = branch.get("current") == Some(&Value::Bool(true));
        let upstream = text(branch, "upstream");
        refs.push(Line::from(vec![
            Span::styled(
                format!(
                    "{} {}",
                    if current { "*" } else { " " },
                    text(branch, "name")
                ),
                if current {
                    theme.tone("success")
                } else {
                    theme.panel()
                },
            ),
            Span::styled(
                if upstream.is_empty() {
                    String::new()
                } else {
                    format!("  → {upstream}")
                },
                theme.muted(),
            ),
        ]));
    }
    let stashes = array(&panel, "stashes");
    if !stashes.is_empty() {
        refs.push(Line::styled("Stashes (S pops the newest)", theme.title()));
        for stash in stashes.iter().take(6) {
            refs.push(Line::raw(format!(
                "  {}  {}",
                text(stash, "reference"),
                text(stash, "subject")
            )));
        }
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.muted());
    let inner = block.inner(refs_area);
    frame.render_widget(block, refs_area);
    frame.render_widget(Paragraph::new(cell_lines(refs, inner.width)), inner);
    // Diff of the selected path, else the log.
    let diff = snapshot(app, "git-diff");
    let selected_path = files
        .get(app.workbench.cursor)
        .map(|f| text(f, "path"))
        .unwrap_or_default();
    let mut lines = Vec::new();
    let title;
    if !diff.is_null() && text(&diff, "path") == selected_path {
        title = format!(
            " Diff {} ({}) ",
            selected_path,
            if diff.get("staged") == Some(&Value::Bool(true)) {
                "staged"
            } else {
                "not staged"
            }
        );
        for line in text(&diff, "diff").lines() {
            let tone = if line.starts_with('+') && !line.starts_with("+++") {
                theme.tone("success")
            } else if line.starts_with('-') && !line.starts_with("---") {
                theme.tone("danger")
            } else if line.starts_with("@@") {
                theme.tone("active")
            } else {
                theme.muted()
            };
            lines.push(Line::styled(safe_text(line), tone));
        }
    } else {
        title = " Recent commits (Enter shows the selected path's diff) ".into();
        for commit in array(&panel, "log") {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{} ", text(commit, "commit")),
                    theme.tone("attention"),
                ),
                Span::raw(text(commit, "subject")),
                Span::styled(
                    format!("  {} · {}", text(commit, "author"), text(commit, "when")),
                    theme.muted(),
                ),
            ]));
        }
        if lines.is_empty() {
            lines.push(Line::styled("No commits yet.", theme.muted()));
        }
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.muted())
        .title(Line::styled(title, theme.title()));
    let inner = block.inner(right);
    frame.render_widget(block, right);
    paragraph(frame, lines, inner, &mut app.scroll, theme);
}

pub(super) fn render_switch(frame: &mut Frame, app: &mut AppState, area: Rect, theme: Theme) {
    let projects = crate::views::git::switch_rows(app);
    let mut lines = Vec::new();
    if let Some(id) = app.workbench.switch_target.clone() {
        if let Some(target) = projects.iter().find(|p| text(p, "id") == id) {
            for (i, line) in crate::views::git::switch_summary(app, target)
                .into_iter()
                .enumerate()
            {
                lines.push(if i == 0 {
                    heading(&line, theme)
                } else {
                    Line::raw(line)
                });
            }
            paragraph(frame, lines, area, &mut app.scroll, theme);
            return;
        }
    }
    lines.push(Line::styled(
        "One project per window: switching reopens this window in the other project's folder, as running lu there would.",
        theme.muted(),
    ));
    lines.push(Line::raw(""));
    let [intro, list] = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).areas(area);
    frame.render_widget(Paragraph::new(cell_lines(lines, intro.width)), intro);
    if projects.is_empty() {
        frame.render_widget(
            Paragraph::new("No registered projects were listed when this window opened.")
                .style(theme.muted()),
            list,
        );
        return;
    }
    let items = projects
        .iter()
        .map(|p| {
            let current = p["current"] == Value::Bool(true);
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!(
                        "{}{}",
                        text(p, "name"),
                        if current { "  (open here)" } else { "" }
                    ),
                    if current {
                        theme.tone("success")
                    } else {
                        theme.title()
                    },
                ),
                Span::styled(format!("  {}", text(p, "checkout")), theme.muted()),
            ]))
        })
        .collect::<Vec<_>>();
    let mut state =
        ListState::default().with_selected(Some(app.workbench.cursor.min(projects.len() - 1)));
    frame.render_stateful_widget(
        List::new(items)
            .highlight_style(theme.selected())
            .highlight_symbol("> "),
        list,
        &mut state,
    );
}
