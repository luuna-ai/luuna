//! `lu prompts library` (ADR 0097): a starter set of useful prompts shipped inside `lu`, which
//! the developer can add to the project's Beacon store, install as slash commands into an agent
//! harness (Claude Code, Codex, Pi, opencode), or export with the project's own prompts into a
//! folder that is a git repository, so every prompt they use can be tracked.
//!
//! It runs in the client on the current folder like a component verb: no runtime and no saved
//! credentials. Beacon is reached only through its own commands (`import`, `list`, `render`);
//! nothing here writes `.luuna/beacon/` directly.
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    path::{Path, PathBuf},
};

/// The starter prompts, by file name. The files live in `crates/luuna-tui/library/prompts/`.
const FILES: &[(&str, &str)] = &[
    (
        "luuna-implement-ticket",
        include_str!("../library/prompts/luuna-implement-ticket.md"),
    ),
    (
        "luuna-new-ticket",
        include_str!("../library/prompts/luuna-new-ticket.md"),
    ),
    (
        "luuna-configure",
        include_str!("../library/prompts/luuna-configure.md"),
    ),
    (
        "plan-feature",
        include_str!("../library/prompts/plan-feature.md"),
    ),
    (
        "review-diff",
        include_str!("../library/prompts/review-diff.md"),
    ),
    (
        "security-review",
        include_str!("../library/prompts/security-review.md"),
    ),
    (
        "debug-failure",
        include_str!("../library/prompts/debug-failure.md"),
    ),
    (
        "write-tests",
        include_str!("../library/prompts/write-tests.md"),
    ),
    (
        "refactor-safely",
        include_str!("../library/prompts/refactor-safely.md"),
    ),
    (
        "explain-code",
        include_str!("../library/prompts/explain-code.md"),
    ),
    ("write-adr", include_str!("../library/prompts/write-adr.md")),
    (
        "commit-message",
        include_str!("../library/prompts/commit-message.md"),
    ),
    (
        "logs-to-tickets",
        include_str!("../library/prompts/logs-to-tickets.md"),
    ),
    (
        "record-learning",
        include_str!("../library/prompts/record-learning.md"),
    ),
];

/// Where a prompt came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Shipped with `lu`.
    Library,
    /// The project's Beacon store.
    Project,
    /// A folder given with `--from` (an export).
    Folder,
}

impl Origin {
    fn label(self) -> &'static str {
        match self {
            Origin::Library => "library",
            Origin::Project => "project",
            Origin::Folder => "folder",
        }
    }
}

/// One prompt: its name, the line harnesses show, the arguments it takes and its body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub name: String,
    pub description: String,
    pub argument_hint: String,
    pub body: String,
    pub origin: Origin,
}

/// A front-matter value without its surrounding quotes; `\"` and `\\` unescaped in double quotes.
fn unquote(value: &str) -> String {
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        let mut out = String::new();
        let mut chars = value[1..value.len() - 1].chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if value.len() >= 2 && value.starts_with('\'') && value.ends_with('\'') {
        return value[1..value.len() - 1].replace("''", "'");
    }
    value.to_owned()
}

/// Splits `---` front matter (flat `key: value` lines) from the body.
fn parse(name: &str, text: &str, origin: Origin) -> Prompt {
    let text = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n");
    let mut description = String::new();
    let mut argument_hint = String::new();
    let mut body = text.as_str();
    if let Some(rest) = text.strip_prefix("---\n") {
        if let Some(end) = rest.find("\n---\n") {
            for line in rest[..end].lines() {
                let Some((key, value)) = line.split_once(':') else {
                    continue;
                };
                let value = unquote(value.trim());
                match key.trim() {
                    "description" => description = value,
                    "argument-hint" => argument_hint = value,
                    _ => {}
                }
            }
            body = &rest[end + 5..];
        }
    }
    let body = body.trim().to_owned();
    if description.is_empty() {
        description = body
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or_default()
            .trim()
            .chars()
            .take(120)
            .collect();
    }
    Prompt {
        name: name.to_owned(),
        description,
        argument_hint,
        body,
        origin,
    }
}

/// The starter prompts, in the order `list` shows them.
pub fn library() -> Vec<Prompt> {
    FILES
        .iter()
        .map(|(name, text)| parse(name, text, Origin::Library))
        .collect()
}

/// Names a harness, a Beacon store and a file name all accept.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// An agent harness that reads Markdown prompt files as slash commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Harness {
    Claude,
    Codex,
    Pi,
    Opencode,
}

pub const HARNESSES: &[(&str, Harness)] = &[
    ("claude", Harness::Claude),
    ("codex", Harness::Codex),
    ("pi", Harness::Pi),
    ("opencode", Harness::Opencode),
];

