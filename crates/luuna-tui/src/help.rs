//! The command-line help: an overview grouped by what the developer is doing, a page per command
//! (arguments, flags, the cataloged route and an example), and the complete reference. Everything
//! is read from the command table and the catalog, so a new command is documented by its own
//! descriptions; the groups below only decide where it is listed (an unlisted command lands in
//! "Other commands", never nowhere). Presentation only: nothing here decides what is allowed.
use crate::commands::{self, Command};
use crate::js::{self, J};
use crate::map::{self, Group, Target};
use crate::text::{visible_width, wrap};

pub const DEFAULT_NAME: &str = "luuna-tui";

/// The sections of commands that are not in a group of the command map (crate::map), in
/// workflow order. The map's groups follow them in `lu --help`. Each command is listed once;
/// a command neither here nor in the map lands in "Other commands", never nowhere.
pub const HELP_GROUPS: [(&str, &str, &[&str]); 5] = [
    (
        "Start here",
        "Is the runtime up, and what needs attention?",
        &["init", "health", "home", "board", "doctor"],
    ),
    (
        "Projects",
        "Register repositories, confirm their manifest and record a baseline.",
        &[
            "projects",
            "project",
            "register",
            "discover",
            "confirm",
            "baseline",
            "baselines",
            "rebind",
            "remove-project",
            "components",
            "enable-components",
            "store-mode",
            "set-store-mode",
            "migrate",
            "repo-config",
            "trust-repo-config",
            "project-events",
            "propose-scaffold",
            "scaffold",
            "export",
            "import",
        ],
    ),
    (
        "Publication",
        "Push the reviewed commits and open pull requests; merging stays yours.",
        &[
            "publish",
            "publication",
            "reconcile-publication",
            "publication-repair",
        ],
    ),
    (
        "Intent (Roots)",
        "Accepted intent is decided by a person. intent <verb> and intent-<verb> are the same command.",
        &["intent-show", "intent-init", "intent-proposals", "intent-questions", "intent-sprouts", "intent-accept", "intent-reject", "intent-reject-sprout"],
    ),
    (
        "Runtime",
        "Isolated sessions and the service itself.",
        &["start-session", "shutdown"],
    ),
];

