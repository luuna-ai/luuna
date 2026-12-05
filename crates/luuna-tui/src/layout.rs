//! The workbench's panel layout and the developer's own commands, from the settings file
//! (ADR 0100). This module holds the settings, their validation and the pure geometry that
//! turns a terminal area into panels; it draws nothing and runs nothing. `style: "tabs"`
//! (the default) puts the sections in a tab bar across the top with the section's own list
//! and item content below; `style: "panels"` is the LazyGit-style layout: a stack of side
//! panels, a main pane for the focused panel's selection, and an optional command log;
//! `style: "classic"` keeps the one-section-at-a-time workbench with a side menu.
use crate::keys::{self, Keymap};
use ratatui::layout::{Constraint, Layout, Rect};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

/// Every panel the panel layout can show: id, title, what it lists. The ids are the names the
/// settings file uses; `roots` is accepted for `intent` (ADR 0080 renamed Roots to Intent).
pub const PANELS: &[(&str, &str, &str)] = &[
    (
        "status",
        "Status",
        "Project, connection, next plan inputs and blockers",
    ),
    (
        "project",
        "Project",
        "Registered repositories and their state",
    ),
    (
        "repositories",
        "Repositories",
        "Every repository at once (Orbit)",
    ),
    ("git", "Git", "Branch, changes and commits of the checkout"),
    (
        "tickets",
        "Tickets",
        "Ready, in progress and blocked tickets",
    ),
    ("memory", "Memory", "Expertise domains and records"),
    ("prompts", "Prompts", "Versioned prompts"),
    ("intent", "Intent", "Ideas, questions and sprouts (Roots)"),
    ("runs", "Runs", "Plans, runs and their evidence"),
    (
        "config",
        "Config",
        "Settings, AGENTS.md, CLAUDE.md and store configuration",
    ),
];

/// The fewest rows the main pane keeps for a section's renderer (frame, heading and a few
/// rows of content). Below it the log is dropped, then the workbench draws the classic body.
pub const MAIN_MIN: u16 = 12;

/// The panel stack when the settings name none.
pub const DEFAULT_PANELS: &[&str] = &[
    "status", "tickets", "memory", "prompts", "intent", "runs", "git",
];