impl Harness {
    pub fn named(word: &str) -> Option<Harness> {
        HARNESSES
            .iter()
            .find(|(w, _)| w.eq_ignore_ascii_case(word))
            .map(|(_, h)| *h)
    }
    pub fn word(self) -> &'static str {
        HARNESSES.iter().find(|(_, h)| *h == self).unwrap().0
    }
    /// Whether the harness reads project-level prompt files. Codex reads only its home folder.
    pub fn has_project_folder(self) -> bool {
        self != Harness::Codex
    }
    /// The folder its prompt files go to: in the project (`cwd`) or the developer's own (`home`).
    pub fn folder(
        self,
        user: bool,
        cwd: &Path,
        home: &Path,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> PathBuf {
        let set = |name: &str| {
            env(name)
                .filter(|v| !v.trim().is_empty())
                .map(PathBuf::from)
        };
        match (self, user || !self.has_project_folder()) {
            (Harness::Claude, false) => cwd.join(".claude/commands"),
            (Harness::Claude, true) => set("CLAUDE_CONFIG_DIR")
                .unwrap_or_else(|| home.join(".claude"))
                .join("commands"),
            (Harness::Codex, _) => set("CODEX_HOME")
                .unwrap_or_else(|| home.join(".codex"))
                .join("prompts"),
            (Harness::Pi, false) => cwd.join(".pi/prompts"),
            (Harness::Pi, true) => set("PI_CODING_AGENT_DIR")
                .unwrap_or_else(|| home.join(".pi/agent"))
                .join("prompts"),
            (Harness::Opencode, false) => cwd.join(".opencode/commands"),
            (Harness::Opencode, true) => set("XDG_CONFIG_HOME")
                .unwrap_or_else(|| home.join(".config"))
                .join("opencode/commands"),
        }
    }
}

fn yaml_string(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The prompt as a Markdown command file. Every harness reads `description`; Claude Code, Codex
/// and Pi also read `argument-hint`. `$ARGUMENTS`, `$1`… expand in all four.
pub fn render(harness: Option<Harness>, prompt: &Prompt) -> String {
    let mut out = String::from("---\n");
    let _ = writeln!(out, "description: {}", yaml_string(&prompt.description));
    if !prompt.argument_hint.is_empty() && harness != Some(Harness::Opencode) {
        let _ = writeln!(out, "argument-hint: {}", yaml_string(&prompt.argument_hint));
    }
    out.push_str("---\n");
    out.push_str(&prompt.body);
    out.push('\n');
    out
}

/// What writing one file did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wrote {
    Created,
    Updated,
    Unchanged,
    /// The file exists with other content and `--force` was not given.
    KeptLocal,
    Planned,
}

impl Wrote {
    fn label(&self) -> &'static str {
        match self {
            Wrote::Created => "created",
            Wrote::Updated => "replaced",
            Wrote::Unchanged => "unchanged",
            Wrote::KeptLocal => "kept (changed locally; --force replaces it)",
            Wrote::Planned => "would write",
        }
    }
}

/// Writes `text` to `path` unless it is already there; never follows a link.
pub fn write_file(path: &Path, text: &str, force: bool, dry_run: bool) -> std::io::Result<Wrote> {
    write_file_under(path, None, text, force, dry_run)
}

/// Refuses a link at any folder between `base` and `path`: a `.pi/prompts` that links to a
/// private folder must never be written through. Folders above `base` are the developer's own.
fn no_links_below(base: &Path, path: &Path) -> std::io::Result<()> {
    let relative = path.strip_prefix(base).map_err(|_| {
        std::io::Error::other(format!("{} is outside {}", path.display(), base.display()))
    })?;
    let mut at = base.to_path_buf();
    let parts: Vec<_> = relative.components().collect();
    for part in &parts[..parts.len().saturating_sub(1)] {
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(std::io::Error::other(format!(
                    "{} is a link or not a folder; Luuna does not write through links",
                    at.display()
                )))
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// [`write_file`], also refusing links in the folders between `base` and `path`.
pub fn write_file_under(
    path: &Path,
    base: Option<&Path>,
    text: &str,
    force: bool,
    dry_run: bool,
) -> std::io::Result<Wrote> {
    if let Some(base) = base {
        no_links_below(base, path)?;
    }
    write_file_checked(path, text, force, dry_run, base)
}

fn write_file_checked(
    path: &Path,
    text: &str,
    force: bool,
    dry_run: bool,
    base: Option<&Path>,
) -> std::io::Result<Wrote> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            Err(std::io::Error::other(format!(
                "{} is not a regular file; Luuna does not write through links",
                path.display()
            )))
        }
        Ok(_) => {
            let current = std::fs::read_to_string(path).unwrap_or_default();
            if current == text {
                return Ok(Wrote::Unchanged);
            }
            if !force {
                return Ok(Wrote::KeptLocal);
            }
            if dry_run {
                return Ok(Wrote::Planned);
            }
            replace(path, text)?;
            Ok(Wrote::Updated)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if dry_run {
                return Ok(Wrote::Planned);
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // The folders just made, checked again before the file goes in.
            if let Some(base) = base {
                no_links_below(base, path)?;
            }
            replace(path, text)?;
            Ok(Wrote::Created)
        }
        Err(e) => Err(e),
    }
}