/// How a runtime verb's arguments read in a group: a leading project is optional, because it
/// defaults to the project of the current folder.
fn grouped_positional(command: &Command) -> String {
    command
        .args
        .iter()
        .enumerate()
        .map(|(i, a)| {
            if i == 0 && a.name == "project" {
                "[project]".to_string()
            } else if command.name == "render-prompt" && a.name == "version" {
                // `prompts render` renders the latest version when none is given.
                "[version]".to_string()
            } else {
                format!("<{}>", a.name)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Each verb of a group as (`<group> <verb> <args>`, one line on what it does).
pub fn group_rows(group: &Group) -> Vec<(String, String)> {
    group
        .verbs
        .iter()
        .filter_map(|verb| match verb.target {
            Target::Runtime(flat) => help_command(flat).map(|command| {
                let args = grouped_positional(command);
                (
                    format!(
                        "{} {}{}{args}",
                        group.word,
                        verb.word,
                        if args.is_empty() { "" } else { " " }
                    ),
                    title_of(command),
                )
            }),
            Target::Component { .. } => Some((
                format!("{} {}{}", group.word, verb.word, verb.args),
                verb.summary.to_string(),
            )),
        })
        .collect()
}

/// A group's page (`lu tickets`, `lu help tickets`): every verb and what it runs. Needs no runtime.
pub fn group_page(word: &str, options: &Options) -> Option<String> {
    let group = map::group(word)?;
    let width = width_of(options);
    let program = options.name.as_str();
    let rows = group_rows(group);
    let column = 4
        + program.len()
        + 1
        + rows
            .iter()
            .map(|(l, _)| visible_width(l))
            .max()
            .unwrap_or(0);
    let column = column.min(44);
    let mut out = heading(options, &group.title.to_uppercase(), group.blurb, width);
    out.push(String::new());
    for (left, right) in rows {
        out.extend(hanging(
            &format!("  {}", style(options, &format!("{program} {left}"), "name")),
            &right,
            width,
            column,
        ));
    }
    out.push(String::new());
    let mut notes = vec![format!(
        "{program} {} <verb> --help shows one verb's page. Runtime verbs take --json; the others take it where their page lists it.",
        group.word
    )];
    if group
        .verbs
        .iter()
        .any(|v| matches!(v.target, Target::Runtime(_)))
        && group
            .verbs
            .iter()
            .any(|v| matches!(v.target, Target::Component { .. }))
    {
        notes.push("Runtime verbs go through the runtime with its approvals and records; the others run on the current folder's .luuna/ store and need no runtime.".into());
    }
    if group.verbs.iter().any(|v| {
        matches!(v.target, Target::Runtime(flat) if help_command(flat).is_some_and(|c| c.args.first().is_some_and(|a| a.name == "project")))
    }) {
        notes.push("[project] defaults to the project of the current folder.".into());
    }
    if !group.note.is_empty() {
        notes.push(group.note.to_string());
    }
    for note in notes {
        out.extend(
            wrap(&note, width)
                .into_iter()
                .map(|row| style(options, &row, "dim")),
        );
    }
    out.push(String::new());
    Some(out.join("\n"))
}

/// The local intent group page; it needs no runtime or token.
pub fn intent_group(options: &Options) -> String {
    let (title, blurb, names) = HELP_GROUPS
        .iter()
        .find(|(title, _, _)| *title == "Intent (Roots)")
        .expect("intent help group");
    let lines = names
        .iter()
        .filter_map(|name| help_command(name))
        .map(|command| format!("  {} {}", options.name, commands::usage(command)))
        .collect::<Vec<_>>();
    format!("{title}\n{blurb}\n\n{}\n", lines.join("\n"))
}

fn context_arg(name: &str) -> Option<&'static str> {
    Some(match name {
        "project" => "project id (see projects)",
        "ticket" => "ticket id (see tickets list)",
        "plan" => "plan id (see plan list <ticket>)",
        "run" => "run id (see run list)",
        _ => return None,
    })
}

#[derive(Clone, Debug)]
pub struct Options {
    pub name: String,
    pub colour: bool,
    pub width: Option<usize>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            name: DEFAULT_NAME.into(),
            colour: false,
            width: None,
        }
    }
}

fn style(options: &Options, text: &str, kind: &str) -> String {
    let code = match kind {
        "heading" => "1",
        "name" => "36",
        "dim" => "2",
        "accent" => "33",
        _ => "",
    };
    if options.colour && !code.is_empty() {
        format!("\u{1b}[{code}m{text}\u{1b}[0m")
    } else {
        text.to_string()
    }
}

/// The commands the help lists, in the original map's order: actions, projections, the guide.
pub fn help_commands() -> Vec<&'static Command> {
    let table = commands::table();
    table
        .commands
        .iter()
        .chain(table.projections.iter())
        .chain(table.guides.iter())
        .collect()
}

pub fn help_command(name: &str) -> Option<&'static Command> {
    help_commands().into_iter().find(|c| c.name == name)
}

fn title_of(command: &Command) -> String {
    let entry = commands::capability(&command.id);
    if let Some(title) = entry.get("title").as_str() {
        return title.to_string();
    }
    if let Some(title) = &command.title {
        return title.clone();
    }
    format!("{}: reads {}", command.action, command.projects.join(", "))
}