/// Placeholders a custom command's arguments may use. Each is the focused selection of that
/// kind, or the current folder; a command naming one with no value is refused before it runs.
pub const PLACEHOLDERS: &[(&str, &str)] = &[
    ("cwd", "The workbench's current folder"),
    ("project", "The open project's id"),
    ("repo", "The selected repository's checkout path"),
    ("ticket", "The selected ticket's Missions id"),
    ("memory", "The selected memory record's id"),
    ("prompt", "The selected prompt's name"),
    ("run", "The selected run's id"),
    (
        "selection",
        "The focused panel's selected id, whatever its kind",
    ),
];

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Style {
    Classic,
    /// LazyGit-style side panels (ADR 0100 amendment 1).
    Panels,
    /// Section tabs across the top, the section's own list and item content below
    /// (ADR 0100 amendment 2, the default).
    #[default]
    Tabs,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Portrait {
    /// Stack the main pane under the side panels when the terminal is narrower than
    /// `portrait_below` columns.
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct LayoutConfig {
    pub style: Style,
    /// Side panels, top to bottom, by id. Unknown or repeated ids are reported and skipped.
    pub panels: Vec<String>,
    /// Side column width in percent of the terminal, 15 to 60.
    pub side_width: u16,
    /// The focused side panel takes the spare height; the others shrink to their title and a row.
    pub expand_focused: bool,
    /// Show the command log (what the workbench and custom commands ran) under the main pane.
    pub command_log: bool,
    /// Command log height in rows, 3 to 20.
    pub log_height: u16,
    pub portrait: Portrait,
    /// Columns below which `portrait: "auto"` stacks the main pane under the panels.
    pub portrait_below: u16,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        LayoutConfig {
            style: Style::Tabs,
            panels: DEFAULT_PANELS.iter().map(|s| s.to_string()).collect(),
            side_width: 33,
            expand_focused: true,
            command_log: true,
            log_height: 6,
            portrait: Portrait::Auto,
            portrait_below: 100,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Output {
    /// Append the output to the command log.
    #[default]
    Log,
    /// Show the output in a scrollable popup.
    Popup,
    /// Run quietly; only the exit status reaches the status line.
    None,
}

/// One developer-defined command (LazyGit's `customCommands`). It runs one program with an
/// argument list, never through a shell, under the developer's own permissions, like
/// `lu repos exec`; it is not evidence and satisfies no gate.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CustomCommand {
    /// The key, spelled as in `keys` (for example `ctrl+t` or `T`).
    pub key: String,
    /// A panel id where the key works, or `global`.
    #[serde(default = "global")]
    pub context: String,
    pub description: String,
    /// Program and arguments. `{name}` is replaced by a placeholder's value; `{{` and `}}` are
    /// literal braces.
    pub command: Vec<String>,
    /// Ask before running. Defaults to true.
    #[serde(default = "yes")]
    pub confirm: bool,
    #[serde(default)]
    pub output: Output,
}

fn global() -> String {
    "global".into()
}

fn yes() -> bool {
    true
}

/// The canonical panel id for a settings name, or `None` when it names no panel.
pub fn panel_id(name: &str) -> Option<&'static str> {
    let name = name.trim().to_ascii_lowercase();
    let name = match name.as_str() {
        "roots" => "intent",
        "orbit" | "repos" => "repositories",
        "missions" => "tickets",
        "home" => "status",
        other => other,
    };
    PANELS.iter().map(|(id, _, _)| *id).find(|id| *id == name)
}

/// The layout a settings value describes. A value that does not fit the settings shape is
/// reported and the defaults are used, so it never discards the rest of the settings file.
pub fn from_value(value: &serde_json::Value, warnings: &mut Vec<String>) -> LayoutConfig {
    if value.is_null() {
        return validated(&LayoutConfig::default(), warnings);
    }
    match serde_json::from_value::<LayoutConfig>(value.clone()) {
        Ok(config) => validated(&config, warnings),
        Err(error) => {
            warnings.push(format!("layout ignored: {error}"));
            LayoutConfig::default()
        }
    }
}

/// Each command entry read on its own, so one malformed entry is reported and skipped
/// while every other entry and setting still loads.
pub fn commands_from_values(
    values: &[serde_json::Value],
    keymap: &Keymap,
    warnings: &mut Vec<String>,
) -> Vec<CustomCommand> {
    let mut parsed = Vec::new();
    for (index, value) in values.iter().enumerate() {
        match serde_json::from_value::<CustomCommand>(value.clone()) {
            Ok(command) => parsed.push((index, command)),
            Err(error) => warnings.push(format!("commands[{index}] ignored: {error}")),
        }
    }
    validated_indexed(&parsed, keymap, warnings)
}

/// A usable layout: panels resolved to known ids, sizes clamped, problems reported.
pub fn validated(config: &LayoutConfig, warnings: &mut Vec<String>) -> LayoutConfig {
    let mut layout = config.clone();
    let mut seen = BTreeSet::new();
    let mut panels = Vec::new();
    for name in &config.panels {
        match panel_id(name) {
            Some(id) if seen.insert(id) => panels.push(id.to_string()),
            Some(id) => warnings.push(format!(
                "layout.panels: {id} is listed twice; kept the first"
            )),
            None => warnings.push(format!(
                "layout.panels: unknown panel {name:?}; panels are {}",
                PANELS
                    .iter()
                    .map(|(id, _, _)| *id)
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
    if panels.is_empty() {
        if !config.panels.is_empty() {
            warnings.push("layout.panels: no usable panel; using the default stack".into());
        }
        panels = DEFAULT_PANELS.iter().map(|s| s.to_string()).collect();
    }
    layout.panels = panels;
    let clamp = |name: &str, value: u16, low: u16, high: u16, warnings: &mut Vec<String>| {
        if (low..=high).contains(&value) {
            value
        } else {
            warnings.push(format!("layout.{name}: {value} is outside {low} to {high}"));
            value.clamp(low, high)
        }
    };
    layout.side_width = clamp("side_width", config.side_width, 15, 60, warnings);
    layout.log_height = clamp("log_height", config.log_height, 3, 20, warnings);
    layout.portrait_below = clamp("portrait_below", config.portrait_below, 40, 400, warnings);
    layout
}

/// The commands that can run: each key parses, its context is a panel or `global`, its program
/// is named, its placeholders are known, and its key neither repeats another command's key in
/// the same context nor shadows a workbench binding. The rest are reported and skipped.
pub fn validated_commands(
    commands: &[CustomCommand],
    keymap: &Keymap,
    warnings: &mut Vec<String>,
) -> Vec<CustomCommand> {
    let indexed: Vec<_> = commands.iter().cloned().enumerate().collect();
    validated_indexed(&indexed, keymap, warnings)
}

fn validated_indexed(
    commands: &[(usize, CustomCommand)],
    keymap: &Keymap,
    warnings: &mut Vec<String>,
) -> Vec<CustomCommand> {
    let bound: BTreeSet<String> = keys::ACTIONS
        .iter()
        .flat_map(|(action, _, _, _)| keymap.bindings(action).iter().map(keys::label))
        .collect();
    let mut taken = BTreeSet::new();
    let mut kept = Vec::new();
    for (index, command) in commands {
        let name = format!("commands[{index}] ({})", command.description);
        let chord = match keys::parse(&command.key) {
            Ok(chord) => chord,
            Err(error) => {
                warnings.push(format!("{name}: {error}"));
                continue;
            }
        };
        let label = keys::label(&chord);
        let context = if command.context == "global" {
            "global"
        } else if let Some(id) = panel_id(&command.context) {
            id
        } else {
            warnings.push(format!(
                "{name}: unknown context {:?}; use global or a panel id",
                command.context
            ));
            continue;
        };
        if command
            .command
            .first()
            .is_none_or(|program| program.trim().is_empty())
        {
            warnings.push(format!("{name}: command needs a program"));
            continue;
        }
        if let Err(error) = placeholders(&command.command) {
            warnings.push(format!("{name}: {error}"));
            continue;
        }
        if bound.contains(&label) {
            warnings.push(format!(
                "{name}: {label} is a workbench key; rebind it under keys or pick another"
            ));
            continue;
        }
        if !taken.insert((context, label.clone())) {
            warnings.push(format!("{name}: {label} is already a command in {context}"));
            continue;
        }
        let mut command = command.clone();
        command.context = context.to_string();
        kept.push(command);
    }
    kept
}

/// The placeholder names an argument list uses, or why it is malformed.
pub fn placeholders(argv: &[String]) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    for arg in argv {
        for piece in split(arg)? {
            if let Piece::Name(name) = piece {
                if !PLACEHOLDERS.iter().any(|(known, _)| *known == name) {
                    return Err(format!("unknown placeholder {{{name}}}"));
                }
                names.insert(name);
            }
        }
    }
    Ok(names)
}

enum Piece {
    Text(String),
    Name(String),
}

fn split(arg: &str) -> Result<Vec<Piece>, String> {
    let mut pieces = Vec::new();
    let mut text = String::new();
    let mut chars = arg.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                text.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                text.push('}');
            }
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) if c.is_ascii_alphanumeric() || c == '_' => name.push(c),
                        _ => return Err(format!("unclosed or malformed placeholder in {arg:?}")),
                    }
                }
                if !text.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut text)));
                }
                pieces.push(Piece::Name(name));
            }
            '}' => {
                return Err(format!(
                    "stray }} in {arg:?}; write }}}} for a literal brace"
                ))
            }
            c => text.push(c),
        }
    }
    if !text.is_empty() {
        pieces.push(Piece::Text(text));
    }
    Ok(pieces)
}