/// Replaces `path` through a fresh temporary file beside it, created exclusively under a random
/// name, so a planted file or link at a predictable name is never written through.
fn replace(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("prompt");
    for _ in 0..8 {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
        let suffix: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let temporary = dir.join(format!(".{name}.{suffix}.luuna-tmp"));
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let written = file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .and_then(|()| std::fs::rename(&temporary, path));
        if written.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        return written;
    }
    Err(std::io::Error::other("could not create a temporary file"))
}

/// The Markdown prompts of a folder: its own `*.md` files and those in `prompts/library` and
/// `prompts/project` (the layout `export` writes). README files are skipped.
pub fn read_folder(dir: &Path) -> std::io::Result<Vec<Prompt>> {
    let mut found: BTreeMap<String, Prompt> = BTreeMap::new();
    let mut any = false;
    for sub in [
        dir.to_path_buf(),
        dir.join("prompts/library"),
        dir.join("prompts/project"),
    ] {
        let Ok(entries) = std::fs::read_dir(&sub) else {
            continue;
        };
        any = true;
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if path.extension().and_then(|e| e.to_str()) != Some("md")
                || stem.eq_ignore_ascii_case("readme")
                || !valid_name(stem)
                || !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
            {
                continue;
            }
            let text = std::fs::read_to_string(&path)?;
            found.insert(stem.to_owned(), parse(stem, &text, Origin::Folder));
        }
    }
    if !any {
        return Err(std::io::Error::other(format!(
            "{} is not a folder",
            dir.display()
        )));
    }
    Ok(found.into_values().collect())
}

type Env = BTreeMap<String, String>;

async fn beacon(cwd: &Path, args: &[&str], env: &Env) -> Result<serde_json::Value, String> {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let out = luuna_components::run_beacon_native(cwd, &args, env.clone(), Vec::new())
        .await
        .map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if out.exit_code != 0 {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let error = serde_json::from_str::<serde_json::Value>(&stdout)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| stderr.trim().to_owned());
        return Err(error);
    }
    serde_json::from_str(&stdout).map_err(|e| format!("Beacon answered with unreadable JSON: {e}"))
}

fn has_store(cwd: &Path) -> bool {
    cwd.join(".luuna/beacon").is_dir() || cwd.join(".canopy").is_dir()
}

/// The project's Beacon prompts, each resolved (inheritance and mixins applied) to one body.
pub async fn project_prompts(cwd: &Path, env: &Env) -> Result<Vec<Prompt>, String> {
    if !has_store(cwd) {
        return Ok(Vec::new());
    }
    let listed = beacon(cwd, &["list", "--status", "active", "--json"], env).await?;
    let mut out = Vec::new();
    for item in listed["prompts"].as_array().cloned().unwrap_or_default() {
        let Some(name) = item["name"].as_str().filter(|n| valid_name(n)) else {
            continue;
        };
        let resolved = beacon(cwd, &["render", name, "--json"], env).await?;
        let sections = resolved["sections"].as_array().cloned().unwrap_or_default();
        let single = sections.len() == 1;
        let body = sections
            .iter()
            .map(|s| {
                let text = s["body"].as_str().unwrap_or_default().trim();
                let title = s["name"].as_str().unwrap_or_default();
                if single || title.is_empty() || title == "body" {
                    text.to_owned()
                } else {
                    format!("## {title}\n\n{text}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        let hint = match &resolved["frontmatter"]["argument-hint"] {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Array(items) => format!(
                "[{}]",
                items
                    .iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            _ => String::new(),
        };
        let mut prompt = parse(name, &body, Origin::Project);
        if let Some(d) = item["description"]
            .as_str()
            .filter(|d| !d.trim().is_empty())
        {
            prompt.description = d.trim().to_owned();
        }
        prompt.argument_hint = hint;
        out.push(prompt);
    }
    Ok(out)
}

/// The command's result: exit code, stdout, stderr.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    fn fail(message: impl Into<String>) -> Outcome {
        Outcome {
            code: 1,
            stdout: String::new(),
            stderr: format!("lu prompts library: {}\n", message.into()),
        }
    }
    fn usage(message: impl Into<String>) -> Outcome {
        Outcome {
            code: 2,
            stdout: String::new(),
            stderr: format!(
                "lu prompts library: {}\nRun `lu prompts library --help` for its commands.\n",
                message.into()
            ),
        }
    }
}

/// `lu prompts library --help`.
pub fn page(program: &str) -> String {
    PAGE.replace("{program}", program)
}

const PAGE: &str = "{program} prompts library <command> [options]

  Starter prompts shipped with Luuna: add them to this project's prompt store, install them
  as slash commands in an agent harness, or export every prompt to a git repository.

COMMANDS
  list                          The starter prompts (--project adds this project's own)
  show <name>                   Print one starter prompt
  add [names...] [--all]        Import starter prompts into .luuna/beacon/ (existing names are kept)
  install <harness> [names...]  Write prompts as slash commands: claude, codex, pi or opencode
  export <folder>               Write every prompt to a folder you can track in git

OPTIONS
  --all            Every starter prompt (install and export default to all of them)
  --project        Also include this project's Beacon prompts, resolved (list, install, export)
  --from <folder>  Install from an exported folder instead of the starter set
  --user           install: your own harness folder instead of this project's
  --force          Replace files that were changed locally
  --dry-run        Show what would be written; write nothing
  --git            export: run git init in the folder when it is not a repository
  --commit         export: also commit the folder's changes (implies --git)
  --json           Machine-readable output

HARNESS FOLDERS
  claude    .claude/commands/    (--user: ~/.claude/commands/)
  pi        .pi/prompts/         (--user: ~/.pi/agent/prompts/)
  opencode  .opencode/commands/  (--user: ~/.config/opencode/commands/)
  codex     ~/.codex/prompts/    (Codex reads prompts only from its home and now prefers skills)

EXAMPLES
  {program} prompts library add --all
  {program} prompts library install claude review-diff debug-failure
  {program} prompts library install pi --project
  {program} prompts library export ~/src/my-prompts --project --commit
  {program} prompts library install opencode --from ~/src/my-prompts

Runs in this client on the current folder. No runtime needed.
";

struct Parsed {
    words: Vec<String>,
    flags: Vec<String>,
    from: Option<String>,
}

fn split(args: &[String]) -> Result<Parsed, String> {
    let mut words = Vec::new();
    let mut flags = Vec::new();
    let mut from = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--from" => {
                from = Some(args.get(i + 1).cloned().ok_or("--from needs a folder")?);
                i += 1;
            }
            "--all" | "--project" | "--user" | "--force" | "--dry-run" | "--git" | "--commit"
            | "--json" | "--help" | "-h" => flags.push(a.clone()),
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            _ => words.push(a.clone()),
        }
        i += 1;
    }
    Ok(Parsed { words, flags, from })
}

