//! The Home screen: every project with its repositories and next step.
use super::*;

pub(super) fn render_home(frame: &mut Frame, app: &mut AppState, area: Rect, theme: Theme) {
    let home = scoped_home(app);
    let runtime_blockers: Vec<_> = array(&home, "blockers")
        .into_iter()
        .filter(|blocker| text(blocker, "kind") == "runtime")
        .collect();
    let area = if runtime_blockers.is_empty() {
        area
    } else {
        let [banner, rest] =
            Layout::vertical([Constraint::Length(5), Constraint::Min(0)]).areas(area);
        let mut lines = vec![heading("RUNTIME BLOCKER", theme)];
        for blocker in runtime_blockers {
            lines.push(Line::raw(safe_text(&text(&blocker, "detail"))));
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), banner);
        rest
    };
    if let Some(problem) = app.scope.as_ref().and_then(|scope| scope.problem()) {
        let lines = vec![
            heading("THIS FOLDER", theme),
            Line::raw(safe_text(&problem)),
        ];
        paragraph(frame, lines, area, &mut app.scroll, theme);
        return;
    }
    let projects = array(&home, "projects");
    if projects.is_empty() {
        paragraph(frame, empty(app), area, &mut app.scroll, theme);
        return;
    }
    let current = app.workbench.cursor.min(projects.len() - 1);
    let [selector, area] =
        Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).areas(area);
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled(
                if projects.len() > 1 {
                    format!(
                        "> {} ({} of {})",
                        text(&projects[current], "name"),
                        current + 1,
                        projects.len()
                    )
                } else {
                    format!("> {}", text(&projects[current], "name"))
                },
                theme.selected(),
            ),
            Line::styled(
                if projects.len() > 1 {
                    "↑↓ switches project"
                } else {
                    ""
                },
                theme.muted(),
            ),
        ]),
        selector,
    );
    let mut lines = Vec::new();
    for project in projects.iter().skip(current).take(1) {
        lines.push(field("Project", text(project, "id"), theme));
        lines.push(field("Manifest revision", text(project, "revision"), theme));
        if !text(project, "manifest_hash").is_empty() {
            lines.push(field(
                "Manifest hash",
                text(project, "manifest_hash"),
                theme,
            ));
        }
        let count = |key: &str, one: &str, many: &str| {
            let n = project.get(key).and_then(Value::as_u64).unwrap_or(0);
            format!("{n} {}", if n == 1 { one } else { many })
        };
        lines.push(field(
            "Work",
            format!(
                "{}, {}",
                count("tickets", "ticket", "tickets"),
                count("active_workflows", "active run", "active runs")
            ),
            theme,
        ));
        append_repositories(&mut lines, array(project, "repositories"), theme);
        lines.push(Line::raw(""));
        append_glance(&mut lines, app, theme);
    }
    lines.push(heading("NEEDS ATTENTION", theme));
    let blockers = array(&home, "blockers");
    if blockers.is_empty() {
        lines.push(Line::styled("Nothing needs you right now.", theme.muted()));
    }
    for blocker in blockers {
        lines.push(field("Project", text(blocker, "project_id"), theme));
        lines.push(heading(&text(blocker, "title"), theme));
        let state = text(blocker, "state");
        if !state.is_empty() {
            lines.push(status(&state, theme));
        }
        lines.push(Line::raw(text(blocker, "detail")));
        for (key, label) in [("reason", "Why"), ("hint", "Fix"), ("next", "Next")] {
            if !text(blocker, key).is_empty() {
                lines.push(field(label, text(blocker, key), theme));
            }
        }
        lines.push(Line::raw(""));
    }
    let dismissed = home.get("dismissed").and_then(Value::as_u64).unwrap_or(0);
    if dismissed > 0 {
        lines.push(Line::styled(
            format!("{dismissed} dismissed workflow(s) hidden. Runs (7) still lists them."),
            theme.muted(),
        ));
    }
    paragraph(frame, lines, area, &mut app.scroll, theme);
}
/// One line per part of the project, from the reads Home makes after its own: what each holds
/// and the key that opens it. A part not read yet, or not set up, says so.
fn append_glance(lines: &mut Vec<Line<'static>>, app: &AppState, theme: Theme) {
    let keymap = crate::keys::keymap();
    lines.push(heading("AT A GLANCE", theme));
    let row = |label: &str, value: String, action: &str| {
        Line::from(vec![
            Span::styled(format!(" {:>3} ", keymap.hint(action)), theme.accent()),
            Span::styled(format!("{label:<22}"), theme.muted()),
            Span::raw(safe_text(&value)),
        ])
    };
    let loading = |name: &str| {
        if app.workbench.glance.contains(&name) || app.active_request.is_some() {
            "reading…".to_owned()
        } else {
            "not available (r refreshes)".to_owned()
        }
    };
    let memory = snapshot(app, "memory");
    lines.push(row(
        "Expert memory",
        match memory.as_array() {
            Some(records) => {
                let mut scopes = std::collections::BTreeMap::<String, usize>::new();
                for record in records {
                    *scopes.entry(text(record, "scope")).or_default() += 1;
                }
                let parts: Vec<String> = scopes
                    .iter()
                    .map(|(scope, n)| format!("{n} {scope}"))
                    .collect();
                if records.is_empty() {
                    "none yet; s on Expert memory proposes a starter set".into()
                } else {
                    format!(
                        "{} record{} ({})",
                        records.len(),
                        if records.len() == 1 { "" } else { "s" },
                        parts.join(", ")
                    )
                }
            }
            None => loading("memory"),
        },
        "memory",
    ));
    let prompts = snapshot(app, "prompts");
    lines.push(row(
        "Prompts",
        match prompts.as_array() {
            Some(list) if list.is_empty() => "none yet; n on Prompts saves one".into(),
            Some(list) => {
                let names: Vec<String> = list.iter().take(4).map(|p| text(p, "name")).collect();
                format!(
                    "{} versioned: {}{}",
                    list.len(),
                    names.join(", "),
                    if list.len() > 4 { ", …" } else { "" }
                )
            }
            None => loading("prompts"),
        },
        "prompts",
    ));
    let intent = snapshot(app, "intent-show");
    lines.push(row(
        "Intent",
        if intent.is_object() {
            let nodes = array(&intent, "nodes");
            let mut kinds = std::collections::BTreeMap::<String, usize>::new();
            for node in nodes {
                *kinds.entry(text(node, "kind")).or_default() += 1;
            }
            let parts: Vec<String> = kinds.iter().map(|(k, n)| format!("{n} {k}")).collect();
            if nodes.is_empty() {
                "set up, nothing written yet (lu intent plant)".into()
            } else {
                format!(
                    "{} ideas, {} links ({})",
                    nodes.len(),
                    array(&intent, "edges").len(),
                    parts.join(", ")
                )
            }
        } else if app.workbench.glance.contains(&"intent-show") {
            "reading…".into()
        } else {
            "not set up (lu intent init)".into()
        },
        "intent",
    ));
    let files = snapshot(app, "agent-files");
    lines.push(row(
        "Agent instructions",
        if files.is_object() {
            let count = array(&files, "repositories")
                .iter()
                .map(|r| {
                    array(r, "files")
                        .iter()
                        .filter(|f| f["present"] == true)
                        .count()
                })
                .sum::<usize>();
            match files["warnings"].as_u64().unwrap_or(0) {
                0 => format!("{count} file(s), nothing to fix"),
                n => format!("{count} file(s), {n} to fix (open Configuration)"),
            }
        } else {
            loading("agent-files")
        },
        "config",
    ));
    lines.push(Line::raw(""));
}
pub(super) fn append_repositories(
    lines: &mut Vec<Line<'static>>,
    repositories: &[Value],
    theme: Theme,
) {
    for repository in repositories {
        lines.push(field(
            "Repository",
            text(repository, "repository_id"),
            theme,
        ));
        lines.push(field("Checkout", text(repository, "local_path"), theme));
        if let Some(baseline) = repository.get("baseline").filter(|v| !v.is_null()) {
            lines.push(status(&text(baseline, "status"), theme));
            for (key, label) in [
                ("run_id", "Baseline run"),
                ("manifest_revision", "Manifest revision"),
                ("commit", "Commit"),
                ("reason", "Reason"),
            ] {
                if !text(baseline, key).is_empty() {
                    lines.push(field(label, text(baseline, key), theme));
                }
            }
        } else {
            lines.push(Line::styled("Baseline: none yet", theme.muted()));
        }
        if let Some(prerequisite) = repository.get("prerequisite").filter(|v| !v.is_null()) {
            lines.push(field(
                "Testing prerequisite",
                text(prerequisite, "reason"),
                theme,
            ));
        }
    }
}
