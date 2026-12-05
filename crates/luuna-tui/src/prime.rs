//! `prime`: a guided setup of one project with the Luuna suite. It walks the developer through the
//! cataloged actions the commands run (registration, discovery, manifest confirmation, an optional
//! exploration whose proposals the developer accepts or rejects one by one, baseline, component
//! activation, a first memory and ticket) and the components' own agent onboarding
//! (repo-local stores, CLAUDE.md/AGENTS.md instructions, optional Claude Code hooks, and the context
//! each component primes an agent with), one step at a time, with defaults from the current Git
//! checkout. It is a guide, not a product action: every runtime step is a cataloged command run
//! through `commands::run` (so the bodies are the commands' bodies), every decision and refusal is
//! the runtime's, and anything skipped stays available as its plain command. The workbench's guide
//! mode (crate::guide, views::guide) shows the frames this sends.
use crate::builders::js_trim;
use crate::client::{is_terminal, Client, Signal};
use crate::commands::{by_id, fs_failure, FlagValue, Fut, Input, Io};
use crate::components::{instructions_file, Runner};
use crate::failures::{baseline_step, explain_failure, Failure};
use crate::js::{self, J};
use crate::text::{truncate, wrap};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

mod explore;

pub const STEPS: [&str; 9] = [
    "Runtime",
    "Project",
    "Discovery",
    "Manifest",
    "Explore",
    "Baseline",
    "Suite",
    "Agents",
    "Ticket",
];
const POLL_MS: u64 = 1000;

/// The arguments a component run takes, per component.
type ArgsFor = Box<dyn Fn(&crate::components::Component) -> Vec<String> + Send + Sync>;
/// The guide face's width: the workbench wraps its own rows; this only bounds long lines.
const WIDTH: usize = 160;

/// The marker styles the workbench turns into spans: U+E000 style U+E001 text U+E002.
pub mod style {
    fn mark(style: &str, text: &str) -> String {
        format!("\u{E000}{style}\u{E001}{}\u{E002}", super::unmarked(text))
    }
    pub fn bold(text: &str) -> String {
        mark("bold", text)
    }
    pub fn dim(text: &str) -> String {
        mark("dim", text)
    }
    pub fn cyan(text: &str) -> String {
        mark("cyan", text)
    }
    pub fn green(text: &str) -> String {
        mark("green", text)
    }
    pub fn red(text: &str) -> String {
        mark("red", text)
    }
    pub fn yellow(text: &str) -> String {
        mark("yellow", text)
    }
    pub fn magenta(text: &str) -> String {
        mark("magenta", text)
    }
}
use style as s;

/// Text with any marker characters removed, so text the guide did not style cannot style itself.
pub fn unmarked(text: &str) -> String {
    text.chars()
        .filter(|c| !('\u{E000}'..='\u{E002}').contains(c))
        .collect()
}

/// The workbench side of the guide: frames out, answers back (crate::bridge implements it).
pub trait GuideUi: Send + Sync {
    /// One `guide` frame.
    fn send(&self, frame: Value);
    /// A question frame; resolves with the developer's answer (text, index, marks or "saved").
    fn ask(&self, kind: &'static str, frame: Value) -> Fut<'_, Result<Value, Failure>>;
}

/// Presentation calls over the frames, worded as the original guide's bridge face.
struct Face<'a> {
    ui: &'a dyn GuideUi,
}

impl Face<'_> {
    fn print(&self, text: &str) {
        self.ui.send(json!({"ui": "line", "text": text}));
    }
    fn banner(&self) {
        self.ui.send(json!({"ui": "banner"}));
    }
    fn step(&self, index: usize, states: &[&str], blurb: &str) {
        self.ui.send(json!({"ui": "step", "index": index, "steps": STEPS, "states": states, "blurb": unmarked(blurb)}));
    }
    fn spin(&self, text: &str) {
        self.ui.send(json!({"ui": "spin", "text": unmarked(text)}));
    }
    fn spin_update(&self, text: &str) {
        self.spin(text);
    }
    fn spin_stop(&self, line: Option<&str>) {
        self.ui.send(json!({"ui": "spin_stop"}));
        if let Some(line) = line {
            self.print(line);
        }
    }
    fn panel(&self, title: &str, text: &str) {
        self.ui.send(json!({"ui": "panel", "title": unmarked(title), "text": js::slice16(&unmarked(text), 0, Some(48 * 1024))}));
    }
    async fn ask(
        &self,
        label: &str,
        initial: &str,
        optional: bool,
        validate: &(dyn Fn(&str) -> Option<String> + Sync),
    ) -> Result<String, Failure> {
        loop {
            let answer = self
                .ui
                .ask(
                    "text",
                    json!({"ui": "ask", "label": label, "initial": initial, "optional": optional}),
                )
                .await?;
            let answer = match js_trim(
                &answer
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| answer.to_string()),
            ) {
                a if a.is_empty() => initial.to_string(),
                a => a,
            };
            match validate(&answer) {
                None => {
                    self.echo_text(label, &answer);
                    return Ok(answer);
                }
                Some(problem) => self.print(&format!("    {} {problem}", s::red("✖"))),
            }
        }
    }
    /// The line a typed answer leaves in the log.
    fn echo_text(&self, label: &str, answer: &str) {
        let shown = if unmarked(answer).is_empty() {
            s::dim("(none)")
        } else {
            unmarked(answer)
        };
        self.print(&format!(
            "  {} {label} {} {shown}",
            s::cyan("?"),
            s::dim("›")
        ));
    }
    /// The line a choice leaves in the log.
    fn echo_choice(&self, label: &str, chosen: &str) {
        self.print(&format!(
            "  {} {label} {} {chosen}",
            s::green("✔"),
            s::dim("·")
        ));
    }
    /// The line a checklist leaves in the log.
    fn echo_marks(&self, label: &str, options: &[(String, String, bool)], marks: &[bool]) {
        let chosen: Vec<&str> = options
            .iter()
            .zip(marks)
            .filter(|(_, m)| **m)
            .map(|((l, _, _), _)| l.as_str())
            .collect();
        self.echo_choice(
            label,
            &if chosen.is_empty() {
                "none".to_string()
            } else {
                chosen.join(", ")
            },
        );
    }
    async fn choose<T: Clone>(
        &self,
        label: &str,
        options: &[(String, String, T)],
        initial: usize,
    ) -> Result<T, Failure> {
        let frame = json!({"ui": "choose", "label": label, "initial": initial, "options": options.iter().map(|(l, h, _)| json!({"label": unmarked(l), "hint": unmarked(h)})).collect::<Vec<_>>()});
        let index = self.ui.ask("choice", frame).await?.as_u64().unwrap_or(0) as usize;
        let chosen = options.get(index).unwrap_or(&options[0]);
        self.echo_choice(label, &chosen.0);
        Ok(chosen.2.clone())
    }
    async fn checklist(
        &self,
        label: &str,
        options: &[(String, String, bool)],
    ) -> Result<Vec<bool>, Failure> {
        let frame = json!({"ui": "checklist", "label": label, "options": options.iter().map(|(l, h, c)| json!({"label": unmarked(l), "hint": unmarked(h), "checked": c})).collect::<Vec<_>>()});
        let marks = self.ui.ask("checklist", frame).await?;
        let marks: Vec<bool> = (0..options.len())
            .map(|i| marks.get(i).and_then(Value::as_bool).unwrap_or(false))
            .collect();
        self.echo_marks(label, options, &marks);
        Ok(marks)
    }
    async fn edit(&self, path: &str) -> Result<bool, Failure> {
        Ok(self
            .ui
            .ask("edit", json!({"ui": "edit", "path": path}))
            .await?
            .as_str()
            == Some("saved"))
    }
    fn finish(
        &self,
        title: String,
        summary: &str,
        next: Vec<(String, String)>,
        states: &[&str],
        project: &str,
    ) {
        self.ui.send(json!({"ui": "finish", "title": title, "summary": unmarked(summary), "next": next.iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>(), "steps": STEPS, "states": states, "project": project}));
    }
}

/// The guide's io for the commands it runs: files only, no prompts.
struct GuideIo {
    signal: Signal,
}

impl Io for GuideIo {
    fn signal(&self) -> Signal {
        self.signal.clone()
    }
    fn interactive(&self) -> bool {
        false
    }
    fn read_file(&self, path: &str) -> Result<String, Failure> {
        std::fs::read(path)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .map_err(|e| fs_failure(&e, path, false))
    }
    fn write_file(&self, path: &str, text: &str) -> Result<(), Failure> {
        std::fs::write(path, text).map_err(|e| fs_failure(&e, path, true))
    }
    fn read_stdin(&self) -> Fut<'_, Result<String, Failure>> {
        Box::pin(async { Err(Failure::Usage("The guide reads no standard input.".into())) })
    }
    fn prompt(&self, _question: String) -> Fut<'_, Result<String, Failure>> {
        Box::pin(async { Ok(String::new()) })
    }
    fn confirm(&self, _question: String) -> Fut<'_, Result<bool, Failure>> {
        Box::pin(async { Ok(true) })
    }
    fn show(&self, _text: &str) -> Result<(), Failure> {
        Ok(())
    }
    fn note(&self, _text: &str) {}
    fn emit(&self, _event: &J) {}
}

/// The Git root of `cwd`, or None outside a checkout.
pub fn git_root(cwd: &Path) -> Option<PathBuf> {
    let mut command = std::process::Command::new("git");
    command
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x08000000);
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(resolve(cwd, String::from_utf8_lossy(&output.stdout).trim()))
}

/// `path.isAbsolute` for the platform.
pub fn is_absolute(value: &str) -> bool {
    if cfg!(windows) {
        let bytes = value.as_bytes();
        value.starts_with(['/', '\\'])
            || (bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes[2] == b'/' || bytes[2] == b'\\'))
    } else {
        value.starts_with('/')
    }
}

/// `path.resolve(base, value)`: lexically normalized, with the platform's separators.
pub fn resolve(base: &Path, value: &str) -> PathBuf {
    let joined = if is_absolute(value) {
        PathBuf::from(value)
    } else {
        base.join(value)
    };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `path.basename(value)`: the last segment, ignoring trailing separators.
pub fn basename(value: &str) -> String {
    let trimmed = value.trim_end_matches(|c| c == '/' || (cfg!(windows) && c == '\\'));
    let at = trimmed
        .rfind(|c| c == '/' || (cfg!(windows) && c == '\\'))
        .map(|i| i + 1)
        .unwrap_or(0);
    let name = &trimmed[at..];
    if cfg!(windows) && at == 0 && name.len() == 2 && name.ends_with(':') {
        return String::new();
    }
    name.to_string()
}

/// A path as a person types, pastes or drops it into a terminal: surrounding quotes,
/// backslash-escaped spaces (macOS Terminal drops), `~` and relative paths are accepted.
pub fn typed_path(cwd: &Path, home: Option<&Path>, value: &str) -> PathBuf {
    let mut text = value.trim().to_string();
    for quote in ['\'', '"'] {
        if text.len() >= 2 && text.starts_with(quote) && text.ends_with(quote) {
            text = text[1..text.len() - 1].to_string();
        }
    }
    if !cfg!(windows) {
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                    continue;
                }
            }
            out.push(c);
        }
        text = out;
    }
    if let (Some(home), Some(rest)) = (home, text.strip_prefix('~')) {
        if rest.is_empty() || rest.starts_with(['/', '\\']) {
            return resolve(home, rest.trim_start_matches(['/', '\\']));
        }
    }
    resolve(cwd, &text)
}

/// The folders below `dir` a person may want to open: visible, real directories, sorted,
/// each marked when it is a Git checkout. Links are not listed.
pub fn child_folders(dir: &Path) -> Vec<(String, bool)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, bool)> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter(|name| !name.starts_with('.'))
        .map(|name| {
            let git = dir.join(&name).join(".git").exists();
            (name, git)
        })
        .collect();
    out.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
    });
    out
}

fn same_path(a: &str, b: &Path) -> bool {
    let normal = |p: &Path| {
        p.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_string()
    };
    let (x, y) = (normal(&resolve(Path::new(""), a)), normal(b));
    if cfg!(windows) {
        x.to_lowercase() == y.to_lowercase()
    } else {
        x == y
    }
}