/// The argument list with every placeholder replaced. A value is substituted as one argument
/// piece, never split or interpreted, so a selection cannot add arguments or reach a shell.
pub fn expand(argv: &[String], values: &BTreeMap<&str, String>) -> Result<Vec<String>, String> {
    argv.iter()
        .map(|arg| {
            let mut out = String::new();
            for piece in split(arg)? {
                match piece {
                    Piece::Text(text) => out.push_str(&text),
                    Piece::Name(name) => match values.get(name.as_str()) {
                        Some(value) if !value.is_empty() => out.push_str(value),
                        _ => return Err(format!("needs a selected {name}")),
                    },
                }
            }
            Ok(out)
        })
        .collect()
}

/// Where each part of the panel layout goes in one frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Areas {
    /// One rectangle per side panel, in settings order.
    pub side: Vec<Rect>,
    pub main: Rect,
    pub log: Option<Rect>,
    pub portrait: bool,
}

/// The panel layout of `body` (the frame minus the header and footer lines) with `focused`
/// the index of the focused side panel.
pub fn areas(body: Rect, layout: &LayoutConfig, panels: usize, focused: usize) -> Areas {
    let panels = panels.max(1);
    let focused = focused.min(panels - 1);
    let portrait = match layout.portrait {
        Portrait::Always => true,
        Portrait::Never => false,
        Portrait::Auto => body.width < layout.portrait_below,
    };
    let (side_area, main_area) = if portrait {
        // Side panels take at most half the height, three rows each when there is room,
        // and never so many that the main pane falls under MAIN_MIN rows.
        let wanted = (panels as u16)
            .saturating_mul(3)
            .min(body.height / 2)
            .min(body.height.saturating_sub(MAIN_MIN).max(body.height / 3));
        let [side, main] =
            Layout::vertical([Constraint::Length(wanted), Constraint::Min(1)]).areas(body);
        (side, main)
    } else {
        let width = (body.width as u32 * layout.side_width as u32 / 100).max(20) as u16;
        let width = width.min(body.width.saturating_sub(20).max(body.width / 2));
        let [side, main] =
            Layout::horizontal([Constraint::Length(width), Constraint::Min(1)]).areas(body);
        (side, main)
    };
    // The focused panel always keeps at least three rows (or the whole stack when it is
    // shorter); the others shrink to fit before it does.
    let others = panels as u16 - 1;
    let focus_min = side_area.height.min(3);
    let per_other = if others == 0 {
        0
    } else {
        ((side_area.height - focus_min) / others).min(3)
    };
    let constraints: Vec<Constraint> = (0..panels)
        .map(|index| {
            if index == focused {
                Constraint::Min(focus_min)
            } else if layout.expand_focused || per_other < 3 {
                Constraint::Length(per_other)
            } else {
                Constraint::Fill(1)
            }
        })
        .collect();
    let side = Layout::vertical(constraints).split(side_area).to_vec();
    // The log is dropped before the main pane would fall under the rows a section needs.
    let (main, log) = if layout.command_log && main_area.height >= layout.log_height + MAIN_MIN {
        let [main, log] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(layout.log_height)])
                .areas(main_area);
        (main, Some(log))
    } else {
        (main_area, None)
    };
    Areas {
        side,
        main,
        log,
        portrait,
    }
}

