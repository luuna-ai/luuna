//! Intent (formerly Roots, ADR 0080) and Configuration (ADR 0098): a list on the left and the
//! selected record on the right, the same shape as the other collections.
use super::*;

/// The mark and tone of one audit finding.
fn finding_line(finding: &Value, theme: Theme) -> Line<'static> {
    let (mark, tone) = match text(finding, "level").as_str() {
        "ok" => ("+", "success"),
        "warning" => ("!", "attention"),
        _ => ("-", "neutral"),
    };
    Line::styled(
        format!("{mark} {}", text(finding, "text")),
        theme.tone(tone),
    )
}

fn worst(file: &Value) -> &'static str {
    let levels: Vec<String> = array(file, "findings")
        .iter()
        .map(|f| text(f, "level"))
        .collect();
    if levels.iter().any(|l| l == "warning") {
        "!"
    } else if levels.iter().any(|l| l == "ok") {
        "+"
    } else {
        "-"
    }
}

pub(super) fn render_records(frame: &mut Frame, app: &mut AppState, area: Rect, theme: Theme) {
    let screen = app.workbench.screen;
    let records = rows(app);
    let [summary, body] = Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).areas(area);
    let summary_text = match screen {
        Screen::Intent => {
            let view = snapshot(app, "intent-show");
            if view.is_null() {
                String::new()
            } else {
                format!(
                    "Tier {} · {} ideas · {} links\nlu intent captures, links and decides them; this view reads.",
                    text(&view["settings"], "tier"),
                    array(&view, "nodes").len(),
                    array(&view, "edges").len()
                )
            }
        }
        _ => {
            let files = snapshot(app, "agent-files");
            if files.is_null() {
                String::new()
            } else {
                format!(
                    "{} file(s) · {} warning(s)\nEnter or e edits in $EDITOR; Luuna re-audits when it closes.",
                    records.len(),
                    text(&files, "warnings")
                )
            }
        }
    };
    frame.render_widget(Paragraph::new(summary_text).style(theme.muted()), summary);
    if records.is_empty() {
        let mut lines = empty(app);
        if screen == Screen::Intent && app.active_request.is_none() {
            lines.insert(
                0,
                Line::raw("No intent yet. Run lu intent init, then lu intent plant to write down why this project exists."),
            );
        }
        paragraph(frame, lines, body, &mut Default::default(), theme);
        return;
    }
    // Side by side when there is room; otherwise the list above the selected record, so the
    // audit and the links are readable at every width.
    let (list_area, preview_area) = if body.width >= 72 {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(38), Constraint::Percentage(62)])
                .areas(body);
        (left, Some(right))
    } else {
        let list_height = (records.len() as u16 + 1).min(body.height / 3).max(1);
        let [top, bottom] =
            Layout::vertical([Constraint::Length(list_height), Constraint::Min(1)]).areas(body);
        (top, Some(bottom))
    };
    let items = records
        .iter()
        .map(|record| {
            let line = match screen {
                Screen::Intent => format!("{} {}", text(record, "kind"), text(record, "slug")),
                _ => format!(
                    "{} {}  {}",
                    worst(record),
                    text(record, "path"),
                    text(record, "repository")
                ),
            };
            let tone = match screen {
                Screen::Config if worst(record) == "!" => theme.tone("attention"),
                _ => theme.panel(),
            };
            ListItem::new(Line::styled(line, tone))
        })
        .collect::<Vec<_>>();
    let current = app.workbench.cursor.min(records.len() - 1);
    let mut state = ListState::default().with_selected(Some(current));
    frame.render_stateful_widget(
        List::new(items)
            .highlight_style(theme.selected())
            .highlight_symbol("> "),
        list_area,
        &mut state,
    );
    let Some(preview_area) = preview_area else {
        return;
    };
    let block = Block::default()
        .borders(if body.width >= 72 {
            Borders::LEFT
        } else {
            Borders::TOP
        })
        .border_type(BorderType::Double)
        .border_style(theme.muted());
    let inside = block.inner(preview_area);
    frame.render_widget(block, preview_area);
    let record = &records[current];
    let lines = match screen {
        Screen::Intent => intent_lines(app, record, theme),
        _ => file_lines(record, theme),
    };
    paragraph(frame, lines, inside, &mut app.scroll, theme);
}

fn intent_lines(app: &AppState, node: &Value, theme: Theme) -> Vec<Line<'static>> {
    let mut lines = vec![
        heading(&text(node, "slug"), theme),
        field("Kind", text(node, "kind"), theme),
        status(&text(node, "status"), theme),
        field("Written by", text(node, "author"), theme),
        field("Since", text(node, "createdAt"), theme),
    ];
    if !text(node, "decidedBy").is_empty() {
        lines.push(field("Decided by", text(node, "decidedBy"), theme));
    }
    if !text(node, "decisionReason").is_empty() {
        lines.push(field("Why", text(node, "decisionReason"), theme));
    }
    let id = text(node, "id");
    let view = snapshot(app, "intent-show");
    let slug = |node_id: &str| {
        array(&view, "nodes")
            .iter()
            .find(|n| text(n, "id") == node_id)
            .map(|n| text(n, "slug"))
            .unwrap_or_else(|| node_id.to_owned())
    };
    let links: Vec<&Value> = array(&view, "edges")
        .iter()
        .filter(|e| text(e, "from") == id || text(e, "to") == id)
        .collect();
    lines.push(Line::raw(""));
    lines.push(heading("LINKS", theme));
    if links.is_empty() {
        lines.push(Line::styled("Not linked to anything yet.", theme.muted()));
    }
    for edge in links {
        lines.push(Line::raw(format!(
            "{} {} {}",
            slug(&text(edge, "from")),
            text(edge, "rel"),
            slug(&text(edge, "to"))
        )));
    }
    lines
}

fn file_lines(file: &Value, theme: Theme) -> Vec<Line<'static>> {
    let mut lines = vec![
        heading(&text(file, "path"), theme),
        Line::styled(text(file, "purpose"), theme.muted()),
        field("Repository", text(file, "repository"), theme),
        field("Checkout", text(file, "local_path"), theme),
    ];
    if !file["present"].as_bool().unwrap_or(false) {
        lines.push(Line::styled(
            "Missing. Enter creates it and opens your editor.",
            theme.tone("attention"),
        ));
    } else if !text(file, "link").is_empty() {
        lines.push(field("Links to", text(file, "link"), theme));
    } else {
        lines.push(field(
            "Size",
            format!("{} bytes", text(file, "bytes")),
            theme,
        ));
        if !text(file, "hash").is_empty() {
            lines.push(field(
                "sha256",
                text(file, "hash").chars().take(12).collect::<String>(),
                theme,
            ));
        }
    }
    lines.push(Line::raw(""));
    lines.push(heading("AUDIT", theme));
    let findings = array(file, "findings");
    if findings.is_empty() {
        lines.push(Line::styled("Nothing to note.", theme.muted()));
    }
    for finding in findings {
        lines.push(finding_line(finding, theme));
    }
    if let Some(content) = file.get("content").and_then(Value::as_str) {
        lines.push(Line::raw(""));
        lines.push(heading("CONTENT", theme));
        for line in content.lines() {
            lines.push(Line::raw(safe_text(line)));
        }
    }
    lines
}