fn slug(text: &str) -> String {
    let lower = text.to_lowercase();
    let mut out = String::new();
    let mut dash = false;
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    let out = out
        .trim_start_matches(|c: char| !c.is_ascii_lowercase())
        .trim_end_matches('-');
    let out: String = out.chars().take(40).collect();
    if out.is_empty() {
        "app".into()
    } else {
        out
    }
}

fn short_hash(hash: &J) -> String {
    match hash {
        J::Str(text) if js::len16(text) > 20 => format!("{}…", js::slice16(text, 0, Some(19))),
        other => other.js_or_empty(),
    }
}

fn tone(text: &str, kind: &str) -> String {
    match kind {
        "success" => s::green(text),
        "active" => s::cyan(text),
        "danger" => s::red(text),
        "attention" => s::yellow(text),
        "interrupted" => s::magenta(text),
        _ => s::dim(text),
    }
}

fn baseline_tone(status: &str) -> &'static str {
    match status {
        "passed" => "success",
        "failed" | "blocked" => "danger",
        "cancelled" => "neutral",
        "interrupted" => "interrupted",
        "running" => "active",
        _ => "neutral",
    }
}

fn valid_id(value: &str) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Adds the command `line` (words split on whitespace; not empty) as a required check of the
/// draft's repository `index`, named `tests`, or `tests-<n+1>` when that is taken. Returns the id.
fn add_required_check(draft: &mut J, index: usize, line: &str) -> String {
    let words: Vec<String> = js_trim(line)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let existing = draft
        .get("repositories")
        .at(index)
        .get("checks")
        .items()
        .to_vec();
    let id = if existing
        .iter()
        .any(|c| c.get("id").as_str() == Some("tests"))
    {
        format!("tests-{}", existing.len() + 1)
    } else {
        "tests".to_string()
    };
    let mut checks = existing;
    checks.push(crate::obj![
        ("id", id.clone()),
        ("executable", words[0].clone()),
        (
            "args",
            J::Arr(words[1..].iter().cloned().map(J::Str).collect())
        ),
        ("required", true),
        ("timeout_seconds", 600.0),
        ("capabilities", J::Arr(vec![]))
    ]);
    if let J::Obj(entries) = draft {
        if let Some((_, J::Arr(repositories))) =
            entries.iter_mut().find(|(k, _)| k == "repositories")
        {
            repositories[index].set("checks", J::Arr(checks));
        }
    }
    id
}

/// Whether the draft's repository `index` already has `line` as a required check.
fn has_required_check(draft: &J, index: usize, line: &str) -> bool {
    let words: Vec<String> = js_trim(line)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    draft
        .get("repositories")
        .at(index)
        .get("checks")
        .items()
        .iter()
        .any(|check| {
            let mut command = vec![check.get("executable").js_or_empty()];
            command.extend(check.get("args").items().iter().map(J::js_or_empty));
            check.get("required").truthy() && command == words
        })
}

/// The flags that answer the guide's questions under `init --yes` (ADR 0085), in help order.
pub const ANSWER_FLAGS: [&str; 9] = [
    "name",
    "repository-id",
    "check",
    "confirm-manifest",
    "explore",
    "baseline",
    "suite",
    "agents",
    "ticket",
];

/// The answers `init --yes` takes from its flags instead of asking (ADR 0085). A missing answer
/// is the safe one: nothing that runs checks or writes outside `.luuna/` happens unless asked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answers {
    /// A new registration's project name (default: the folder name).
    pub name: Option<String>,
    /// A new registration's repository id (default: the folder name as an id).
    pub repository_id: Option<String>,
    /// Commands added as required checks before the manifest is confirmed.
    pub checks: Vec<String>,
    pub confirm_manifest: bool,
    /// Start or follow an exploration and report its proposals, accepting none (ADR 0088).
    pub explore: bool,
    pub baseline: bool,
    pub suite: bool,
    /// Onboard agents with Claude Code's hooks.
    pub claude: bool,
    /// Onboard agents with the Codex integration (`atlas setup codex`).
    pub codex: bool,
    /// Onboard Pi with the Luuna extension in `.pi/extensions/` (ADR 0094).
    pub pi: bool,
    /// Onboard OpenCode with the `/luuna-prime` command in `.opencode/commands/` (ADR 0094).
    pub opencode: bool,
}

impl Answers {
    /// Whether `--agents` named any coding agent.
    pub fn any_agent(&self) -> bool {
        self.claude || self.codex || self.pi || self.opencode
    }
}

impl Answers {
    /// The answer flags present in `input`, whatever their value.
    pub fn given(input: &Input) -> Vec<&'static str> {
        ANSWER_FLAGS
            .iter()
            .copied()
            .filter(|name| input.flag(name).is_some())
            .collect()
    }

    /// The answers in `input`, or the usage error that names the flag at fault.
    pub fn from_input(input: &Input) -> Result<Answers, String> {
        if !input.args.is_empty() {
            return Err(format!(
                "init takes no arguments; unexpected: {}. Name the folder with --path.",
                input.args.join(" ")
            ));
        }
        let text = |name: &str| input.flag(name).map(|value| js_trim(&value.text()));
        let name = match text("name") {
            Some(name) if name.is_empty() => {
                return Err("--name needs the project's name.".into());
            }
            other => other,
        };
        let repository_id = match text("repository-id") {
            Some(id) if !valid_id(&id) => {
                return Err("--repository-id uses lowercase letters, digits and dashes, starting with a letter.".into());
            }
            other => other,
        };
        if input.text_if("project").is_some() && (name.is_some() || repository_id.is_some()) {
            return Err("--name and --repository-id name a new registration, and --project continues a registered one; give one or the other.".into());
        }
        let checks: Vec<String> = input.list("check").iter().map(|c| js_trim(c)).collect();
        if checks.iter().any(String::is_empty) {
            return Err("--check needs a command, for example --check 'npm test'.".into());
        }
        let confirm_manifest = input.truthy("confirm-manifest");
        if !checks.is_empty() && !confirm_manifest {
            return Err("--check adds a required check to the manifest that --confirm-manifest confirms; add --confirm-manifest.".into());
        }
        let explore = input.truthy("explore");
        let choice = |name: &str, yes: &str, no: &str| match text(name).as_deref() {
            None => Ok(false),
            Some(value) if value == yes => Ok(true),
            Some(value) if value == no => Ok(false),
            Some(_) => Err(format!("--{name} is {yes} or {no}.")),
        };
        let baseline = choice("baseline", "run", "skip")?;
        let suite = choice("suite", "enable", "skip")?;
        let (mut claude, mut codex, mut pi, mut opencode) = (false, false, false, false);
        if let Some(agents) = text("agents") {
            let words: Vec<String> = agents
                .split(',')
                .map(|word| js_trim(word).to_lowercase())
                .collect();
            if words != ["none"] {
                for word in &words {
                    match word.as_str() {
                        "claude" => claude = true,
                        "codex" => codex = true,
                        "pi" => pi = true,
                        "opencode" => opencode = true,
                        _ => return Err("--agents is a comma-separated list of claude, codex, pi and opencode, or none.".into()),
                    }
                }
            }
        }
        if text("ticket").is_some_and(|ticket| ticket != "skip") {
            return Err("--ticket takes only skip: init --yes never opens a ticket. Open one with create-ticket.".into());
        }
        Ok(Answers {
            name,
            repository_id,
            checks,
            confirm_manifest,
            explore,
            baseline,
            suite,
            claude,
            codex,
            pi,
            opencode,
        })
    }
}

/// The answers of `init <args>` when `--yes` is given: None without `--yes` (or with
/// `--yes=false`). Arguments that do not parse (an unknown option, a flag without its value)
/// are an Err whether or not `--yes` is among them: the command line refuses them with exit 2
/// anyway, and the caller reports them before the private setup, so a usage error installs,
/// saves and asks nothing (ADR 0085 decision 7).
pub fn unattended_answers(args: &[String]) -> Option<Result<Answers, String>> {
    let command = crate::help::help_command("init")?;
    let input = match crate::cli::parse_arguments(args, Some(command)) {
        Ok(input) => input,
        Err(failure) => return Some(Err(failure.message())),
    };
    input.truthy("yes").then(|| Answers::from_input(&input))
}

/// The guide's outcome: the exit code and what it set up.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Outcome {
    pub code: i32,
    pub project: Option<String>,
    pub ticket: Option<String>,
    /// Each step's state when the guide ended (pending, current, done or skipped), as in STEPS.
    pub states: Vec<String>,
    /// What the guide set up, as its summary lists it.
    pub done: Vec<String>,
    /// What `init --yes` could not carry out; any makes its exit code 1.
    pub problems: Vec<String>,
    /// The exploration the Explore step reached: its id, state and each proposal's id, kind,
    /// repository, status and summary (ADR 0088); None when the step reached none.
    pub exploration: Option<Value>,
}

enum Exit {
    Left,
    /// `init --yes` met a problem it cannot skip.
    Stopped,
    Failed(Failure),
}

impl From<Failure> for Exit {
    fn from(failure: Failure) -> Self {
        Exit::Failed(failure)
    }
}

struct Guide<'a> {
    face: Face<'a>,
    client: &'a Client,
    io: GuideIo,
    states: Vec<&'static str>,
    done: std::sync::Mutex<Vec<String>>,
    name: String,
    /// `init --yes`: every question is answered from here instead of asked.
    answers: Option<Answers>,
    problems: std::sync::Mutex<Vec<String>>,
}