/// The layout and commands the workbench loaded, installed once at startup.
#[derive(Clone, Debug, Default)]
pub struct Installed {
    pub layout: LayoutConfig,
    pub commands: Vec<CustomCommand>,
}

static INSTALLED: OnceLock<Installed> = OnceLock::new();

pub fn install(installed: Installed) {
    let _ = INSTALLED.set(installed);
}

/// What the settings installed. Without a settings load (unit tests and the scriptable command
/// mode) it is the classic layout, so those keep drawing the one-section workbench.
pub fn installed() -> &'static Installed {
    static CLASSIC: OnceLock<Installed> = OnceLock::new();
    INSTALLED.get().unwrap_or_else(|| {
        CLASSIC.get_or_init(|| Installed {
            layout: LayoutConfig {
                style: Style::Classic,
                ..LayoutConfig::default()
            },
            commands: Vec::new(),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(key: &str, context: &str, argv: &[&str]) -> CustomCommand {
        CustomCommand {
            key: key.into(),
            context: context.into(),
            description: "test".into(),
            command: argv.iter().map(|s| s.to_string()).collect(),
            confirm: true,
            output: Output::Log,
        }
    }

    #[test]
    fn defaults_are_the_panel_layout_and_validate_cleanly() {
        let mut warnings = Vec::new();
        let layout = validated(&LayoutConfig::default(), &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(layout.style, Style::Tabs);
        assert_eq!(
            installed().layout.style,
            Style::Classic,
            "unloaded settings stay classic"
        );
        assert_eq!(layout.panels, DEFAULT_PANELS);
    }

    #[test]
    fn panels_resolve_aliases_and_report_unknown_and_repeated_names() {
        let config = LayoutConfig {
            panels: vec![
                "Roots".into(),
                "git".into(),
                "nope".into(),
                "intent".into(),
                "orbit".into(),
            ],
            side_width: 90,
            ..LayoutConfig::default()
        };
        let mut warnings = Vec::new();
        let layout = validated(&config, &mut warnings);
        assert_eq!(layout.panels, ["intent", "git", "repositories"]);
        assert_eq!(layout.side_width, 60);
        assert_eq!(warnings.len(), 3, "{warnings:?}");
    }

    #[test]
    fn landscape_panels_share_the_side_column_and_the_focused_one_grows() {
        let layout = LayoutConfig {
            style: Style::Panels,
            ..LayoutConfig::default()
        };
        let areas = areas(Rect::new(0, 0, 120, 40), &layout, 4, 1);
        assert!(!areas.portrait);
        assert_eq!(areas.side.len(), 4);
        assert_eq!(areas.side[0].width, 39);
        assert_eq!(areas.side[0].height, 3);
        assert_eq!(areas.side[1].height, 40 - 9);
        let log = areas.log.expect("room for the log");
        assert_eq!(log.height, 6);
        assert_eq!(areas.main.x, 39);
        assert_eq!(areas.main.height + log.height, 40);
    }

    #[test]
    fn narrow_terminals_stack_the_main_pane_under_the_panels() {
        let layout = LayoutConfig {
            command_log: false,
            ..LayoutConfig::default()
        };
        for focused in 0..6 {
            let areas = areas(Rect::new(0, 0, 80, 30), &layout, 6, focused);
            assert!(areas.portrait);
            assert!(
                areas.side[focused].height >= 3,
                "{focused}: {:?}",
                areas.side
            );
            let bottom = areas.side.last().unwrap();
            assert_eq!(bottom.y + bottom.height, areas.main.y);
        }
        let areas = areas(Rect::new(0, 0, 80, 30), &layout, 6, 0);
        assert_eq!(areas.main.width, 80);
        assert!(areas.log.is_none());
    }

    #[test]
    fn a_short_main_pane_drops_the_log_rather_than_hiding_the_selection() {
        let areas = areas(Rect::new(0, 0, 120, 10), &LayoutConfig::default(), 2, 0);
        assert!(areas.log.is_none());
        assert_eq!(areas.main.height, 10);
    }

    #[test]
    fn placeholders_expand_into_single_arguments_and_refuse_missing_values() {
        let argv: Vec<String> = [
            "lu",
            "tickets",
            "show-issue",
            "{ticket}",
            "--note={{x}} {ticket}",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let mut values = BTreeMap::new();
        values.insert("ticket", "demo-1; rm -rf /".to_string());
        let out = expand(&argv, &values).unwrap();
        assert_eq!(out[3], "demo-1; rm -rf /");
        assert_eq!(out[4], "--note={x} demo-1; rm -rf /");
        assert_eq!(out.len(), 5);
        assert_eq!(
            expand(&["{repo}".to_string()], &values).unwrap_err(),
            "needs a selected repo"
        );
    }

    #[test]
    fn a_crowded_stack_never_hides_the_focused_panel() {
        let layout = LayoutConfig::default();
        for (height, focused) in [(12, 5), (9, 2), (4, 0), (2, 3)] {
            let areas = areas(Rect::new(0, 0, 120, height), &layout, 6, focused);
            assert!(
                areas.side[focused].height >= height.min(3),
                "{height}: {:?}",
                areas.side
            );
        }
    }

    #[test]
    fn one_malformed_command_or_layout_is_skipped_and_the_rest_load() {
        let (keymap, _) = Keymap::build(&BTreeMap::new());
        let values: Vec<serde_json::Value> = serde_json::from_str(
            r#"[{"key": "ctrl+t", "description": "no command"},
                {"key": "ctrl+t", "description": "bad output", "command": ["echo"], "output": "loud"},
                {"key": "ctrl+t", "description": "fine", "command": ["echo", "{ticket}"]}]"#,
        )
        .unwrap();
        let mut warnings = Vec::new();
        let kept = commands_from_values(&values, &keymap, &mut warnings);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].description, "fine");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        let mut warnings = Vec::new();
        let layout = from_value(&serde_json::json!({"style": "fancy"}), &mut warnings);
        assert_eq!(layout, LayoutConfig::default());
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn commands_with_bad_keys_contexts_programs_or_placeholders_are_skipped() {
        let (keymap, _) = Keymap::build(&BTreeMap::new());
        let commands = vec![
            command("ctrl+t", "tickets", &["lu", "tickets", "claim", "{ticket}"]),
            command("ctrl+t", "roots", &["lu", "intent", "queue"]),
            command("ctrl+t", "tickets", &["echo"]),
            command("q", "global", &["echo"]),
            command("ctrl+y", "nowhere", &["echo"]),
            command("ctrl+y", "global", &[]),
            command("ctrl+y", "global", &["echo", "{nope}"]),
            command("ctrl+y", "global", &["echo", "{ticket"]),
            command("not a key", "global", &["echo"]),
        ];
        let mut warnings = Vec::new();
        let kept = validated_commands(&commands, &keymap, &mut warnings);
        assert_eq!(kept.len(), 2, "{warnings:?}");
        assert_eq!(kept[1].context, "intent");
        assert_eq!(warnings.len(), 7, "{warnings:?}");
    }
}