fn pick(all: Vec<Prompt>, names: &[String]) -> Result<Vec<Prompt>, String> {
    if names.is_empty() {
        return Ok(all);
    }
    names
        .iter()
        .map(|n| {
            all.iter().find(|p| &p.name == n).cloned().ok_or_else(|| {
                format!("no prompt named {n}. See them with: lu prompts library list")
            })
        })
        .collect()
}

fn home(env: &Env) -> PathBuf {
    env.get("HOME")
        .or_else(|| env.get("USERPROFILE"))
        .filter(|h| !h.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn table(rows: &[(String, Wrote)]) -> String {
    let width = rows.iter().map(|(p, _)| p.len()).max().unwrap_or(0);
    rows.iter()
        .map(|(p, w)| format!("  {p:width$}  {}\n", w.label()))
        .collect()
}

fn rows_json(rows: &[(String, Wrote)]) -> serde_json::Value {
    serde_json::Value::Array(
        rows.iter()
            .map(|(p, w)| serde_json::json!({"path": p, "result": format!("{w:?}").to_lowercase()}))
            .collect(),
    )
}

/// Runs `lu prompts library <args>` in `cwd`.
pub async fn run_in(cwd: &Path, args: &[String], env: &Env) -> Outcome {
    // The command map names the component's verb word first (`library list`).
    let args = match args.first() {
        Some(first) if first == "library" => &args[1..],
        _ => args,
    };
    let parsed = match split(args) {
        Ok(p) => p,
        Err(e) => return Outcome::usage(e),
    };
    let flag = |f: &str| parsed.flags.iter().any(|x| x == f);
    let json = flag("--json");
    let Some(command) = parsed.words.first().cloned() else {
        return Outcome {
            code: if flag("--help") || flag("-h") { 0 } else { 2 },
            stdout: page("lu"),
            stderr: String::new(),
        };
    };
    if flag("--help") || flag("-h") {
        return Outcome {
            code: 0,
            stdout: page("lu"),
            stderr: String::new(),
        };
    }
    let names = &parsed.words[1..];
    let ok = |stdout: String| Outcome {
        code: 0,
        stdout,
        stderr: String::new(),
    };
    // The prompts a command works on: the starter set or an exported folder, plus the project's.
    let source = |names: &[String]| {
        let from = parsed.from.clone();
        let names = names.to_vec();
        let with_project = flag("--project");
        async move {
            let mut all = match &from {
                Some(dir) => read_folder(&cwd.join(dir)).map_err(|e| e.to_string())?,
                None => library(),
            };
            if with_project {
                for p in project_prompts(cwd, env).await? {
                    all.retain(|q| q.name != p.name);
                    all.push(p);
                }
            }
            pick(all, &names)
        }
    };
    match command.as_str() {
        "list" => {
            let prompts = match source(&[]).await {
                Ok(p) => p,
                Err(e) => return Outcome::fail(e),
            };
            if json {
                let items: Vec<_> = prompts
                    .iter()
                    .map(|p| serde_json::json!({"name": p.name, "description": p.description, "argument_hint": p.argument_hint, "origin": p.origin.label()}))
                    .collect();
                return ok(format!("{}\n", serde_json::json!({"prompts": items})));
            }
            let width = prompts.iter().map(|p| p.name.len()).max().unwrap_or(0);
            let mut out = String::new();
            for p in &prompts {
                let origin = if p.origin == Origin::Library {
                    String::new()
                } else {
                    format!(" ({})", p.origin.label())
                };
                let _ = writeln!(out, "  {:width$}  {}{origin}", p.name, p.description);
            }
            let _ = writeln!(
                out,
                "\n{} prompts. Add them with: lu prompts library add --all · install with: lu prompts library install <claude|codex|pi|opencode>",
                prompts.len()
            );
            ok(out)
        }
        "show" => {
            let [name] = names else {
                return Outcome::usage("show takes one prompt name");
            };
            match source(std::slice::from_ref(name)).await {
                Ok(p) if json => ok(format!(
                    "{}\n",
                    serde_json::json!({"name": p[0].name, "description": p[0].description, "argument_hint": p[0].argument_hint, "body": p[0].body})
                )),
                Ok(p) => ok(render(None, &p[0])),
                Err(e) => Outcome::fail(e),
            }
        }
        "add" => {
            if !has_store(cwd) {
                return Outcome::fail(
                    "this folder has no prompt store. Create it with: lu prompts init",
                );
            }
            if names.is_empty() && !flag("--all") {
                return Outcome::usage("name the prompts to add, or give --all");
            }
            let chosen = match pick(library(), names) {
                Ok(p) => p,
                Err(e) => return Outcome::fail(e),
            };
            let existing: Vec<String> = match beacon(cwd, &["list", "--json"], env).await {
                Ok(v) => v["prompts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p["name"].as_str().map(str::to_owned))
                    .collect(),
                Err(e) => return Outcome::fail(e),
            };
            let scratch = match tempfile_dir() {
                Ok(d) => d,
                Err(e) => return Outcome::fail(e.to_string()),
            };
            let mut added = Vec::new();
            let mut kept = Vec::new();
            for p in chosen {
                if existing.contains(&p.name) {
                    kept.push(p.name);
                    continue;
                }
                if flag("--dry-run") {
                    added.push(p.name);
                    continue;
                }
                let file = scratch.join(format!("{}.md", p.name));
                if let Err(e) = std::fs::write(&file, render(Some(Harness::Claude), &p)) {
                    return Outcome::fail(e.to_string());
                }
                let path = file.to_string_lossy().into_owned();
                if let Err(e) = beacon(
                    cwd,
                    &[
                        "import",
                        &path,
                        "--name",
                        &p.name,
                        "--no-split",
                        "--tag",
                        "library",
                        "--json",
                    ],
                    env,
                )
                .await
                {
                    let _ = std::fs::remove_dir_all(&scratch);
                    return Outcome::fail(format!("importing {}: {e}", p.name));
                }
                added.push(p.name);
            }
            let _ = std::fs::remove_dir_all(&scratch);
            if json {
                return ok(format!(
                    "{}\n",
                    serde_json::json!({"added": added, "kept": kept, "dry_run": flag("--dry-run")})
                ));
            }
            let mut out = String::new();
            let verb = if flag("--dry-run") {
                "Would add"
            } else {
                "Added"
            };
            let _ = writeln!(
                out,
                "{verb} {} prompt(s) to .luuna/beacon/: {}",
                added.len(),
                added.join(", ")
            );
            if !kept.is_empty() {
                let _ = writeln!(
                    out,
                    "Kept {} existing prompt(s) with the same name: {}",
                    kept.len(),
                    kept.join(", ")
                );
            }
            if !added.is_empty() && !flag("--dry-run") {
                out.push_str(
                    "Change one with lu prompts update <name>; track them with lu prompts sync.\n",
                );
            }
            ok(out)
        }
        "install" => {
            let Some(harness) = names.first().and_then(|h| Harness::named(h)) else {
                return Outcome::usage(format!(
                    "install needs a harness: {}",
                    HARNESSES
                        .iter()
                        .map(|(w, _)| *w)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            };
            let prompts = match source(&names[1..]).await {
                Ok(p) => p,
                Err(e) => return Outcome::fail(e),
            };
            let lookup = |name: &str| env.get(name).cloned();
            let folder = harness.folder(flag("--user"), cwd, &home(env), &lookup);
            let mut rows = Vec::new();
            for p in &prompts {
                let path = folder.join(format!("{}.md", p.name));
                // A project folder comes from the repository, so a link inside it is refused;
                // the developer's own harness folders (--user) may be links they made.
                let base = folder.starts_with(cwd).then_some(cwd);
                match write_file_under(
                    &path,
                    base,
                    &render(Some(harness), p),
                    flag("--force"),
                    flag("--dry-run"),
                ) {
                    Ok(w) => rows.push((path.display().to_string(), w)),
                    Err(e) => return Outcome::fail(e.to_string()),
                }
            }
            if json {
                return ok(format!(
                    "{}\n",
                    serde_json::json!({"harness": harness.word(), "folder": folder.display().to_string(), "files": rows_json(&rows)})
                ));
            }
            let mut out = format!(
                "{} prompt(s) for {} in {}\n",
                prompts.len(),
                harness.word(),
                folder.display()
            );
            out.push_str(&table(&rows));
            let invoke = match harness {
                Harness::Codex => "Type /prompts:<name> in Codex. Codex now prefers skills; these still work as custom prompts.",
                Harness::Claude => "Type /<name> in Claude Code.",
                Harness::Pi => "Type /<name> in Pi (project prompts load once you trust the project).",
                Harness::Opencode => "Type /<name> in opencode.",
            };
            let _ = writeln!(out, "{invoke}");
            ok(out)
        }
        "export" => {
            let [dir] = names else {
                return Outcome::usage("export takes one folder");
            };
            let root = cwd.join(dir);
            let prompts = match source(&[]).await {
                Ok(p) => p,
                Err(e) => return Outcome::fail(e),
            };
            let dry = flag("--dry-run");
            let mut rows = Vec::new();
            for p in &prompts {
                let sub = if p.origin == Origin::Project {
                    "project"
                } else {
                    "library"
                };
                let path = root
                    .join("prompts")
                    .join(sub)
                    .join(format!("{}.md", p.name));
                match write_file_under(&path, Some(&root), &render(None, p), flag("--force"), dry) {
                    Ok(w) => rows.push((path.display().to_string(), w)),
                    Err(e) => return Outcome::fail(e.to_string()),
                }
            }
            let readme = root.join("README.md");
            if !readme.exists() {
                match write_file(&readme, README, false, dry) {
                    Ok(w) => rows.push((readme.display().to_string(), w)),
                    Err(e) => return Outcome::fail(e.to_string()),
                }
            }
            let mut notes = Vec::new();
            if (flag("--git") || flag("--commit")) && !dry {
                if !root.join(".git").exists() {
                    match git(&root, &["init", "-q"]) {
                        Ok(_) => notes.push("Initialized a git repository.".to_owned()),
                        Err(e) => return Outcome::fail(format!("git init: {e}")),
                    }
                }
                if flag("--commit") {
                    if let Err(e) = git(&root, &["add", "--", "prompts", "README.md"]) {
                        return Outcome::fail(format!("git add: {e}"));
                    }
                    // Only the exported paths: anything else already staged stays staged.
                    let paths = ["--", "prompts", "README.md"];
                    let mut diff = vec!["diff", "--cached", "--name-only"];
                    diff.extend(paths);
                    let staged = git(&root, &diff).unwrap_or_default();
                    if staged.trim().is_empty() {
                        notes.push("Nothing new to commit.".to_owned());
                    } else {
                        let mut commit =
                            vec!["commit", "-q", "--only", "-m", "Update prompts from Luuna"];
                        commit.extend(paths);
                        match git(&root, &commit) {
                            Ok(_) => notes.push("Committed the changes.".to_owned()),
                            Err(e) => return Outcome::fail(format!("git commit: {e}")),
                        }
                    }
                }
            }
            if json {
                return ok(format!(
                    "{}\n",
                    serde_json::json!({"folder": root.display().to_string(), "files": rows_json(&rows), "notes": notes})
                ));
            }
            let mut out = format!(
                "{} prompt(s) exported to {}\n",
                prompts.len(),
                root.display()
            );
            out.push_str(&table(&rows));
            for n in notes {
                let _ = writeln!(out, "{n}");
            }
            let _ = writeln!(
                out,
                "Install them anywhere with: lu prompts library install <harness> --from {}",
                root.display()
            );
            ok(out)
        }
        other => Outcome::usage(format!("unknown command {other}")),
    }
}

const README: &str = "# Prompts\n\n\
Prompts exported by `lu prompts library export`.\n\n\
- `prompts/library/`: Luuna's starter prompts.\n\
- `prompts/project/`: a project's own Beacon prompts, resolved, when exported with `--project`.\n\n\
Each file is Markdown with `description` and `argument-hint` front matter; `$ARGUMENTS`, `$1`…\n\
expand to what you type after the command. Install them into an agent harness with:\n\n\
```\nlu prompts library install <claude|codex|pi|opencode> --from <this folder>\n```\n\n\
Re-run the export to refresh them; files you changed here are kept unless you pass `--force`.\n";

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

fn tempfile_dir() -> std::io::Result<PathBuf> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
    let name: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let dir = std::env::temp_dir().join(format!("luuna-library-{name}"));
    std::fs::create_dir(&dir)?;
    Ok(dir)
}

/// `lu prompts library …` on the process's own folder and streams.
pub async fn run(args: &[String]) -> i32 {
    let cwd = std::env::current_dir().unwrap_or_default();
    let env: Env = std::env::vars()
        .filter(|(k, _)| {
            !k.eq_ignore_ascii_case("LUUNA_API_TOKEN") && !k.eq_ignore_ascii_case("LUUNA_URL")
        })
        .collect();
    let out = run_in(&cwd, args, &env).await;
    print!("{}", out.stdout);
    eprint!("{}", out.stderr);
    out.code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(home: &Path) -> Env {
        [("HOME".to_owned(), home.display().to_string())].into()
    }
    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn every_starter_prompt_has_a_valid_name_a_description_and_a_body() {
        let all = library();
        assert!(all.len() >= 10);
        for p in &all {
            assert!(valid_name(&p.name), "{}", p.name);
            assert!(
                !p.description.is_empty() && p.description.len() <= 120,
                "{}",
                p.name
            );
            assert!(
                !p.body.is_empty() && !p.body.starts_with("---"),
                "{}",
                p.name
            );
        }
        let mut names: Vec<_> = all.iter().map(|p| &p.name).collect();
        names.dedup();
        assert_eq!(names.len(), all.len());
    }

    #[test]
    fn harness_folders_follow_each_harness() {
        let cwd = Path::new("/r");
        let home = Path::new("/h");
        let none = |_: &str| None;
        let f = |h: Harness, user| h.folder(user, cwd, home, &none);
        assert_eq!(f(Harness::Claude, false), Path::new("/r/.claude/commands"));
        assert_eq!(f(Harness::Claude, true), Path::new("/h/.claude/commands"));
        assert_eq!(f(Harness::Pi, false), Path::new("/r/.pi/prompts"));
        assert_eq!(f(Harness::Pi, true), Path::new("/h/.pi/agent/prompts"));
        assert_eq!(
            f(Harness::Opencode, false),
            Path::new("/r/.opencode/commands")
        );
        assert_eq!(
            f(Harness::Opencode, true),
            Path::new("/h/.config/opencode/commands")
        );
        assert_eq!(f(Harness::Codex, false), Path::new("/h/.codex/prompts"));
        let codex_home = |n: &str| (n == "CODEX_HOME").then(|| "/c".to_owned());
        assert_eq!(
            Harness::Codex.folder(false, cwd, home, &codex_home),
            Path::new("/c/prompts")
        );
    }

    #[test]
    fn rendering_keeps_the_body_and_quotes_the_front_matter() {
        let p = parse(
            "x",
            "---\ndescription: Say \"hi\"\nargument-hint: \"<a>\"\n---\nBody $ARGUMENTS\n",
            Origin::Library,
        );
        let text = render(Some(Harness::Claude), &p);
        assert!(text.starts_with("---\ndescription: \"Say \\\"hi\\\"\"\nargument-hint: \"<a>\"\n---\nBody $ARGUMENTS\n"), "{text}");
        assert!(!render(Some(Harness::Opencode), &p).contains("argument-hint"));
        assert_eq!(parse("x", &text, Origin::Folder).body, "Body $ARGUMENTS");
    }

    #[tokio::test]
    async fn install_writes_once_keeps_local_edits_and_force_replaces_them() {
        let dir = tempfile::tempdir().unwrap();
        let e = env(dir.path());
        let out = run_in(dir.path(), &args("install claude review-diff"), &e).await;
        assert_eq!(out.code, 0, "{}", out.stderr);
        let file = dir.path().join(".claude/commands/review-diff.md");
        assert!(std::fs::read_to_string(&file)
            .unwrap()
            .contains("independent reviewer"));
        std::fs::write(&file, "mine").unwrap();
        let again = run_in(dir.path(), &args("install claude review-diff"), &e).await;
        assert!(again.stdout.contains("kept"), "{}", again.stdout);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");
        run_in(dir.path(), &args("install claude review-diff --force"), &e).await;
        assert_ne!(std::fs::read_to_string(&file).unwrap(), "mine");
        let codex = run_in(dir.path(), &args("install codex --user"), &e).await;
        assert_eq!(codex.code, 0);
        assert_eq!(
            std::fs::read_dir(dir.path().join(".codex/prompts"))
                .unwrap()
                .count(),
            library().len()
        );
        let bad = run_in(dir.path(), &args("install vim"), &e).await;
        assert_eq!(bad.code, 2);
    }

    #[cfg(unix)]
    #[test]
    fn replacing_a_prompt_never_writes_through_a_planted_link() {
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("secret");
        std::fs::write(&secret, "keep").unwrap();
        let file = dir.path().join("p.md");
        std::fs::write(&file, "old").unwrap();
        std::os::unix::fs::symlink(&secret, dir.path().join("p.md.luuna-tmp")).unwrap();
        assert_eq!(
            write_file(&file, "new", true, false).unwrap(),
            Wrote::Updated
        );
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "keep");
        assert!(!std::fs::symlink_metadata(&file)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        let link = dir.path().join("l.md");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        assert!(write_file(&link, "x", true, false).is_err());
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "keep");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_project_prompt_folder_that_links_elsewhere_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let e = env(dir.path());
        let private = dir.path().join("private-prompts");
        std::fs::create_dir(&private).unwrap();
        std::fs::write(private.join("review-diff.md"), "mine").unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".pi")).unwrap();
        std::os::unix::fs::symlink(&private, repo.join(".pi/prompts")).unwrap();
        let out = run_in(&repo, &args("install pi review-diff --force"), &e).await;
        assert_eq!(out.code, 1, "{}", out.stdout);
        assert!(out.stderr.contains("link"), "{}", out.stderr);
        assert_eq!(
            std::fs::read_to_string(private.join("review-diff.md")).unwrap(),
            "mine"
        );
        // The developer's own folder (--user) may be a link they made.
        std::fs::create_dir_all(dir.path().join(".pi")).unwrap();
        std::os::unix::fs::symlink(&private, dir.path().join(".pi/agent")).unwrap();
        let user = run_in(&repo, &args("install pi write-tests --user"), &e).await;
        assert_eq!(user.code, 0, "{}", user.stderr);
        assert!(private.join("prompts/write-tests.md").is_file());
    }

    #[tokio::test]
    async fn export_commit_leaves_unrelated_staged_work_alone() {
        let dir = tempfile::tempdir().unwrap();
        let e = env(dir.path());
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        git(&out, &["init", "-q"]).unwrap();
        git(&out, &["config", "user.email", "t@example.com"]).unwrap();
        git(&out, &["config", "user.name", "t"]).unwrap();
        std::fs::write(out.join("unrelated.txt"), "wip").unwrap();
        git(&out, &["add", "unrelated.txt"]).unwrap();
        let done = run_in(dir.path(), &args("export out --commit"), &e).await;
        assert_eq!(done.code, 0, "{}", done.stderr);
        let committed = git(&out, &["show", "--name-only", "--format=", "HEAD"]).unwrap();
        assert!(committed.contains("prompts/library/review-diff.md"));
        assert!(!committed.contains("unrelated.txt"), "{committed}");
        let staged = git(&out, &["diff", "--cached", "--name-only"]).unwrap();
        assert_eq!(staged.trim(), "unrelated.txt");
    }

    #[tokio::test]
    async fn add_imports_into_beacon_and_export_round_trips_through_a_git_folder() {
        let dir = tempfile::tempdir().unwrap();
        let e = env(dir.path());
        let refused = run_in(dir.path(), &args("add --all"), &e).await;
        assert_eq!(refused.code, 1);
        assert!(refused.stderr.contains("lu prompts init"));
        let init = beacon(dir.path(), &["init", "--json"], &e).await;
        assert!(init.is_ok(), "{init:?}");
        let added = run_in(dir.path(), &args("add review-diff write-tests"), &e).await;
        assert_eq!(added.code, 0, "{}", added.stderr);
        let again = run_in(dir.path(), &args("add review-diff"), &e).await;
        assert!(again.stdout.contains("Kept 1"), "{}", again.stdout);
        let project = project_prompts(dir.path(), &e).await.unwrap();
        assert_eq!(project.len(), 2);
        let review = project.iter().find(|p| p.name == "review-diff").unwrap();
        assert_eq!(
            review.body,
            library()
                .iter()
                .find(|p| p.name == "review-diff")
                .unwrap()
                .body
        );
        assert_eq!(review.argument_hint, "[base ref or focus]");

        let out = run_in(dir.path(), &args("export out --project --git"), &e).await;
        assert_eq!(out.code, 0, "{}", out.stderr);
        assert!(dir.path().join("out/.git").exists());
        assert!(dir
            .path()
            .join("out/prompts/project/review-diff.md")
            .is_file());
        assert!(dir
            .path()
            .join("out/prompts/library/debug-failure.md")
            .is_file());
        assert!(dir.path().join("out/README.md").is_file());
        let back = read_folder(&dir.path().join("out")).unwrap();
        assert_eq!(back.len(), library().len());
        let from = run_in(dir.path(), &args("install pi --from out review-diff"), &e).await;
        assert_eq!(from.code, 0, "{}", from.stderr);
        assert!(dir.path().join(".pi/prompts/review-diff.md").is_file());
    }
}