impl Guide<'_> {
    /// Records something `init --yes` could not carry out, as plain text.
    fn problem(&self, text: &str) {
        self.problems.lock().unwrap().push(plain(text));
    }
    /// A warning that is also a problem of `init --yes`.
    fn trouble(&self, text: &str) {
        self.warn(text);
        self.problem(text);
    }
    /// Shows and records a problem `init --yes` cannot skip, and stops there.
    fn stop(&self, text: &str) -> Exit {
        self.failed(text);
        self.problem(text);
        Exit::Stopped
    }
    /// A failure line: a red cross, then the wrapped text.
    fn failed(&self, text: &str) {
        for (line, row) in wrap(text, WIDTH - 6).into_iter().enumerate() {
            self.face.print(&format!(
                "  {} {row}",
                if line > 0 {
                    " ".to_string()
                } else {
                    s::red("✖")
                }
            ));
        }
    }
    /// A choice: asked, or under `init --yes` taken from the answers and logged as an answer is.
    async fn pick<T: Clone + PartialEq>(
        &self,
        label: &str,
        options: &[(String, String, T)],
        initial: usize,
        answer: impl FnOnce(&Answers) -> T,
    ) -> Result<T, Exit> {
        let Some(answers) = &self.answers else {
            return self
                .face
                .choose(label, options, initial)
                .await
                .map_err(|f| self.left_or(f));
        };
        let wanted = answer(answers);
        let Some(chosen) = options.iter().find(|option| option.2 == wanted) else {
            return Err(self.stop(&format!("{label}: init --yes has no answer to this.")));
        };
        self.face.echo_choice(label, &chosen.0);
        Ok(chosen.2.clone())
    }
    /// A typed answer: asked, or under `init --yes` the flag's value (else `initial`).
    async fn text(
        &self,
        label: &str,
        initial: &str,
        validate: &(dyn Fn(&str) -> Option<String> + Sync),
        answer: impl FnOnce(&Answers) -> Option<String>,
    ) -> Result<String, Exit> {
        let Some(answers) = &self.answers else {
            return self
                .face
                .ask(label, initial, false, validate)
                .await
                .map_err(|f| self.left_or(f));
        };
        let value = answer(answers).unwrap_or_else(|| initial.to_string());
        if let Some(problem) = validate(&value) {
            return Err(self.stop(&format!("{label}: {problem}")));
        }
        self.face.echo_text(label, &value);
        Ok(value)
    }
    /// A checklist: asked, or under `init --yes` marked from the answers.
    async fn marks(
        &self,
        label: &str,
        options: &[(String, String, bool)],
        answer: impl FnOnce(&Answers) -> Vec<bool>,
    ) -> Result<Vec<bool>, Exit> {
        let Some(answers) = &self.answers else {
            return self
                .face
                .checklist(label, options)
                .await
                .map_err(|f| self.left_or(f));
        };
        let marks = answer(answers);
        self.face.echo_marks(label, options, &marks);
        Ok(marks)
    }
    async fn act(
        &self,
        id: &str,
        args: Vec<String>,
        flags: Vec<(String, FlagValue)>,
    ) -> Result<J, Failure> {
        let command = by_id(id).expect("a cataloged command");
        crate::commands::run(command, self.client, &Input { args, flags }, &self.io).await
    }
    fn push_done(&self, text: String) {
        self.done.lock().unwrap().push(text);
    }
    fn begin(&mut self, index: usize, blurb: &str) {
        self.states[index] = "current";
        self.face.step(index, &self.states, blurb);
    }
    fn finish(&mut self, index: usize, outcome: &'static str) {
        self.states[index] = outcome;
    }
    fn ok(&self, text: &str) {
        self.face.print(&format!("  {} {text}", s::green("✔")));
    }
    fn warn(&self, text: &str) {
        for (line, row) in wrap(text, WIDTH - 6).into_iter().enumerate() {
            self.face.print(&format!(
                "  {} {row}",
                if line > 0 {
                    " ".to_string()
                } else {
                    s::yellow("!")
                }
            ));
        }
    }
    fn note(&self, text: &str) {
        for row in wrap(text, WIDTH - 6) {
            self.face.print(&format!("    {}", s::dim(&row)));
        }
    }
    /// Runs `work`; a refusal is explained with the shared failure text and the developer picks
    /// retry, skip or leave. Ok(None) is a skipped step.
    async fn attempt<F, Fu>(
        &self,
        label: &str,
        mut work: F,
        skippable: bool,
    ) -> Result<Option<J>, Exit>
    where
        F: FnMut() -> Fu,
        Fu: std::future::Future<Output = Result<J, Failure>>,
    {
        loop {
            match work().await {
                Ok(value) => return Ok(Some(value)),
                Err(failure) => {
                    if self.io.signal.aborted()
                        || failure == Failure::Aborted && self.io.signal.aborted()
                    {
                        return Err(Exit::Left);
                    }
                    let message = match &failure {
                        Failure::Refusal(m) | Failure::Usage(m) => format!("{label} refused: {m}"),
                        other => explain_failure(label, other),
                    };
                    self.failed(&message);
                    if self.answers.is_some() {
                        // `init --yes` never retries: a step that can be skipped is, and
                        // anything else stops the run (ADR 0085).
                        self.problem(&message);
                        return if skippable {
                            Ok(None)
                        } else {
                            Err(Exit::Stopped)
                        };
                    }
                    let mut options = vec![("Try again".to_string(), String::new(), "retry")];
                    if skippable {
                        options.push(("Skip this step".into(), String::new(), "skip"));
                    }
                    options.push(("Leave the guide".into(), String::new(), "quit"));
                    match self
                        .face
                        .choose("What now?", &options, 0)
                        .await
                        .map_err(|f| self.left_or(f))?
                    {
                        "quit" => return Err(Exit::Left),
                        "skip" => return Ok(None),
                        _ => {}
                    }
                }
            }
        }
    }
    /// The ending of an `init --yes` run that stopped: exit code 1.
    fn stopped(&self) -> i32 {
        self.face.print("");
        self.note(&format!(
            "Stopped. Nothing was undone; fix the problem above, then run {} init --yes again.",
            self.name
        ));
        1
    }
    fn left_or(&self, failure: Failure) -> Exit {
        if self.io.signal.aborted() || failure == Failure::Aborted {
            Exit::Left
        } else {
            Exit::Failed(failure)
        }
    }
}

/// Where a manifest draft comes from: the Manifest step's discovery, or the checks accepted from
/// an exploration, which the runtime accumulates on one discovery (ADR 0088).
#[derive(Clone, Copy, PartialEq)]
enum DraftSource {
    Discovery,
    Exploration,
}

/// Shows discovery `d`'s proposed manifest and walks the developer to confirming it: add a
/// required check, review, edit, confirm or skip. Ok(true) when a revision was confirmed; its
/// project view then replaces `view`.
async fn confirm_flow(
    g: &Guide<'_>,
    view: &mut J,
    project_id: &str,
    d: &J,
    source: DraftSource,
) -> Result<bool, Exit> {
    let mut draft = d.get("proposed_manifest").clone();
    let mut edited = false;
    let problems: Vec<String> = d
        .get("manifest_problems")
        .items()
        .iter()
        .map(J::js)
        .collect();
    let policy = draft.get("policy");
    g.face.print(&format!(
        "    {}  approval {} · publish {} · merge {}",
        s::dim("policy"),
        policy.get("approval").or(&J::str("plan")).js(),
        policy.get("publish").or(&J::str("automatic_pr")).js(),
        s::bold(&policy.get("merge").or(&J::str("human")).js())
    ));
    for repository in draft.get("repositories").items() {
        let remote = repository.get("remote");
        let required = repository
            .get("checks")
            .items()
            .iter()
            .filter(|c| c.get("required").truthy())
            .count();
        g.face.print(&truncate(
            &format!(
                "    {}  {} · {} · {} · {} required check(s)",
                s::cyan(&repository.get("id").js()),
                if remote.truthy() {
                    remote.js()
                } else {
                    s::yellow("no remote")
                },
                repository.get("default_branch").js(),
                repository.get("execution").js(),
                required
            ),
            WIDTH - 1,
        ));
    }
    for problem in &problems {
        g.warn(&format!("Needs an edit: {problem}"));
    }
    let directory = std::env::temp_dir().join(format!(
        "luuna-prime-{}",
        &crate::commands::random_uuid()[..6]
    ));
    let _ = std::fs::create_dir_all(&directory);
    let file = directory.join(format!("{project_id}-manifest.json"));
    let file_text = file.to_string_lossy().into_owned();
    let result: Result<bool, Exit> = async {
        // `init --yes --check`: added the way "Add a required check" adds one, to the only
        // repository; a project of several repositories names its checks in a file.
        let checks = match (&g.answers, source) {
            (Some(a), DraftSource::Discovery) => a.checks.clone(),
            _ => Vec::new(),
        };
        if !checks.is_empty() {
            let count = draft.get("repositories").items().len();
            if count != 1 {
                g.trouble(&format!("--check adds required checks only to a project with one repository, and {project_id} has {count}. Name them in a manifest file and run {} confirm {project_id} <file>.", g.name));
                return Ok(false);
            }
            let repository = draft.get("repositories").at(0).get("id").js();
            for line in &checks {
                if has_required_check(&draft, 0, line) {
                    g.note(&format!("{line} is already a required check of {repository}."));
                    continue;
                }
                let id = add_required_check(&mut draft, 0, line);
                edited = true;
                g.ok(&format!("Added required check {} to {repository}: {}", s::bold(&id), s::cyan(&js_trim(line))));
            }
        }
        loop {
            let missing: Vec<usize> = draft.get("repositories").items().iter().enumerate().filter(|(_, r)| !r.get("checks").items().iter().any(|c| c.get("required").truthy())).map(|(i, _)| i).collect();
            let mut options: Vec<(String, String, &str)> = vec![("Confirm it".into(), "the runtime validates it".into(), "confirm")];
            if !missing.is_empty() {
                let names: Vec<String> = missing.iter().map(|i| draft.get("repositories").at(*i).get("id").js()).collect();
                options.push(("Add a required check".into(), format!("{} has none yet", names.join(", ")), "check"));
            }
            options.push(("Review it here".into(), "the complete JSON".into(), "review"));
            options.push(("Edit it first".into(), "opens your editor".into(), "edit"));
            options.push(("Skip for now".into(), format!("{} confirm {project_id} <file> later", g.name), "skip"));
            let initial = if !missing.is_empty() { 1 } else if !problems.is_empty() && !edited { 3 } else { 0 };
            let label = if edited {
                "Your edited manifest is ready"
            } else if source == DraftSource::Discovery {
                "The proposed manifest"
            } else {
                "The manifest with the accepted checks"
            };
            // `init --yes --confirm-manifest` confirms only the discovered manifest, never a
            // revision made from an exploration's accepted checks (ADR 0088).
            match g.pick(label, &options, initial, |a| if source == DraftSource::Discovery && a.confirm_manifest { "confirm" } else { "skip" }).await? {
                "skip" => return Ok(false),
                "check" => {
                    let target = if missing.len() > 1 {
                        let choices: Vec<(String, String, usize)> = missing.iter().map(|i| (draft.get("repositories").at(*i).get("id").js(), String::new(), *i)).collect();
                        g.face.choose("Which repository?", &choices, 0).await.map_err(|f| g.left_or(f))?
                    } else {
                        missing[0]
                    };
                    let repository = draft.get("repositories").at(target).clone();
                    let suggested = repository
                        .get("profiles")
                        .items()
                        .iter()
                        .find_map(|p| match p.as_str() {
                            Some("python") => Some("python -m unittest -v"),
                            Some("node" | "node-typescript" | "react" | "nextjs") => Some("npm test"),
                            Some("rust") => Some("cargo test"),
                            Some("go") => Some("go test ./..."),
                            _ => None,
                        })
                        .unwrap_or("");
                    g.note("A required check is the command that proves a change didn't break anything. Luuna runs it on your checkout first (the baseline), then on every change it proposes, and never hands you a change that fails it.");
                    let repository_id = repository.get("id").js();
                    let detected = view
                        .get("repositories")
                        .items()
                        .iter()
                        .find(|r| r.get("repository_id").js() == repository_id)
                        .and_then(|r| r.get("local_path").as_str().map(PathBuf::from))
                        .map(|root| crate::detect::test_commands(&root))
                        .unwrap_or_default();
                    let picked = if detected.is_empty() {
                        None
                    } else {
                        let mut choices: Vec<(String, String, Option<String>)> = detected
                            .iter()
                            .map(|d| (d.command.clone(), format!("found: {}", d.because), Some(d.command.clone())))
                            .collect();
                        choices.push(("Other…".into(), "type the command yourself".into(), None));
                        g.face.choose("Which command runs the tests?", &choices, 0).await.map_err(|f| g.left_or(f))?
                    };
                    let line = match picked {
                        Some(command) => command,
                        None => {
                            let initial = if detected.is_empty() { suggested } else { "" };
                            g.face.ask("Command that runs the tests", initial, false, &|v: &str| js_trim(v).is_empty().then(|| "Give the command that runs this repository's tests, for example npm test or cargo test.".to_string())).await.map_err(|f| g.left_or(f))?
                        }
                    };
                    let id = add_required_check(&mut draft, target, &line);
                    edited = true;
                    g.ok(&format!("Added required check {} to {}: {}", s::bold(&id), repository.get("id").js(), s::cyan(&js_trim(&line))));
                    g.note("The runtime checks it when you confirm, and the baseline runs it on your checkout.");
                }
                "review" => g.face.panel(&format!("Manifest draft for {project_id}"), &draft.stringify_pretty().unwrap_or_default()),
                "edit" => {
                    let _ = std::fs::write(&file, format!("{}\n", draft.stringify_pretty().unwrap_or_default()));
                    g.note(&format!("Editing {file_text}. Save and close the editor to come back."));
                    g.face.edit(&file_text).await.map_err(|f| g.left_or(f))?;
                    let options = [("Read my saved edits".to_string(), String::new(), true), ("Keep the previous draft".to_string(), String::new(), false)];
                    if !g.face.choose("Done editing?", &options, 0).await.map_err(|f| g.left_or(f))? {
                        continue;
                    }
                    match std::fs::read(&file).ok().and_then(|b| js::parse(&String::from_utf8_lossy(&b)).ok()) {
                        Some(value) => {
                            draft = value;
                            edited = true;
                            g.ok("Read your edits.");
                        }
                        None => g.warn("That file is not valid JSON; the previous draft is kept."),
                    }
                }
                _ => {
                    let _ = std::fs::write(&file, format!("{}\n", draft.stringify_pretty().unwrap_or_default()));
                    let confirmed = g.attempt("Manifest confirmation", || g.act("projects.manifest.confirm", vec![project_id.to_string(), file_text.clone()], vec![]), true).await?;
                    let Some(confirmed) = confirmed else {
                        return Ok(false);
                    };
                    *view = confirmed;
                    let manifest = view.get("manifest");
                    g.ok(&format!("Manifest r{} confirmed {}", manifest.get("revision").js(), s::dim(&short_hash(manifest.get("hash")))));
                    g.push_done(format!("manifest r{}", manifest.get("revision").js()));
                    return Ok(true);
                }
            }
        }
    }
    .await;
    let _ = std::fs::remove_dir_all(&directory);
    result
}