/// The sections with every command placed, in `lu --help` order: Start here and Projects, the
/// command map's groups (their runtime commands), then Intent and Runtime. Commands no section
/// names are collected last.
pub fn grouped_commands() -> Vec<(String, String, Vec<&'static Command>)> {
    let plain = |(title, blurb, names): &(&str, &str, &[&str])| {
        (
            title.to_string(),
            blurb.to_string(),
            names
                .iter()
                .filter_map(|n| help_command(n))
                .collect::<Vec<_>>(),
        )
    };
    let mut groups: Vec<(String, String, Vec<&'static Command>)> =
        HELP_GROUPS[..2].iter().map(plain).collect();
    for group in map::GROUPS {
        groups.push((
            group.title.to_string(),
            group.blurb.to_string(),
            group
                .verbs
                .iter()
                .filter_map(|v| match v.target {
                    Target::Runtime(flat) => help_command(flat),
                    Target::Component { .. } => None,
                })
                .collect(),
        ));
    }
    groups.extend(HELP_GROUPS[2..].iter().map(plain));
    let placed: std::collections::HashSet<String> = groups
        .iter()
        .flat_map(|(_, _, commands)| commands.iter().map(|c| c.name.clone()))
        .collect();
    let rest: Vec<_> = help_commands()
        .into_iter()
        .filter(|c| !placed.contains(&c.name))
        .collect();
    if !rest.is_empty() {
        groups.push(("Other commands".into(), String::new(), rest));
    }
    groups
}

/// The overview's sections as rows: plain commands by name, a map group by `<group> <verb>`.
/// A titled section of rows: (title, blurb, rows of (left, right)).
type Section = (String, String, Vec<(String, String)>);

fn overview_sections() -> Vec<Section> {
    grouped_commands()
        .into_iter()
        .map(
            |(title, blurb, commands)| match map::GROUPS.iter().find(|g| g.title == title) {
                Some(group) => (title, blurb, group_rows(group)),
                None => {
                    let rows = commands
                        .into_iter()
                        .map(|c| {
                            let args = positional(c);
                            (
                                if args.is_empty() {
                                    c.name.clone()
                                } else {
                                    format!("{} {args}", c.name)
                                },
                                title_of(c),
                            )
                        })
                        .collect();
                    (title, blurb, rows)
                }
            },
        )
        .collect()
}

/// `text` wrapped to `width` with every row after the first indented by `indent` columns.
fn hanging(prefix: &str, text: &str, width: usize, indent: usize) -> Vec<String> {
    let room = 20.max(width as isize - indent as isize) as usize;
    let rows = wrap(text, room);
    if visible_width(prefix) >= indent && !prefix.trim().is_empty() {
        let mut out = vec![prefix.to_string()];
        out.extend(
            rows.into_iter()
                .map(|row| format!("{}{row}", " ".repeat(indent))),
        );
        return out;
    }
    let first = format!("{prefix}{}", " ".repeat(indent - visible_width(prefix)));
    rows.into_iter()
        .enumerate()
        .map(|(index, row)| {
            if index == 0 {
                format!("{first}{row}")
            } else {
                format!("{}{row}", " ".repeat(indent))
            }
        })
        .collect()
}

/// `text` indented two columns, its continuation rows four.
fn indented(text: &str, width: usize) -> Vec<String> {
    wrap(text, width.saturating_sub(4))
        .into_iter()
        .enumerate()
        .map(|(index, row)| format!("{}{row}", if index > 0 { "    " } else { "  " }))
        .collect()
}

/// A section heading with its blurb beside it when both fit, else the blurb wrapped below it.
fn heading(options: &Options, title: &str, blurb: &str, width: usize) -> Vec<String> {
    if blurb.is_empty() {
        return vec![style(options, title, "heading")];
    }
    if js::len16(title) + 2 + visible_width(blurb) <= width {
        return vec![format!(
            "{}  {}",
            style(options, title, "heading"),
            style(options, blurb, "dim")
        )];
    }
    let mut out = vec![style(options, title, "heading")];
    out.extend(
        wrap(blurb, width.saturating_sub(2))
            .into_iter()
            .map(|row| format!("  {}", style(options, &row, "dim"))),
    );
    out
}

fn positional(command: &Command) -> String {
    command
        .args
        .iter()
        .map(|a| format!("<{}>", a.name))
        .collect::<Vec<_>>()
        .join(" ")
}

fn quote(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./\\-".contains(c));
    if plain {
        value.to_string()
    } else {
        format!("\"{}\"", value.replace('"', "\\\""))
    }
}

/// `String(value).replace(/sha256:[a-f0-9]{64}/g, "sha256:<hash>")`
fn shown_value(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(at) = rest.find("sha256:") {
        let after = &rest[at + 7..];
        let hex = after
            .bytes()
            .take(64)
            .take_while(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
            .count();
        if hex == 64 {
            out.push_str(&rest[..at]);
            out.push_str("sha256:<hash>");
            rest = &after[64..];
        } else {
            out.push_str(&rest[..at + 7]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// A runnable-looking example from the command's parity example.
pub fn example_line(command: &Command, name: &str) -> String {
    let mut parts = vec![name.to_string(), command.name.clone()];
    parts.extend(
        command
            .example
            .get("args")
            .items()
            .iter()
            .map(|v| quote(&shown_value(&v.js()))),
    );
    if let Some(flags) = command.example.get("flags").as_obj() {
        for (flag, value) in flags {
            if flag == "key" {
                continue;
            }
            let items: Vec<J> = match value {
                J::Arr(items) => items.clone(),
                other => vec![other.clone()],
            };
            for item in items {
                if item == J::Bool(true) {
                    parts.push(format!("--{flag}"));
                } else {
                    parts.push(format!("--{flag} {}", quote(&shown_value(&item.js()))));
                }
            }
        }
    }
    parts.join(" ")
}

fn width_of(options: &Options) -> usize {
    options.width.unwrap_or(100).clamp(0, 110).max(48)
}

/// The overview printed by `help`, `-h` and `--help`.
pub fn overview(options: &Options) -> String {
    let name = options.name.as_str();
    let width = width_of(options);
    let s = |text: &str, kind: &str| style(options, text, kind);
    let mut out: Vec<String> = Vec::new();
    out.push(format!(
        "{} {}",
        s("Luuna", "heading"),
        s("— terminal client for the Luuna runtime", "dim")
    ));
    out.push(String::new());
    out.push(s("USAGE", "heading"));
    for (left, right) in [
        (
            name.to_string(),
            "open the interactive workbench (keyboard driven)",
        ),
        (
            format!("{name} <command> [args] [flags]"),
            "run one action against the runtime",
        ),
        (
            format!("{name} <command> --help"),
            "arguments, flags and an example for one command",
        ),
        (
            format!("{name} help --all"),
            "the complete reference, every flag included",
        ),
        (
            format!("{name} <group> <verb> [args]"),
            "tickets, memory, prompts, repos, plan and run (below)",
        ),
    ] {
        out.extend(hanging(
            &format!("  {}", s(&left, "name")),
            right,
            width,
            38,
        ));
    }
    let sections = overview_sections();
    let widest = sections
        .iter()
        .flat_map(|(_, _, rows)| rows.iter().map(|(left, _)| visible_width(left)))
        .max()
        .unwrap_or(0);
    let column = 36.min(4 + widest);
    for (title, blurb, rows) in &sections {
        out.push(String::new());
        out.extend(heading(options, &title.to_uppercase(), blurb, width));
        for (left, right) in rows {
            out.extend(hanging(
                &format!("  {}", s(left, "name")),
                right,
                width,
                column,
            ));
        }
    }
    out.push(String::new());
    out.extend(hanging(
        "",
        &format!("Runtime verbs go through the runtime; the other verbs of tickets, memory and prompts run on the current folder's .luuna/ store with no runtime. A leading [project] defaults to the project whose checkout holds the current folder. {name} help <group> explains a group. The components' own upgrade, completions and migrate-from-beads commands stay under {name} missions|atlas|beacon."),
        width,
        2,
    ));
    out.push(String::new());
    out.push(s("FLAGS", "heading"));
    out.extend(hanging(
        &format!("  {}", s("--json", "name")),
        "machine-readable output: the runtime's record unchanged, or the store's JSON",
        width,
        column,
    ));
    out.extend(hanging(
        &format!("  {}", s("-h, --help", "name")),
        "show help; after a command, that command's help",
        width,
        column,
    ));
    out.push(String::new());
    out.push(s("ENVIRONMENT", "heading"));
    out.extend(hanging(
        &format!("  {}", s("LUUNA_URL", "name")),
        "runtime address, loopback only (default http://127.0.0.1:4242)",
        width,
        column,
    ));
    out.extend(hanging(
        &format!("  {}", s("LUUNA_API_TOKEN", "name")),
        "service token; minted and saved on first launch, never echoed, prompted hidden only for a runtime started by hand",
        width,
        column,
    ));
    out.extend(hanging(
        &format!("  {}", s("NO_COLOR", "name")),
        "set to print without colour",
        width,
        column,
    ));
    out.push(String::new());
    out.extend(wrap(&format!("Every command is one action of schemas/capability-catalog.json ({name} catalog prints it)."), width).into_iter().map(|row| s(&row, "dim")));
    out.push(String::new());
    out.join("\n")
}

/// The page of one command: what it does, its arguments and flags, the route it calls and an example.
pub fn command_help(command: &Command, options: &Options) -> String {
    let name = options.name.as_str();
    let width = width_of(options);
    let s = |text: &str, kind: &str| style(options, text, kind);
    let entry = commands::capability(&command.id);
    let mut out: Vec<String> = Vec::new();
    let args = positional(command);
    let head = format!(
        "{args}{}",
        if command.flags.is_empty() {
            ""
        } else {
            " [flags]"
        }
    );
    out.extend(
        hanging(
            &s(&format!("{name} {}", command.name), "name"),
            head.trim(),
            width,
            visible_width(&format!("{name} {} ", command.name)),
        )
        .into_iter()
        .map(|row| row.trim_end().to_string()),
    );
    out.push(String::new());
    out.extend(hanging("  ", &title_of(command), width, 2));
    if let Some(detail) = &command.detail {
        out.push(String::new());
        out.extend(hanging("  ", detail, width, 2));
    }
    if let Some(confirm) = &command.confirm {
        out.extend(hanging(
            "  ",
            &s(&format!("Asks first: {confirm}"), "accent"),
            width,
            2,
        ));
    }
    if !command.args.is_empty() {
        out.push(String::new());
        out.push(s("ARGUMENTS", "heading"));
        let column = 30.min(
            4 + command
                .args
                .iter()
                .map(|a| js::len16(&a.name) + 2)
                .max()
                .unwrap_or(0),
        );
        for arg in &command.args {
            let description = arg
                .description
                .clone()
                .or_else(|| context_arg(&arg.name).map(str::to_string))
                .unwrap_or_else(|| arg.name.clone());
            out.extend(hanging(
                &format!("  <{}>", arg.name),
                &description,
                width,
                column,
            ));
        }
    }
    out.push(String::new());
    out.push(s("FLAGS", "heading"));
    let mut labels: Vec<(String, String, bool)> = command
        .flags
        .iter()
        .map(|(flag, definition)| {
            (
                if definition.boolean {
                    format!("--{flag}")
                } else {
                    format!("--{flag} <value>")
                },
                definition.description.clone().unwrap_or_default(),
                definition.repeat,
            )
        })
        .collect();
    let has_uses = command.raw.has("uses");
    if !has_uses {
        labels.push((
            "--json".into(),
            "print the runtime's record unchanged".into(),
            false,
        ));
    }
    let column = 30.min(
        4 + labels
            .iter()
            .map(|(label, _, _)| js::len16(label))
            .max()
            .unwrap_or(0),
    );
    for (label, description, repeat) in &labels {
        let suffix = if *repeat && !description.contains("repeatable") {
            " (repeatable)"
        } else {
            ""
        };
        out.extend(hanging(
            &format!("  {}", s(label, "name")),
            &format!("{description}{suffix}"),
            width,
            column,
        ));
    }
    if entry.is_obj() {
        out.push(String::new());
        out.push(s("RUNTIME", "heading"));
        out.extend(indented(
            &format!(
                "{} {}  {}",
                entry.get("method").js(),
                entry.get("route").js(),
                s(&format!("· catalog {}", entry.get("id").js()), "dim")
            ),
            width,
        ));
    } else if command.raw.has("projects") || has_uses {
        out.push(String::new());
        out.push(s(
            if has_uses {
                "RUNS THESE ACTIONS"
            } else {
                "READS"
            },
            "heading",
        ));
        let list = if has_uses {
            &command.uses
        } else {
            &command.projects
        };
        out.extend(indented(&list.join(", "), width));
    }
    out.push(String::new());
    out.push(s("EXAMPLE", "heading"));
    out.extend(indented(&example_line(command, name), width));
    out.push(String::new());
    out.join("\n")
}

/// Every command page, grouped as in the overview.
pub fn reference(options: &Options) -> String {
    let mut parts = vec![overview(options)];
    for (title, _, commands) in grouped_commands() {
        parts.push(format!(
            "{}\n",
            style(options, &format!("━━ {title} "), "heading")
        ));
        for command in commands {
            parts.push(command_help(command, options));
        }
    }
    parts.join("\n")
}

/// The closest command names to a mistyped one (edit distance at most 2, or a shared prefix).
pub fn suggestions(word: &str) -> Vec<String> {
    let distance = |a: &[u16], b: &[u16]| {
        let mut row: Vec<usize> = (0..=b.len()).collect();
        for i in 1..=a.len() {
            let mut previous = row[0];
            row[0] = i;
            for j in 1..=b.len() {
                let kept = row[j];
                row[j] = (row[j] + 1)
                    .min(row[j - 1] + 1)
                    .min(previous + usize::from(a[i - 1] != b[j - 1]));
                previous = kept;
            }
        }
        row[b.len()] as isize
    };
    let word16: Vec<u16> = word.encode_utf16().collect();
    let mut scored: Vec<(isize, String)> = help_commands()
        .into_iter()
        .map(|c| {
            let candidate16: Vec<u16> = c.name.encode_utf16().collect();
            let bonus = if c.name.starts_with(word) || word.starts_with(c.name.as_str()) {
                2
            } else {
                0
            };
            (distance(&word16, &candidate16) - bonus, c.name.clone())
        })
        .filter(|(score, _)| *score <= 2)
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().take(3).map(|(_, name)| name).collect()
}

/// `<group> <verb> [project] <args…> [flags]`: a runtime verb's usage as its group spells it.
pub fn grouped_usage(group: &Group, verb: &map::Verb, command: &Command) -> String {
    let flat = commands::usage(command);
    let rest = flat.strip_prefix(command.name.as_str()).unwrap_or(&flat);
    let rest = if command.args.first().is_some_and(|a| a.name == "project") {
        rest.replacen("<project>", "[project]", 1)
    } else {
        rest.to_string()
    };
    // The grouped `prompts render` renders the latest version when none is given.
    let rest = if command.name == "render-prompt" {
        rest.replacen("<version>", "[version]", 1)
    } else {
        rest
    };
    format!("{} {}{rest}", group.word, verb.word)
}

/// A runtime verb's page as its group spells it: the command's own page with its usage line and
/// example naming `<program> <group> <verb>`, and a leading project shown as optional.
pub fn grouped_command_help(
    group: &Group,
    verb: &map::Verb,
    command: &Command,
    options: &Options,
) -> String {
    let page = command_help(command, options);
    let flat = format!("{} {}", options.name, command.name);
    let lu = format!("{} {} {}", options.name, group.word, verb.word);
    let project = command.args.first().is_some_and(|a| a.name == "project");
    let mut out: Vec<String> = Vec::new();
    for (index, line) in page.lines().enumerate() {
        let mut line = line.to_string();
        // The usage line is first (possibly coloured); the example is indented two columns.
        for prefix in [flat.clone(), format!("  {flat}")] {
            let plain = crate::text::strip_ansi(&line);
            if plain.starts_with(&format!("{prefix} ")) || plain == prefix {
                line = line.replacen(&flat, &lu, 1);
                if index == 0 && project {
                    line = line.replacen("<project>", "[project]", 1);
                }
                if index == 0 && command.name == "render-prompt" {
                    line = line.replacen("<version>", "[version]", 1);
                }
                break;
            }
        }
        out.push(line);
    }
    let mut text = out.join("\n");
    if page.ends_with('\n') {
        text.push('\n');
    }
    if command.name == "render-prompt" {
        text = text.replacen(
            "<version>  prompt version",
            "[version]  prompt version; the latest when left out",
            1,
        );
    }
    if project {
        text = text.replacen(
            "project id (see projects)",
            "project id; defaults to the project of the current folder",
            1,
        );
    }
    text
}