/// Runs the guide over `ui` with `client`; `runner` runs the component CLIs.
/// Asks for a repository folder: this checkout, a folder picked by browsing, or a typed,
/// pasted or dropped path (owner feedback C1). Returns an absolute path.
async fn pick_folder(
    g: &mut Guide<'_>,
    cwd: &Path,
    home: Option<&Path>,
    checkout: Option<&str>,
) -> Result<String, Exit> {
    let mut options: Vec<(String, String, &str)> = Vec::new();
    if let Some(root) = checkout {
        options.push(("This checkout".into(), root.to_string(), "here"));
    }
    options.push((
        "Browse folders…".into(),
        "pick it from a list".into(),
        "browse",
    ));
    options.push((
        "Type or paste a path".into(),
        "you can also drag the folder into this window".into(),
        "type",
    ));
    match g
        .face
        .choose("Which repository folder?", &options, 0)
        .await
        .map_err(|f| g.left_or(f))?
    {
        "here" => return Ok(checkout.unwrap_or_default().to_string()),
        "type" => {
            let typed = g
                .face
                .ask("Repository folder", "", false, &|v: &str| {
                    let path = typed_path(cwd, home, v);
                    (!path.is_dir()).then(|| format!("{} is not a folder.", path.display()))
                })
                .await
                .map_err(|f| g.left_or(f))?;
            return Ok(typed_path(cwd, home, &typed).to_string_lossy().into_owned());
        }
        _ => {}
    }
    let mut dir = checkout
        .map(PathBuf::from)
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .or_else(|| home.map(Path::to_path_buf))
        .unwrap_or_else(|| resolve(cwd, ""));
    /// A step in the folder browser.
    #[derive(Clone)]
    enum Browse {
        Use,
        Open(PathBuf),
        More,
        Type,
    }
    /// Folders listed per page; the rest are a "More folders" step away.
    const PAGE: usize = 60;
    let mut skip = 0;
    loop {
        let here = dir.to_string_lossy().into_owned();
        let mut choices: Vec<(String, String, Browse)> =
            vec![("Use this folder".into(), here.clone(), Browse::Use)];
        if let Some(parent) = dir.parent() {
            choices.push((
                "..".into(),
                "up one folder".into(),
                Browse::Open(parent.to_path_buf()),
            ));
        }
        let children = child_folders(&dir);
        let total = children.len();
        for (name, git) in children.into_iter().skip(skip).take(PAGE) {
            let hint = if git { "Git checkout" } else { "" };
            choices.push((
                format!("{name}/"),
                hint.into(),
                Browse::Open(dir.join(name)),
            ));
        }
        if skip + PAGE < total {
            choices.push((
                "More folders".into(),
                format!("{} more here", total - skip - PAGE),
                Browse::More,
            ));
        }
        choices.push(("Type or paste a path".into(), String::new(), Browse::Type));
        let initial = usize::from(choices.len() > 3) * 2;
        match g
            .face
            .choose(&format!("Browsing {here}"), &choices, initial)
            .await
            .map_err(|f| g.left_or(f))?
        {
            Browse::Use => return Ok(here),
            Browse::Open(next) => {
                dir = next;
                skip = 0;
            }
            Browse::More => skip += PAGE,
            Browse::Type => {
                let typed = g
                    .face
                    .ask("Repository folder", "", false, &|v: &str| {
                        let path = typed_path(cwd, home, v);
                        (!path.is_dir()).then(|| format!("{} is not a folder.", path.display()))
                    })
                    .await
                    .map_err(|f| g.left_or(f))?;
                return Ok(typed_path(cwd, home, &typed).to_string_lossy().into_owned());
            }
        }
    }
}

pub async fn prime(
    client: &Client,
    ui: &dyn GuideUi,
    runner: &dyn Runner,
    flags: &[(String, String)],
    cwd: &Path,
    signal: Signal,
    name: &str,
) -> Result<Outcome, Failure> {
    prime_with(client, ui, runner, flags, cwd, signal, name, None).await
}

/// The guide without questions (`init --yes`, ADR 0085): every decision is taken from `answers`
/// and each step the answers leave out is skipped.
#[allow(clippy::too_many_arguments)]
pub async fn prime_unattended(
    client: &Client,
    ui: &dyn GuideUi,
    runner: &dyn Runner,
    answers: &Answers,
    flags: &[(String, String)],
    cwd: &Path,
    signal: Signal,
    name: &str,
) -> Result<Outcome, Failure> {
    prime_with(
        client,
        ui,
        runner,
        flags,
        cwd,
        signal,
        name,
        Some(answers.clone()),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn prime_with(
    client: &Client,
    ui: &dyn GuideUi,
    runner: &dyn Runner,
    flags: &[(String, String)],
    cwd: &Path,
    signal: Signal,
    name: &str,
    answers: Option<Answers>,
) -> Result<Outcome, Failure> {
    let unattended = answers.is_some();
    let mut guide = Guide {
        face: Face { ui },
        client,
        io: GuideIo {
            signal: signal.clone(),
        },
        states: STEPS.iter().map(|_| "pending").collect(),
        done: std::sync::Mutex::new(Vec::new()),
        name: name.to_string(),
        answers,
        problems: std::sync::Mutex::new(Vec::new()),
    };
    let mut outcome = Outcome::default();
    let result = run(&mut guide, runner, flags, cwd, &mut outcome).await;
    outcome.code = match result {
        Ok(code) => code,
        // `init --yes` reports an unexpected failure as the problem that stopped it.
        Err(Exit::Failed(failure)) if unattended && !signal.aborted() => {
            let _ = guide.stop(&explain_failure("Project setup", &failure));
            guide.stopped()
        }
        Err(Exit::Stopped) => guide.stopped(),
        Err(exit) => {
            if let Exit::Failed(failure) = exit {
                if !signal.aborted() {
                    return Err(failure);
                }
            }
            guide.face.print("");
            if unattended {
                guide.note(&format!("Interrupted. Nothing was undone; run {} init --yes again to continue where the runtime's records stand.", guide.name));
            } else {
                guide.note(&format!("Left the guide. Nothing was undone; run {} init again to continue where the runtime's records stand.", guide.name));
            }
            130
        }
    };
    outcome.states = guide.states.iter().map(|s| s.to_string()).collect();
    outcome.done = guide.done.lock().unwrap().clone();
    outcome.problems = guide.problems.lock().unwrap().clone();
    Ok(outcome)
}

fn flag<'a>(flags: &'a [(String, String)], name: &str) -> Option<&'a str> {
    flags
        .iter()
        .rev()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
}

async fn run(
    g: &mut Guide<'_>,
    runner: &dyn Runner,
    flags: &[(String, String)],
    cwd: &Path,
    outcome: &mut Outcome,
) -> Result<i32, Exit> {
    g.face.banner();

    // ── 1 runtime ──────────────────────────────────────────────────────────
    g.begin(0, "Luuna's runtime owns every decision: approvals, baselines, validation and publication. The guide only asks it.");
    g.face.spin("Connecting to the runtime");
    let health = match g.act("health", vec![], vec![]).await {
        Ok(health) => health,
        Err(failure) => {
            if g.io.signal.aborted() {
                return Err(Exit::Left);
            }
            g.face.spin_stop(Some(&format!(
                "  {} {}",
                s::red("✖"),
                explain_failure("Connection", &failure)
            )));
            g.problem(&explain_failure("Connection", &failure));
            g.note(&format!(
                "Start Luuna (Start Luuna.cmd), then run {} init again.",
                g.name
            ));
            return Ok(1);
        }
    };
    g.face.spin_stop(None);
    let status = health.get("status").js();
    // The build fingerprint means nothing to a person here (owner feedback B1); the
    // `health` command still prints it for scripts and support.
    g.ok(&format!(
        "Luuna's runtime is {} and uses Pi {}",
        tone(
            if status == "ok" { "running" } else { &status },
            if status == "ok" { "success" } else { "danger" }
        ),
        health.get("pi_version").js(),
    ));
    if health.get("native_execution").truthy() {
        g.warn("Approved writers and checks run natively with your host permissions. Prompts restrict tools; they are not a sandbox.");
    }
    g.finish(0, "done");

    // ── 2 project ──────────────────────────────────────────────────────────
    g.begin(1, "Registration records where each repository lives on this machine. Paths stay in the local registry; the manifest never carries them.");
    let field = |value: &J, key: &str| -> Result<J, Failure> {
        if value.nullish() {
            Err(Failure::type_error())
        } else {
            Ok(value.get(key).clone())
        }
    };
    let mut view: J;
    if let Some(project) = flag(flags, "project") {
        let project = project.to_string();
        view = g
            .attempt(
                "Project inspection",
                || g.act("projects.show", vec![project.clone()], vec![]),
                false,
            )
            .await?
            .unwrap_or(J::Null);
        let p = field(&view, "project")?;
        g.ok(&format!(
            "Continuing with {} {}",
            s::bold(&field(&p, "name")?.js()),
            s::dim(&format!("({})", field(&p, "id")?.js()))
        ));
    } else {
        let root = match flag(flags, "path") {
            Some(path) => Some(resolve(cwd, path)),
            None => git_root(cwd),
        };
        // `init --yes` never browses for a folder: the one named, or this Git checkout.
        if g.answers.is_some() {
            match &root {
                Some(root) if root.is_dir() => {}
                Some(root) => return Err(g.stop(&format!("{} is not a folder.", root.display()))),
                None => {
                    return Err(g.stop(&format!(
                        "{} is not inside a Git checkout; name the repository folder with --path <dir>.",
                        cwd.display()
                    )))
                }
            }
        }
        g.face
            .spin("Looking for this checkout among registered projects");
        let found: Result<Option<J>, Failure> = async {
            let projects = g.act("projects.list", vec![], vec![]).await?;
            if let Some(root) = &root {
                let list = match &projects {
                    J::Arr(items) => items.clone(),
                    J::Str(text) => text.chars().map(|c| J::str(c.to_string())).collect(),
                    _ => return Err(Failure::type_error()),
                };
                for project in list {
                    let candidate = g
                        .act("projects.show", vec![field(&project, "id")?.js()], vec![])
                        .await?;
                    let registrations = field(&candidate, "repositories")?;
                    let items = registrations.as_arr().ok_or_else(Failure::type_error)?;
                    let mut matched = false;
                    for registration in items {
                        if same_path(&field(registration, "local_path")?.js(), root) {
                            matched = true;
                            break;
                        }
                    }
                    if matched {
                        return Ok(Some(candidate));
                    }
                }
            }
            Ok(None)
        }
        .await;
        g.face.spin_stop(None);
        let found = found.map_err(|f| g.left_or(f))?;
        let root_text = root.as_ref().map(|r| r.to_string_lossy().into_owned());
        if let Some(candidate) = found {
            view = candidate;
            let p = field(&view, "project")?;
            g.ok(&format!(
                "{} is already registered as {} {}",
                root_text.clone().unwrap_or_default(),
                s::bold(&field(&p, "name")?.js()),
                s::dim(&format!("({})", field(&p, "id")?.js()))
            ));
            let options = [
                (
                    "Continue with this project".to_string(),
                    String::new(),
                    "continue",
                ),
                ("Leave the guide".to_string(), String::new(), "quit"),
            ];
            if g.pick("Continue setting it up?", &options, 0, |_| "continue")
                .await?
                == "quit"
            {
                return Err(Exit::Left);
            }
            if let Some(answers) = &g.answers {
                if answers.name.is_some() || answers.repository_id.is_some() {
                    g.warn("--name and --repository-id were not applied: this checkout is already registered, and its project is continued as it is.");
                }
            }
        } else {
            if let Some(root) = &root_text {
                g.note(&format!("Found a Git checkout at {root}."));
            }
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from);
            let repository_root = match root_text.clone().filter(|_| g.answers.is_some()) {
                Some(root) => root,
                None => pick_folder(g, cwd, home.as_deref(), root_text.as_deref()).await?,
            };
            let base = basename(&repository_root);
            if g.answers.is_none() {
                g.note("The project name is what Luuna shows you. The repository id is the short name you type in commands and that Luuna's branches carry. Both come from the folder name, so Enter keeps them.");
            }
            let project_name = g
                .text(
                    "Project name",
                    &base,
                    &|v: &str| v.is_empty().then(|| "A project needs a name.".to_string()),
                    |a| a.name.clone(),
                )
                .await?;
            let repository_id = g
                .text(
                    "Repository id",
                    &slug(&base),
                    &|v: &str| {
                        (!valid_id(v)).then(|| {
                            "Use lowercase letters, digits and dashes, starting with a letter."
                                .to_string()
                        })
                    },
                    |a| a.repository_id.clone(),
                )
                .await?;
            let mut extra: Vec<String> = Vec::new();
            loop {
                let options = [
                    ("No, one is enough for now".to_string(), String::new(), "no"),
                    ("Add another repository".to_string(), String::new(), "add"),
                ];
                if g.pick(
                    "Does this project span another repository?",
                    &options,
                    0,
                    |_| "no",
                )
                .await?
                    != "add"
                {
                    break;
                }
                let other_root = pick_folder(g, cwd, home.as_deref(), None).await?;
                let taken = extra.clone();
                let first = repository_id.clone();
                let other_id = g
                    .face
                    .ask(
                        "Its repository id",
                        &slug(&basename(&other_root)),
                        false,
                        &move |v: &str| {
                            (!(valid_id(v)
                                && v != first
                                && !taken.iter().any(|row| row.starts_with(&format!("{v}=")))))
                            .then(|| {
                                "Use a new id: lowercase letters, digits and dashes.".to_string()
                            })
                        },
                    )
                    .await
                    .map_err(|f| g.left_or(f))?;
                extra.push(format!("{other_id}={other_root}"));
            }
            let flags_for = if extra.is_empty() {
                vec![]
            } else {
                vec![("repository".to_string(), FlagValue::List(extra.clone()))]
            };
            view = g
                .attempt(
                    "Registration",
                    || {
                        g.act(
                            "projects.register",
                            vec![
                                project_name.clone(),
                                repository_id.clone(),
                                repository_root.clone(),
                            ],
                            flags_for.clone(),
                        )
                    },
                    false,
                )
                .await?
                .unwrap_or(J::Null);
            let p = field(&view, "project")?;
            g.ok(&format!(
                "Registered {} {}",
                s::bold(&field(&p, "name")?.js()),
                s::dim(&format!("({})", field(&p, "id")?.js()))
            ));
            g.push_done(format!("registered {}", field(&p, "id")?.js()));
        }
    }
    for registration in field(&view, "repositories")?
        .as_arr()
        .ok_or_else(Failure::type_error)?
        .clone()
    {
        let observation = registration.get("observation");
        let dirty_of = |k: &str| observation.get("dirty").get(k).as_f64().unwrap_or(0.0);
        g.face.print(&format!(
            "    {}  {}",
            s::cyan(&field(&registration, "repository_id")?.js()),
            field(&registration, "local_path")?.js()
        ));
        if observation.truthy() {
            let dirty = dirty_of("staged") + dirty_of("unstaged") + dirty_of("untracked");
            let remote = observation.get("identity").get("remote");
            g.note(&format!(
                "{} @ {} · {}{}",
                observation.get("branch").or(&J::str("detached HEAD")).js(),
                short_hash(observation.get("head_commit")),
                if remote.nullish() {
                    "no portable origin".to_string()
                } else {
                    remote.js()
                },
                if dirty != 0.0 {
                    format!(" · {} uncommitted change(s)", js::number_to_string(dirty))
                } else {
                    " · clean".to_string()
                }
            ));
        }
    }
    let project_id = field(&field(&view, "project")?, "id")?.js();
    outcome.project = Some(project_id.clone());
    g.finish(1, "done");

    // ── 3 discovery ────────────────────────────────────────────────────────
    g.begin(2, "Discovery reads the repositories and proposes a manifest: stack profiles and the checks that prove a change. It runs nothing and authorizes nothing.");
    let mut discovery: Option<J> = None;
    let mut rediscover = true;
    if view.get("manifest").truthy() {
        let manifest = view.get("manifest");
        g.ok(&format!(
            "Manifest revision {} is already confirmed",
            manifest.get("revision").js(),
        ));
        let options = [
            (
                "Keep the confirmed manifest".to_string(),
                String::new(),
                false,
            ),
            ("Run discovery again".to_string(), String::new(), true),
        ];
        rediscover = g
            .pick("Propose a new revision?", &options, 0, |_| false)
            .await?;
        // A rerun of `init --yes` keeps what is confirmed, so it converges instead of failing.
        if g.answers
            .as_ref()
            .is_some_and(|a| a.confirm_manifest || !a.checks.is_empty())
        {
            g.warn(&format!(
                "--check and --confirm-manifest were not applied: manifest r{} is already confirmed. Change it with {} discover {project_id}, then {} confirm {project_id} <file>.",
                manifest.get("revision").js(),
                g.name,
                g.name
            ));
        }
    }
    if rediscover {
        g.face.spin("Discovering (read-only)");
        let found = g
            .attempt(
                "Discovery",
                || async {
                    let result = g
                        .act("projects.discover", vec![project_id.clone()], vec![])
                        .await;
                    g.face.spin_stop(None);
                    result
                },
                true,
            )
            .await?;
        discovery = found;
        if let Some(d) = &discovery {
            for repository in d.get("repositories").items() {
                let profiles = repository.get("profiles");
                g.face.print(&format!(
                    "    {}  {}",
                    s::cyan(&repository.get("repository_id").js()),
                    if profiles.items().is_empty() {
                        s::dim("no stack profile recognized")
                    } else {
                        crate::js::J::Arr(profiles.items().to_vec())
                            .items()
                            .iter()
                            .map(J::js)
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                ));
                for proposed in repository.get("proposed_checks").items() {
                    let check = proposed.get("check");
                    let mut parts = vec![check.get("executable").js_or_empty()];
                    parts.extend(check.get("args").items().iter().map(J::js_or_empty));
                    let required = check.get("required").truthy();
                    let missing = proposed.get("missing_tools");
                    g.face.print(&truncate(
                        &format!(
                            "      {} {} {}  {}{}",
                            if required {
                                s::green("■")
                            } else {
                                s::dim("□")
                            },
                            js::pad_end(&check.get("id").js(), 12),
                            parts.join(" "),
                            s::dim(&format!(
                                "{} · {}",
                                if required { "required" } else { "optional" },
                                proposed.get("confidence").js()
                            )),
                            if proposed.get("capability").as_str() == Some("missing") {
                                format!(
                                    "  {}",
                                    s::yellow(&format!(
                                        "missing {}",
                                        if missing.nullish() {
                                            "tools".to_string()
                                        } else {
                                            missing
                                                .items()
                                                .iter()
                                                .map(J::js_or_empty)
                                                .collect::<Vec<_>>()
                                                .join(", ")
                                        }
                                    ))
                                )
                            } else {
                                String::new()
                            }
                        ),
                        WIDTH - 1,
                    ));
                }
                if repository.get("proposed_checks").items().is_empty() {
                    g.note(
                        "No checks proposed: a baseline will offer the testing-setup prerequisite.",
                    );
                }
            }
            for asked in d.get("questions").items() {
                let repository = asked.get("repository_id");
                g.warn(&format!(
                    "{}{}: {}",
                    if repository.truthy() {
                        format!("{} · ", repository.js())
                    } else {
                        String::new()
                    },
                    asked.get("topic").js(),
                    asked.get("detail").js()
                ));
            }
            g.finish(2, "done");
        } else {
            g.finish(2, "skipped");
        }
    } else {
        g.finish(2, "skipped");
    }

    // ── 4 manifest ─────────────────────────────────────────────────────────
    g.begin(3, "Confirming records one exact manifest revision. Plans, baselines and approvals bind to it; a later change makes a new revision.");
    if let Some(d) = &discovery {
        let confirmed = confirm_flow(g, &mut view, &project_id, d, DraftSource::Discovery).await?;
        g.finish(3, if confirmed { "done" } else { "skipped" });
    } else if view.get("manifest").truthy() {
        g.ok(&format!(
            "Keeping manifest r{}.",
            view.get("manifest").get("revision").js()
        ));
        g.finish(3, "done");
    } else {
        g.note("No proposal to confirm.");
        g.finish(3, "skipped");
    }

    // ── 5 explore ──────────────────────────────────────────────────────────
    let mut exploration = explore::step(g, &mut view, &project_id, outcome).await?;

    // ── 6 baseline ─────────────────────────────────────────────────────────
    g.begin(5, "A baseline runs the confirmed required checks on your checkout and records the exact evidence. Feature plans need a usable testing setup.");
    if !view.get("manifest").truthy() {
        g.note(&format!(
            "A baseline needs a confirmed manifest. Later: {} baseline {project_id} <repository>.",
            g.name
        ));
        if g.answers.as_ref().is_some_and(|a| a.baseline) {
            g.trouble("--baseline run was not carried out: there is no confirmed manifest.");
        }
        g.finish(5, "skipped");
    } else {
        let repositories: Vec<String> = view
            .get("repositories")
            .items()
            .iter()
            .map(|r| r.get("repository_id").js())
            .collect();
        let options = [
            (
                "Run it now".to_string(),
                "checks run with your permissions".to_string(),
                true,
            ),
            ("Skip for now".to_string(), String::new(), false),
        ];
        let label = format!(
            "Run the baseline{}?",
            if repositories.len() > 1 {
                format!(" for {} repositories", repositories.len())
            } else {
                String::new()
            }
        );
        if !g.pick(&label, &options, 0, |a| a.baseline).await? {
            g.finish(5, "skipped");
        } else {
            for repository in &repositories {
                let registration = view
                    .get("repositories")
                    .items()
                    .iter()
                    .find(|row| row.get("repository_id").as_str() == Some(repository.as_str()));
                if let Some(root) = registration
                    .and_then(|row| row.get("local_path").as_str())
                    .filter(|root| Path::new(root).is_dir())
                {
                    let root = Path::new(root);
                    // Luuna's own `.luuna/` never counts, as the runtime counts (ADR 0079).
                    let changes = crate::setup::git(
                        root,
                        &[
                            "status",
                            "--short",
                            "--untracked-files=normal",
                            "--",
                            ".",
                            ":(exclude,top).luuna",
                        ],
                    )
                    .await
                    .map_err(|error| g.left_or(Failure::error(error.to_string())))?;
                    if !changes.trim().is_empty() {
                        g.face.panel("Uncommitted changes", &changes);
                        if g.answers.is_some() {
                            // `init --yes` never stashes the developer's work.
                            g.trouble(&format!("The {repository} baseline was not run: it needs a clean checkout, and init --yes never stashes. Set the changes aside with {} repos tidy --stash, then run {} baseline {project_id} {repository}.", g.name, g.name));
                            continue;
                        }
                        let stash = g.face.choose("The baseline needs a clean checkout. How would you like to continue?", &[
                            ("Stash changes and continue".to_string(), "saves staged, unstaged and untracked files; restore them later with git stash pop".to_string(), true),
                            ("Leave my changes and skip this baseline".to_string(), "clean up in your Git client, then run the baseline again".to_string(), false),
                        ], 1).await.map_err(|failure| g.left_or(failure))?;
                        if !stash {
                            continue;
                        }
                        crate::setup::git(
                            root,
                            &[
                                "stash",
                                "push",
                                "--include-untracked",
                                "--message",
                                "Luuna setup: saved before baseline",
                            ],
                        )
                        .await
                        .map_err(|error| g.left_or(Failure::error(error.to_string())))?;
                        g.note("Your changes are saved in Git's stash. Luuna will not restore or discard them automatically. Restore them later with git stash pop.");
                    }
                }
                let started = g
                    .attempt(
                        "Baseline",
                        || {
                            g.act(
                                "baselines.start",
                                vec![project_id.clone(), repository.clone()],
                                vec![],
                            )
                        },
                        true,
                    )
                    .await?;
                let Some(mut run) = started else { continue };
                g.face.spin(&format!(
                    "Baseline {repository} · {}",
                    run.get("state").js()
                ));
                let polled: Result<(), Failure> = async {
                    while !is_terminal(&run.get("state").js()) {
                        g.io.signal.sleep(POLL_MS).await?;
                        run = g.act("runs.show", vec![run.get("id").js()], vec![]).await?;
                        g.face.spin_update(&format!(
                            "Baseline {repository} · {}",
                            run.get("state").js()
                        ));
                    }
                    Ok(())
                }
                .await;
                g.face.spin_stop(None);
                polled.map_err(|f| g.left_or(f))?;
                let listed = g
                    .act("baselines.list", vec![project_id.clone()], vec![])
                    .await
                    .map_err(|f| g.left_or(f))?;
                let evidence = listed
                    .items()
                    .iter()
                    .find(|b| b.get("run_id") == run.get("id"))
                    .cloned();
                let Some(evidence) = evidence else {
                    let text = format!(
                        "Run {} ended {} without recorded evidence. Inspect it: {} run {}",
                        run.get("id").js(),
                        run.get("state").js(),
                        g.name,
                        run.get("id").js()
                    );
                    if g.answers.is_some() {
                        g.trouble(&text);
                    } else {
                        g.warn(&text);
                    }
                    continue;
                };
                let status = evidence.get("status").js();
                g.face.print(&format!(
                    "  {} {} baseline {} {}",
                    if status == "passed" {
                        s::green("✔")
                    } else {
                        s::red("✖")
                    },
                    s::cyan(repository),
                    tone(&status, baseline_tone(&status)),
                    s::dim(&format!(
                        "· {}/{} required · {}",
                        evidence.get("results").items().len(),
                        evidence.get("required_checks").items().len(),
                        run.get("id").js()
                    ))
                ));
                for check in evidence.get("results").items() {
                    let check_status = check.get("status").js();
                    let exit = check.get("exit_code");
                    let tests = check.get("tests_detected");
                    g.face.print(&truncate(
                        &format!(
                            "      {}  {}{}{}",
                            tone(&check_status, baseline_tone(&check_status)),
                            check.get("recipe_id").js(),
                            if exit.nullish() {
                                String::new()
                            } else {
                                s::dim(&format!(" exit {}", exit.js()))
                            },
                            if tests.is_undefined() {
                                String::new()
                            } else {
                                s::dim(&format!(" · {} test(s)", tests.js()))
                            }
                        ),
                        WIDTH - 1,
                    ));
                }
                let reason = evidence.get("reason");
                if reason.truthy() {
                    g.note(&reason.js());
                    let step = baseline_step(&status, &reason.js());
                    if !step.is_empty() && !evidence.get("prerequisite").truthy() {
                        g.note(&format!("next: {step}"));
                    }
                }
                g.push_done(format!("baseline {repository} {status}"));
            }
            g.finish(5, "done");
            view = g
                .act("projects.show", vec![project_id.clone()], vec![])
                .await
                .map_err(|f| g.left_or(f))?;
        }
    }

    // ── 7 suite ────────────────────────────────────────────────────────────
    g.begin(6, "The suite keeps the project's work in managed stores the runtime owns: Tickets (lu tickets) holds tickets and plans, Memory (lu memory) holds expertise with provenance, Prompts (lu prompts) holds versioned prompts, and Intent (lu intent) holds why the project exists.");
    let suite = [
        (
            "Tickets",
            "tickets and structured plans · lu tickets (Missions)",
        ),
        ("Memory", "expertise and project memory · lu memory (Atlas)"),
        (
            "Prompts",
            "composable, versioned prompts · lu prompts (Beacon)",
        ),
        ("Intent", "why the project exists · lu intent"),
    ];
    let show_suite = |g: &Guide<'_>, enabled: bool| {
        for (brand, what) in suite {
            g.face.print(&format!(
                "    {} {} {what}",
                if enabled {
                    s::green("●")
                } else {
                    s::dim("○")
                },
                s::bold(&js::pad_end(brand, 9))
            ));
        }
    };
    let mut status = g
        .attempt(
            "Component status",
            || g.act("components.status", vec![project_id.clone()], vec![]),
            true,
        )
        .await?;
    if status.as_ref().is_some_and(|st| st.get("enabled").truthy()) {
        let st = status.as_ref().unwrap();
        show_suite(g, true);
        let path = st.get("workspace_path");
        g.ok(&format!(
            "Already enabled{}",
            if path.truthy() {
                s::dim(&format!(" · {}", path.js()))
            } else {
                String::new()
            }
        ));
        g.finish(6, "done");
    } else if let Some(st) = status.clone() {
        show_suite(g, false);
        if st.get("reason").truthy() {
            g.note(&st.get("reason").js());
        }
        let options = [
            (
                "Enable tickets, memory and prompts".to_string(),
                String::new(),
                true,
            ),
            (
                "Skip for now".to_string(),
                format!("{} enable-components {project_id}", g.name),
                false,
            ),
        ];
        if g.pick("Enable the suite for this project?", &options, 0, |a| {
            a.suite
        })
        .await?
        {
            g.face.spin("Initializing the managed stores");
            let enabled = g
                .attempt(
                    "Component activation",
                    || g.act("components.enable", vec![project_id.clone()], vec![]),
                    true,
                )
                .await;
            g.face.spin_stop(None);
            let enabled = enabled?;
            let skipped = enabled.is_none();
            let current = enabled.unwrap_or(st.clone());
            if current.get("enabled").truthy() {
                show_suite(g, true);
                let path = current.get("workspace_path");
                g.ok(&format!(
                    "Suite enabled{}",
                    if path.truthy() {
                        s::dim(&format!(" · {}", path.js()))
                    } else {
                        String::new()
                    }
                ));
                g.push_done("suite enabled".into());
            } else {
                if current.get("reason").truthy() {
                    g.warn(&current.get("reason").js());
                }
                if !skipped && g.answers.is_some() {
                    g.problem(&format!(
                        "Component activation did not finish{}",
                        if current.get("reason").truthy() {
                            format!(": {}", current.get("reason").js())
                        } else {
                            ".".to_string()
                        }
                    ));
                }
                // ADR 0014: an unfinished activation freezes ticket actions until it is reconciled.
                if skipped || current.get("reason").truthy() {
                    g.note(&format!("While activation is unfinished the runtime freezes ticket actions. Check the stores with {} tickets doctor, {} memory doctor and {} prompts doctor, then {} enable-components {project_id} retries it.", g.name, g.name, g.name, g.name));
                }
            }
            status = Some(current);
        }
        let enabled = status.as_ref().is_some_and(|st| st.get("enabled").truthy());
        g.finish(6, if enabled { "done" } else { "skipped" });
    } else {
        g.finish(6, "skipped");
    }
    if let Some(found) = exploration.as_mut() {
        let enabled = status.as_ref().is_some_and(|st| st.get("enabled").truthy());
        explore::review_memory(g, &project_id, found, enabled).await?;
    }
    if status.as_ref().is_some_and(|st| st.get("enabled").truthy()) {
        let options = [
            ("Not now".to_string(), String::new(), false),
            (
                "Record a project memory".to_string(),
                "for example how tests run".to_string(),
                true,
            ),
        ];
        if g.pick(
            "Teach Atlas one thing about this project?",
            &options,
            0,
            |_| false,
        )
        .await?
        {
            let content = g
                .face
                .ask("What should agents know?", "", false, &|v: &str| {
                    v.is_empty()
                        .then(|| "Write the memory, or press Esc to leave.".to_string())
                })
                .await
                .map_err(|f| g.left_or(f))?;
            let provenance = g
                .face
                .ask(
                    "Where does this come from?",
                    "the developer, during setup",
                    false,
                    &|_: &str| None,
                )
                .await
                .map_err(|f| g.left_or(f))?;
            let remembered = g
                .attempt(
                    "Memory creation",
                    || {
                        g.act(
                            "memory.create",
                            vec![
                                project_id.clone(),
                                "project".into(),
                                content.clone(),
                                provenance.clone(),
                            ],
                            vec![],
                        )
                    },
                    true,
                )
                .await?;
            if let Some(record) = remembered {
                g.ok(&format!(
                    "Remembered {}",
                    s::dim(&format!(
                        "{} · {}",
                        record.get("id").js(),
                        short_hash(record.get("hash"))
                    ))
                ));
                g.push_done("one project memory".into());
            }
        }
    }

    // ── 8 agents ───────────────────────────────────────────────────────────
    g.begin(7, "Coding agents that open a repository directly (Claude Code, Codex, Pi, OpenCode) read AGENTS.md or CLAUDE.md at session start. Onboarding makes AGENTS.md the one instructions file, with a CLAUDE.md that imports it, and adds a Luuna section telling agents to run lu prime; priming prints the tickets, expertise, prompts and intent they work from. Each agent can also load that context itself: Claude Code and Codex through a session-start hook, Pi through an extension and OpenCode through a /luuna-prime command. These repo-local stores live in .luuna/ inside the checkout, separate from the runtime's managed stores.");
    let tools = runner.available();
    let agents = g.answers.clone();
    let codex_wanted = agents.as_ref().is_some_and(|a| a.codex);
    if agents.as_ref().is_some_and(|a| !a.any_agent()) {
        g.note(&format!("Skipped: no --agents given. Onboard them later with {} init --yes --project {project_id} --agents claude,codex,pi,opencode.", g.name));
        g.finish(7, "skipped");
    } else if tools.is_empty() {
        g.warn("The Missions, Atlas and Beacon CLIs are not installed beside Luuna.");
        g.note(&format!("Install them with scripts/install-cli.ps1, then run {} init --project {project_id} to onboard the agents.", g.name));
        if agents.is_some() {
            g.problem("--agents was not carried out: the Missions, Atlas and Beacon CLIs are not installed beside Luuna.");
        }
        g.finish(7, "skipped");
    } else {
        let repositories = view.get("repositories").items().to_vec();
        let mut targets = repositories.clone();
        if repositories.len() > 1 {
            let options: Vec<(String, String, bool)> = repositories
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    (
                        r.get("repository_id").js(),
                        r.get("local_path").js(),
                        i == 0,
                    )
                })
                .collect();
            // `init --yes --agents` onboards every repository of the project.
            let marks = g
                .marks("Onboard agents in which repositories?", &options, |_| {
                    vec![true; options.len()]
                })
                .await?;
            targets = repositories
                .iter()
                .zip(&marks)
                .filter(|(_, m)| **m)
                .map(|(r, _)| r.clone())
                .collect();
        }
        let mut primed = 0;
        for registration in &targets {
            let root = registration.get("local_path").js();
            let root_path = PathBuf::from(&root);
            // AGENTS.md is the one instructions file (ADR 0094): the label names the files the
            // section will go to once it and a pointer CLAUDE.md exist. A path that is not a
            // folder here keeps rule R86's answer for the files as they are.
            let (mut instructions, created) = if root_path.is_dir() {
                let plan = crate::harness::plan(&root_path);
                (
                    crate::harness::predicted_targets(&root_path),
                    plan.agents && plan.pointer && plan.moved.is_none(),
                )
            } else {
                instructions_file(&root_path, &|p: &Path| p.exists())
            };
            g.face.print(&format!(
                "    {}  {root}",
                s::cyan(&registration.get("repository_id").js())
            ));
            let present: Vec<bool> = tools
                .iter()
                .map(|t| root_path.join(t.store).exists())
                .collect();
            for (tool, here) in tools.iter().zip(&present) {
                let store_text = if cfg!(windows) {
                    tool.store.replace('/', "\\")
                } else {
                    tool.store.to_string()
                };
                let _ = store_text;
                g.face.print(&format!(
                    "      {} {} {} {} {}",
                    if *here {
                        s::green("●")
                    } else {
                        s::dim("○")
                    },
                    s::bold(&js::pad_end(tool.brand, 9)),
                    tool.what,
                    s::dim(&format!("({})", tool.engine)),
                    s::dim(&if *here {
                        tool.store.to_string()
                    } else {
                        format!("{} not created", tool.store)
                    })
                ));
            }
            let missing: Vec<_> = tools
                .iter()
                .zip(&present)
                .filter(|(_, here)| !**here)
                .map(|(t, _)| t.clone())
                .collect();
            let mut options: Vec<(String, String, bool, &str)> = Vec::new();
            if !missing.is_empty() {
                options.push((
                    "Create the repo-local stores".into(),
                    format!(
                        "{} · .gitattributes merge rules",
                        missing
                            .iter()
                            .map(|t| t.store)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    true,
                    "init",
                ));
            }
            options.push((
                format!("Add session-start instructions to {instructions}"),
                if created {
                    "creates the file".into()
                } else {
                    "appends marked sections".into()
                },
                true,
                "onboard",
            ));
            if tools.iter().any(|t| t.hooks) {
                options.push((
                    "Install Claude Code hooks".into(),
                    ".claude/settings.json: prime on session start, guard store edits".into(),
                    false,
                    "hooks",
                ));
            }
            options.push((
                "Show what each agent is primed with".into(),
                "read-only".into(),
                true,
                "prime",
            ));
            // Last, so the earlier options keep their places (ADR 0085).
            if tools.iter().any(|t| t.name == "atlas") {
                options.push((
                    "Set up Codex".into(),
                    "AGENTS.md section and .codex/config.toml session hook".into(),
                    false,
                    "codex",
                ));
            } else if codex_wanted {
                g.trouble("--agents codex was not carried out: the Codex integration is Atlas's, and Atlas is not installed beside Luuna.");
            }
            // Pi and OpenCode are written by lu itself and need no component CLI (ADR 0094).
            options.push((
                "Set up Pi".into(),
                format!(
                    "{} loads lu prime into each session",
                    crate::harness::PI_EXTENSION
                ),
                false,
                "pi",
            ));
            options.push((
                "Set up OpenCode".into(),
                format!(
                    "{} adds a /luuna-prime command",
                    crate::harness::OPENCODE_COMMAND
                ),
                false,
                "opencode",
            ));
            let list: Vec<(String, String, bool)> = options
                .iter()
                .map(|(l, h, c, _)| (l.clone(), h.clone(), *c))
                .collect();
            // `init --yes --agents`: stores and instruction sections, Claude Code's hooks for
            // claude, the Codex integration for codex; never the read-only priming preview.
            let marks = g
                .marks(
                    &format!(
                        "Set up the agents in {}",
                        registration.get("repository_id").js()
                    ),
                    &list,
                    |a| {
                        options
                            .iter()
                            .map(|option| match option.3 {
                                "init" | "onboard" => true,
                                "hooks" => a.claude,
                                "codex" => a.codex,
                                "pi" => a.pi,
                                "opencode" => a.opencode,
                                _ => false,
                            })
                            .collect()
                    },
                )
                .await?;
            let wanted: Vec<&str> = options
                .iter()
                .zip(&marks)
                .filter(|(_, m)| **m)
                .map(|(o, _)| o.3)
                .collect();
            let run_all =
                |label: String, list: Vec<crate::components::Component>, args: ArgsFor| {
                    let g = &*g;
                    let root = root.clone();
                    async move {
                        g.face.spin(&label);
                        let mut outcomes = Vec::new();
                        for tool in list {
                            let result = runner.run(tool.name, args(&tool), &root).await;
                            outcomes.push((tool, result));
                        }
                        g.face.spin_stop(None);
                        outcomes
                    }
                };
            let report =
                |g: &Guide<'_>,
                 outcomes: &[(crate::components::Component, crate::components::Outcome)],
                 success: &str| {
                    for (tool, result) in outcomes {
                        if result.code == 0 {
                            g.ok(&format!("{} {success}", tool.brand));
                        } else {
                            let text = if result.stderr.is_empty() {
                                &result.stdout
                            } else {
                                &result.stderr
                            };
                            let last = text
                                .trim()
                                .split('\n')
                                .next_back()
                                .unwrap_or("")
                                .to_string();
                            let line = format!(
                                "{}: {}",
                                tool.brand,
                                if last.is_empty() {
                                    format!("exit {}", result.code)
                                } else {
                                    last
                                }
                            );
                            if g.answers.is_some() {
                                g.trouble(&line);
                            } else {
                                g.warn(&line);
                            }
                        }
                    }
                    outcomes.iter().all(|(_, r)| r.code == 0)
                };
            let fixed = |args: &'static [&'static str]| -> ArgsFor {
                Box::new(move |_| args.iter().map(|a| a.to_string()).collect())
            };
            if wanted.contains(&"init") {
                let outcomes = run_all(
                    "Creating the repo-local stores".into(),
                    missing.clone(),
                    fixed(&["init"]),
                )
                .await;
                report(g, &outcomes, "store created");
            }
            if wanted.contains(&"onboard") {
                match crate::harness::instructions(&root_path) {
                    Ok(plan) => {
                        if let Some(name) = plan.moved {
                            g.ok(&format!("Moved the text of {name} into a new AGENTS.md, the file every agent reads, and made {name} import it"));
                        } else if plan.agents {
                            g.ok("Created AGENTS.md, the instructions file every agent reads");
                        }
                        if plan.pointer {
                            g.ok("Created CLAUDE.md, which imports AGENTS.md for Claude Code");
                        }
                        instructions = instructions_file(&root_path, &|p: &Path| p.exists()).0;
                    }
                    Err(error) if root_path.is_dir() => g.trouble(&format!(
                        "AGENTS.md and CLAUDE.md could not be created in {root}: {error}"
                    )),
                    Err(_) => {}
                }
                let previews = run_all(
                    "Preparing the instructions".into(),
                    tools.iter().filter(|t| t.onboard).cloned().collect(),
                    fixed(&["onboard", "--stdout"]),
                )
                .await;
                let text = previews
                    .iter()
                    .filter(|(_, r)| r.code == 0)
                    .map(|(_, r)| r.stdout.trim().to_string())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                if !text.is_empty() {
                    g.face.panel(&format!("Sections for {instructions}"), &text);
                }
                let failed: Vec<_> = previews
                    .iter()
                    .filter(|(_, r)| r.code != 0)
                    .cloned()
                    .collect();
                if !failed.is_empty() {
                    report(g, &failed, "");
                }
                if !text.is_empty() {
                    let options = [
                        (
                            "Write the sections".to_string(),
                            "marked, so a re-run updates in place".to_string(),
                            true,
                        ),
                        ("Not now".to_string(), String::new(), false),
                    ];
                    if g.pick(
                        &format!("Write them to {instructions}?"),
                        &options,
                        0,
                        |_| true,
                    )
                    .await?
                    {
                        let writable: Vec<_> = tools
                            .iter()
                            .filter(|t| t.onboard)
                            .filter(|t| {
                                previews
                                    .iter()
                                    .any(|(p, r)| p.name == t.name && r.code == 0)
                            })
                            .cloned()
                            .collect();
                        let outcomes = run_all(
                            format!("Writing {instructions}"),
                            writable,
                            fixed(&["onboard"]),
                        )
                        .await;
                        if report(g, &outcomes, &format!("section in {instructions}")) {
                            g.push_done(format!(
                                "{instructions} in {}",
                                registration.get("repository_id").js()
                            ));
                        }
                    }
                }
            }
            if wanted.contains(&"hooks") {
                let outcomes = run_all(
                    "Installing Claude Code hooks".into(),
                    tools.iter().filter(|t| t.hooks).cloned().collect(),
                    fixed(&["setup", "claude"]),
                )
                .await;
                if report(g, &outcomes, "hooks in .claude/settings.json") {
                    g.push_done("Claude Code hooks".into());
                }
            }
            if wanted.contains(&"codex") {
                let outcomes = run_all(
                    "Installing the Codex integration".into(),
                    tools
                        .iter()
                        .filter(|t| t.name == "atlas")
                        .cloned()
                        .collect(),
                    fixed(&["setup", "codex"]),
                )
                .await;
                if report(
                    g,
                    &outcomes,
                    "Codex integration in AGENTS.md and .codex/config.toml",
                ) {
                    g.push_done("Codex integration".into());
                }
            }
            for (kind, name) in [("pi", "Pi"), ("opencode", "OpenCode")] {
                if !wanted.contains(&kind) {
                    continue;
                }
                let (path, result) = if kind == "pi" {
                    (crate::harness::PI_EXTENSION, crate::harness::pi(&root_path))
                } else {
                    (
                        crate::harness::OPENCODE_COMMAND,
                        crate::harness::opencode(&root_path),
                    )
                };
                match result {
                    Ok(crate::harness::Wrote::Kept) => g.warn(&format!(
                        "{path} exists and Luuna did not write it; it was left as it is."
                    )),
                    Ok(wrote) => {
                        g.ok(&format!(
                            "{name} {} {path}",
                            match wrote {
                                crate::harness::Wrote::Created => "set up in",
                                crate::harness::Wrote::Updated => "updated in",
                                _ => "already set up in",
                            }
                        ));
                        g.push_done(format!("{name} integration"));
                    }
                    Err(error) => g.trouble(&format!("{name} was not set up in {root}: {error}")),
                }
            }
            if wanted.contains(&"prime") {
                let outcomes = run_all(
                    "Priming".into(),
                    tools.clone(),
                    Box::new(|t: &crate::components::Component| {
                        t.prime.iter().map(|a| a.to_string()).collect()
                    }),
                )
                .await;
                for (tool, result) in &outcomes {
                    if result.code == 0 && !result.stdout.trim().is_empty() {
                        g.face.panel(
                            &format!("{} primes an agent with", tool.brand),
                            result.stdout.trim(),
                        );
                    } else {
                        let text = if result.stderr.is_empty() {
                            &result.stdout
                        } else {
                            &result.stderr
                        };
                        let last = text
                            .trim()
                            .split('\n')
                            .next_back()
                            .unwrap_or("")
                            .to_string();
                        g.warn(&format!(
                            "{} prime: {}",
                            tool.brand,
                            if last.is_empty() {
                                format!("exit {}", result.code)
                            } else {
                                last
                            }
                        ));
                    }
                }
                primed += 1;
            }
            if !wanted.is_empty() {
                g.note("These files are uncommitted changes in the checkout. Review and commit them when ready (each tool's sync command commits its store).");
            }
        }
        if primed > 0 {
            g.push_done(format!(
                "agents primed in {primed} repositor{}",
                if primed == 1 { "y" } else { "ies" }
            ));
        }
        g.finish(
            7,
            if targets.is_empty() {
                "skipped"
            } else {
                "done"
            },
        );
    }

    // ── 9 ticket ───────────────────────────────────────────────────────────
    g.begin(8, "A ticket states what should change and how to tell it is done. A plan for it is then recorded, approved by its exact hash, and implemented.");
    let accepted_tickets = match exploration.as_mut() {
        Some(found) => explore::review_tickets(g, &project_id, found).await?,
        None => Vec::new(),
    };
    let mut ticket: Option<J> = None;
    let offer = view.get("prerequisites").items().first().cloned();
    if let Some(offer) = &offer {
        g.warn(&format!(
            "Testing setup needed for {}: {}",
            offer.get("repository_id").js(),
            offer.get("reason").js()
        ));
        g.note("Feature plans are refused until it exists. The prerequisite is a testing_setup ticket whose plan proposes the check recipes.");
    }
    let mut options: Vec<(String, String, &str)> = Vec::new();
    if let Some(offer) = &offer {
        options.push((
            format!(
                "Create the testing-setup ticket for {}",
                offer.get("repository_id").js()
            ),
            String::new(),
            "setup",
        ));
    }
    options.push((
        if offer.is_some() {
            "Create a feature ticket anyway"
        } else {
            "Create a ticket"
        }
        .to_string(),
        String::new(),
        "feature",
    ));
    options.push((
        "Skip for now".into(),
        format!("{} create-ticket {project_id} …", g.name),
        "skip",
    ));
    let kind = g
        .pick(
            if offer.is_some() {
                "Open the testing-setup ticket?"
            } else {
                "Open the first ticket?"
            },
            &options,
            0,
            |_| "skip",
        )
        .await?;
    if kind == "skip" {
        if g.answers.is_some() {
            g.note(&format!("init --yes opens no ticket. Open one with {} create-ticket {project_id} --title … --intent … --criterion ….", g.name));
        }
        g.finish(8, "skipped");
    } else {
        let repository_ids: Vec<String> = view
            .get("repositories")
            .items()
            .iter()
            .map(|r| r.get("repository_id").js())
            .collect();
        let repository = if kind == "setup" {
            offer.as_ref().unwrap().get("repository_id").js()
        } else if repository_ids.len() > 1 {
            let choices: Vec<(String, String, String)> = repository_ids
                .iter()
                .map(|id| (id.clone(), String::new(), id.clone()))
                .collect();
            g.face
                .choose("Which repository?", &choices, 0)
                .await
                .map_err(|f| g.left_or(f))?
        } else {
            repository_ids.first().cloned().unwrap_or_default()
        };
        let setup = kind == "setup";
        let title = g
            .face
            .ask(
                "Title",
                &if setup {
                    format!("Establish a testing setup for {repository}")
                } else {
                    String::new()
                },
                false,
                &|v: &str| v.is_empty().then(|| "A ticket needs a title.".to_string()),
            )
            .await
            .map_err(|f| g.left_or(f))?;
        let intent = g.face.ask("Intent: what should change and why", &if setup { format!("Give {repository} required checks that execute its tests, so baselines and validation have evidence.") } else { String::new() }, false, &|v: &str| v.is_empty().then(|| "A ticket needs an intent.".to_string())).await.map_err(|f| g.left_or(f))?;
        let mut criteria: Vec<String> = Vec::new();
        loop {
            let initial = if criteria.is_empty() && setup {
                "The proposed required checks pass and execute at least one test".to_string()
            } else {
                String::new()
            };
            let first = criteria.is_empty();
            let value = g
                .face
                .ask(
                    if first {
                        "Acceptance criterion"
                    } else {
                        "Another criterion"
                    },
                    &initial,
                    !first,
                    &move |text: &str| {
                        (text.is_empty() && first).then(|| {
                            "A ticket needs at least one acceptance criterion.".to_string()
                        })
                    },
                )
                .await
                .map_err(|f| g.left_or(f))?;
            if value.is_empty() {
                break;
            }
            criteria.push(value);
        }
        let mut ticket_flags = vec![
            ("title".to_string(), FlagValue::Str(title.clone())),
            ("intent".to_string(), FlagValue::Str(intent.clone())),
            ("criterion".to_string(), FlagValue::List(criteria.clone())),
            ("repository".to_string(), FlagValue::Str(repository.clone())),
        ];
        if setup {
            ticket_flags.push((
                "purpose".to_string(),
                FlagValue::Str("testing_setup".into()),
            ));
        }
        let created = g
            .attempt(
                "Ticket creation",
                || {
                    g.act(
                        "tickets.create",
                        vec![project_id.clone()],
                        ticket_flags.clone(),
                    )
                },
                true,
            )
            .await?;
        ticket = created;
        match &ticket {
            Some(t) => {
                g.ok(&format!(
                    "Ticket {} r{} {}",
                    s::bold(&t.get("id").js()),
                    t.get("revision").js(),
                    s::dim(&format!("· {}", t.get("source").js()))
                ));
                g.push_done(format!("ticket {}", t.get("id").js()));
                g.finish(8, "done");
            }
            None => g.finish(8, "skipped"),
        }
    }
    if !accepted_tickets.is_empty() {
        g.finish(8, "done");
    }

    // ── done ───────────────────────────────────────────────────────────────
    outcome.ticket = ticket
        .as_ref()
        .map(|t| t.get("id").js())
        .or_else(|| accepted_tickets.first().cloned());
    if let Some(found) = &exploration {
        outcome.exploration = Some(found.summary());
    }
    let manifest = view.get("manifest");
    let title = format!(
        "{} {}  {}",
        s::bold(&view.get("project").get("name").js()),
        s::dim(&format!("({project_id})")),
        if manifest.truthy() {
            format!("manifest r{}", manifest.get("revision").js())
        } else {
            s::yellow("manifest unconfirmed")
        }
    );
    let done = g.done.lock().unwrap().clone();
    let summary = if done.is_empty() {
        "Nothing changed; every step was already in place or skipped.".to_string()
    } else {
        done.join(" · ")
    };
    let mut next = Vec::new();
    match &outcome.ticket {
        Some(id) => next.push((
            format!("{} plan {id}", g.name),
            "record a plan, then approve it by its exact hash".to_string(),
        )),
        None => next.push((
            format!(
                "{} create-ticket {project_id} --title … --intent … --criterion …",
                g.name
            ),
            "open a ticket".to_string(),
        )),
    }
    if let Some(found) = exploration.as_ref().filter(|found| found.any_open()) {
        next.push((
            format!(
                "{} explore proposals {project_id} {}",
                g.name,
                found.short()
            ),
            "the exploration's open proposals".into(),
        ));
    }
    next.push((
        format!("{} home", g.name),
        "what needs your attention".into(),
    ));
    next.push((
        format!("{} board", g.name),
        "tickets by workflow state".into(),
    ));
    next.push((g.name.clone(), "the interactive workbench".into()));
    next.push((format!("{} help", g.name), "every command".into()));
    g.face.finish(title, &summary, next, &g.states, &project_id);
    let problems = g.problems.lock().unwrap().len();
    if g.answers.is_some() && problems > 0 {
        g.face.print("");
        g.warn(&format!(
            "{problems} requested step{} not carried out; see above. Nothing was undone.",
            if problems == 1 { " was" } else { "s were" }
        ));
        return Ok(1);
    }
    Ok(0)
}

/// The guide's face for `init --yes`: its frames as plain text lines, without color, spinners
/// or questions (ADR 0085).
pub struct PlainUi {
    out: std::sync::Mutex<Box<dyn std::io::Write + Send>>,
}

impl PlainUi {
    pub fn new(out: Box<dyn std::io::Write + Send>) -> PlainUi {
        PlainUi {
            out: std::sync::Mutex::new(out),
        }
    }
    fn write(&self, text: &str) {
        use std::io::Write;
        let mut out = self.out.lock().unwrap();
        let _ = writeln!(out, "{}", text.trim_end());
        let _ = out.flush();
    }
}

/// Marked text as plain text: the markers go, and so does anything a terminal would act on.
fn plain(text: &str) -> String {
    crate::guide::parse(text)
        .into_iter()
        .map(|(segment, _)| segment)
        .collect()
}

impl GuideUi for PlainUi {
    fn send(&self, frame: Value) {
        let text = |key: &str| frame.get(key).and_then(Value::as_str).unwrap_or("");
        match frame.get("ui").and_then(Value::as_str).unwrap_or("") {
            "banner" => self.write(
                "Luuna init: set up a project with the Luuna suite, one runtime action at a time",
            ),
            "step" => {
                let index = frame.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                self.write("");
                self.write(&format!(
                    "Step {} of {}: {}",
                    index + 1,
                    STEPS.len(),
                    STEPS.get(index).copied().unwrap_or_default()
                ));
            }
            "line" => self.write(&plain(text("text"))),
            "panel" => {
                self.write(&format!("  {}", plain(text("title"))));
                for line in text("text").lines() {
                    self.write(&format!("    {}", plain(line)));
                }
            }
            "finish" => {
                self.write("");
                self.write(&plain(text("title")));
                self.write(&format!("  {}", plain(text("summary"))));
                self.write("Next:");
                for row in frame
                    .get("next")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let cell = |i: usize| plain(row.get(i).and_then(Value::as_str).unwrap_or(""));
                    self.write(&format!("  {}  {}", cell(0), cell(1)));
                }
            }
            // Spinners only animate; the lines that follow say what happened.
            _ => {}
        }
    }
    fn ask(&self, _kind: &'static str, frame: Value) -> Fut<'_, Result<Value, Failure>> {
        let label = frame
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("a question")
            .to_string();
        Box::pin(async move {
            Err(Failure::Usage(format!(
                "init --yes asks no questions and has no answer for: {label}"
            )))
        })
    }
}

/// `init --yes` (ADR 0085): the guide with the flags' answers, printed as plain text, or with
/// `--json` the text on stderr and one result object on stdout. Returns the exit code: 0 every
/// requested step carried out, 1 a problem, 2 usage, 130 interrupted.
pub async fn unattended(input: &Input, process: &mut crate::cli::Process, program: &str) -> i32 {
    use std::io::Write;
    let answers = match Answers::from_input(input) {
        Ok(answers) => answers,
        Err(message) => {
            let _ = writeln!(process.stderr, "{program} init: {message}");
            return 2;
        }
    };
    let client = match crate::cli::connect(process) {
        Err(code) => return code.into(),
        Ok(Ok(client)) => client,
        Ok(Err(failure)) => {
            let usage = matches!(failure, Failure::Usage(_));
            let message = if usage {
                failure.message()
            } else {
                explain_failure("Connection", &failure)
            };
            let _ = writeln!(process.stderr, "{message}");
            return if usage { 2 } else { 1 };
        }
    };
    let json = input.flag("json").is_some();
    let text = if json {
        std::mem::replace(&mut process.stderr, Box::new(std::io::sink()))
    } else {
        std::mem::replace(&mut process.stdout, Box::new(std::io::sink()))
    };
    let ui = PlainUi::new(text);
    let (controller, signal) = crate::client::Controller::new();
    let interrupt = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            controller.abort();
        }
    });
    let runner = crate::components::ComponentRunner::locate(&crate::components::install_root());
    let cwd = std::env::current_dir().unwrap_or_default();
    let flags: Vec<(String, String)> = ["path", "project"]
        .iter()
        .filter_map(|name| input.text_if(name).map(|value| (name.to_string(), value)))
        .collect();
    let result = prime_unattended(
        &client, &ui, &runner, &answers, &flags, &cwd, signal, program,
    )
    .await;
    interrupt.abort();
    let outcome = result.unwrap_or_else(|failure| {
        let problem = explain_failure("Project setup", &failure);
        ui.write(&format!("  ✖ {problem}"));
        Outcome {
            code: 1,
            problems: vec![problem],
            ..Outcome::default()
        }
    });
    if json {
        let value = json!({
            "guide": "init",
            "code": outcome.code,
            "project": outcome.project,
            "ticket": outcome.ticket,
            "steps": STEPS.iter().zip(&outcome.states).map(|(step, state)| json!({"step": step, "state": state})).collect::<Vec<_>>(),
            "done": outcome.done,
            "problems": outcome.problems,
            "exploration": outcome.exploration,
        });
        let _ = writeln!(process.stdout, "{value}");
        let _ = process.stdout.flush();
    }
    outcome.code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_slugs_follow_the_node_helpers() {
        assert_eq!(slug("My App!"), "my-app");
        assert_eq!(slug("123"), "app");
        assert_eq!(
            basename(if cfg!(windows) {
                r"C:\work\demo\"
            } else {
                "/work/demo/"
            }),
            "demo"
        );
        assert!(is_absolute(if cfg!(windows) { r"C:\x" } else { "/x" }));
        #[cfg(unix)]
        {
            let (cwd, home) = (Path::new("/work"), Some(Path::new("/home/me")));
            assert_eq!(
                typed_path(cwd, home, "  demo "),
                PathBuf::from("/work/demo")
            );
            assert_eq!(
                typed_path(cwd, home, "~/src/app"),
                PathBuf::from("/home/me/src/app")
            );
            assert_eq!(typed_path(cwd, home, "~"), PathBuf::from("/home/me"));
            assert_eq!(
                typed_path(cwd, home, "'/Users/me/My Repo'"),
                PathBuf::from("/Users/me/My Repo")
            );
            assert_eq!(
                typed_path(cwd, home, "/Users/me/My\\ Repo "),
                PathBuf::from("/Users/me/My Repo")
            );
            assert_eq!(
                typed_path(cwd, home, "~other"),
                PathBuf::from("/work/~other")
            );
        }
        let dir = tempfile::tempdir().unwrap();
        for name in ["zeta", "Alpha", ".hidden", "repo"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::create_dir(dir.path().join("repo/.git")).unwrap();
        std::fs::write(dir.path().join("file.txt"), "").unwrap();
        assert_eq!(
            child_folders(dir.path()),
            [
                ("repo".to_string(), true),
                ("Alpha".into(), false),
                ("zeta".into(), false)
            ]
        );
        assert!(!is_absolute("x"));
        assert_eq!(unmarked("a\u{E000}b\u{E001}c\u{E002}"), "abc");
        assert_eq!(s::green("ok"), "\u{E000}green\u{E001}ok\u{E002}");
    }
}
