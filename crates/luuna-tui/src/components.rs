//! Native component commands for the terminal guide.
//! Atlas, Beacon, Missions and Intent use compiled Rust libraries.
//! All command environments exclude the runtime connection URL and token.
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Component {
    pub name: &'static str,
    pub brand: &'static str,
    pub store: &'static str,
    pub what: &'static str,
    pub prime: &'static [&'static str],
    pub hooks: bool,
    /// Whether it writes a section into CLAUDE.md or AGENTS.md (`onboard`). Intent reaches
    /// agents through its session-start hook instead.
    pub onboard: bool,
}

pub const COMPONENTS: [Component; 4] = [
    Component {
        name: "missions",
        brand: "Missions",
        store: ".luuna/missions",
        what: "tickets and plans",
        prime: &["prime", "--compact"],
        hooks: true,
        onboard: true,
    },
    Component {
        name: "atlas",
        brand: "Atlas",
        store: ".luuna/atlas",
        what: "expertise and memory",
        prime: &["prime"],
        hooks: true,
        onboard: true,
    },
    Component {
        name: "beacon",
        brand: "Beacon",
        store: ".luuna/beacon",
        what: "versioned prompts",
        prime: &["prime", "--compact"],
        hooks: false,
        onboard: true,
    },
    Component {
        name: "intent",
        brand: "Intent",
        store: ".luuna/roots",
        what: "why the project exists",
        prime: &["prime"],
        hooks: true,
        onboard: false,
    },
];

/// The Luuna root this binary belongs to: the checkout (a development build under target/) or the
/// directory the packaged executable sits in.
pub fn install_root() -> PathBuf {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok().or(Some(p)));
    let directory = exe
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut candidate = Some(directory.as_path());
    for _ in 0..5 {
        let Some(dir) = candidate else { break };
        if dir
            .join("crates")
            .join("luuna-tui")
            .join("Cargo.toml")
            .is_file()
        {
            return dir.to_path_buf();
        }
        candidate = dir.parent();
    }
    directory
}

/// The result of one component run.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// What the guide needs of the component CLIs (a real runner, or a scripted one in tests).
pub trait Runner: Send + Sync {
    fn available(&self) -> Vec<Component>;
    fn run<'a>(
        &'a self,
        name: &'a str,
        args: Vec<String>,
        cwd: &'a str,
    ) -> crate::commands::Fut<'a, Outcome>;
}

/// The real runner over the located CLIs.
pub struct ComponentRunner;
impl ComponentRunner {
    pub fn locate(_root: &Path) -> ComponentRunner {
        ComponentRunner
    }
}

/// Removes SGR and other CSI sequences from component output.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            while chars.peek().is_some_and(|n| ('0'..='?').contains(n)) {
                chars.next();
            }
            while chars.peek().is_some_and(|n| (' '..='/').contains(n)) {
                chars.next();
            }
            if chars.peek().is_some_and(|n| ('@'..='~').contains(n)) {
                chars.next();
            }
            continue;
        }
        out.push(c);
    }
    out
}

impl Runner for ComponentRunner {
    fn available(&self) -> Vec<Component> {
        COMPONENTS.to_vec()
    }
    fn run<'a>(
        &'a self,
        name: &'a str,
        args: Vec<String>,
        cwd: &'a str,
    ) -> crate::commands::Fut<'a, Outcome> {
        Box::pin(async move {
            let env = std::env::vars()
                .filter(|(k, _)| {
                    !k.eq_ignore_ascii_case("LUUNA_API_TOKEN")
                        && !k.eq_ignore_ascii_case("LUUNA_URL")
                })
                .chain([
                    ("NO_COLOR".into(), "1".into()),
                    ("FORCE_COLOR".into(), "0".into()),
                ])
                .collect();
            let result = match name {
                "missions" => {
                    luuna_components::run_missions_native(Path::new(cwd), &args, env, Vec::new())
                        .await
                        .map(|o| (o.exit_code, o.stdout, o.stderr))
                }
                "atlas" => {
                    luuna_components::run_atlas_native(Path::new(cwd), &args, env, Vec::new())
                        .await
                        .map(|o| (o.exit_code, o.stdout.into_bytes(), o.stderr.into_bytes()))
                }
                "beacon" => {
                    luuna_components::run_beacon_native(Path::new(cwd), &args, env, Vec::new())
                        .await
                        .map(|o| (o.exit_code, o.stdout, o.stderr))
                }
                "intent" => {
                    let cwd = PathBuf::from(cwd);
                    return tokio::task::spawn_blocking(move || run_intent_captured(&cwd, &args))
                        .await
                        .unwrap_or_else(|error| Outcome {
                            code: 1,
                            stdout: String::new(),
                            stderr: format!("{error}\n"),
                        });
                }
                _ => {
                    return Outcome {
                        code: 127,
                        stdout: String::new(),
                        stderr: format!("Unknown component: {name}"),
                    }
                }
            };
            match result {
                Ok((code, stdout, stderr)) => Outcome {
                    code,
                    stdout: strip_ansi(&String::from_utf8_lossy(&stdout)),
                    stderr: strip_ansi(&String::from_utf8_lossy(&stderr)),
                },
                Err(error) => Outcome {
                    code: 1,
                    stdout: String::new(),
                    stderr: format!("{error}\n"),
                },
            }
        })
    }
}

/// The agent instructions file each `onboard` writes, chosen as the components choose it.
pub fn instructions_file(repository: &Path, exists: &dyn Fn(&Path) -> bool) -> (String, bool) {
    for name in ["CLAUDE.md", ".claude/CLAUDE.md", "AGENTS.md"] {
        if exists(&repository.join(name)) {
            return (
                if cfg!(windows) {
                    name.replace('/', "\\")
                } else {
                    name.to_string()
                },
                false,
            );
        }
    }
    ("CLAUDE.md".into(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_colour_codes_are_stripped() {
        assert_eq!(strip_ansi("\u{1b}[32mok\u{1b}[0m"), "ok");
    }
}

#[cfg(test)]
mod native_missions_tests {
    use super::*;
    #[tokio::test]
    async fn missing_install_still_exposes_native_missions() {
        let root = tempfile::tempdir().unwrap();
        let runner = ComponentRunner::locate(root.path());
        assert!(runner.available().iter().any(|c| c.name == "missions"));
        let cwd = root.path().to_str().unwrap();
        let init = runner.run("missions", vec!["init".into()], cwd).await;
        assert_eq!(init.code, 0, "{}", init.stderr);
        let prime = runner
            .run("missions", vec!["prime".into(), "--compact".into()], cwd)
            .await;
        assert_eq!(prime.code, 0, "{}", prime.stderr);
        assert!(!prime.stdout.is_empty());
    }
}

#[cfg(test)]
mod native_all_tests {
    use super::*;
    #[tokio::test]
    async fn empty_install_runs_every_native_component() {
        let dir = tempfile::tempdir().unwrap();
        let runner = ComponentRunner::locate(dir.path());
        assert_eq!(runner.available().len(), 4);
        for (name, store) in [
            ("atlas", "atlas"),
            ("beacon", "beacon"),
            ("missions", "missions"),
            ("intent", "roots"),
        ] {
            let result = runner
                .run(name, vec!["init".into()], dir.path().to_str().unwrap())
                .await;
            assert_eq!(result.code, 0, "{name}: {}", result.stderr);
            assert!(dir
                .path()
                .join(format!(".luuna/{store}/config.yaml"))
                .is_file());
        }
    }
}

/// The group that replaced a removed component name (ADR 0078), for a message saying so.
pub fn removed_name(name: &str) -> Option<&'static str> {
    #[cfg(windows)]
    let normalized = name.to_ascii_lowercase();
    #[cfg(windows)]
    let name = normalized.as_str();
    match name {
        "luuna-missions" | "missions" | "lms" | "lm" | "seeds" => Some("tickets"),
        "luuna-atlas" | "atlas" | "lat" | "la" | "mulch" => Some("memory"),
        "luuna-beacon" | "lbc" | "beacon" | "lb" | "canopy" => Some("prompts"),
        "luuna-roots" | "lrt" | "roots" => Some("intent"),
        _ => None,
    }
}

/// Whether a removed name is one an installed agent hook may still call (`luuna-missions
/// guard`, `luuna-atlas hook`): those fail with status 1, which agents treat as a non-blocking
/// hook error, never 2, which Claude Code reads as "block this tool call" (ADR 0078).
pub fn hook_program(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "luuna-missions" | "luuna-atlas" | "luuna-beacon" | "lbc" | "luuna-roots"
    )
}

/// Native CLI streams preserve bytes, stderr and exit status, including piped stdin.
pub async fn dispatch(name: &str, args: &[String]) -> i32 {
    use std::io::{IsTerminal, Read, Write};
    if name == "intent" {
        return run_intent(args).await;
    }
    let result = async {
        let mut input = Vec::new();
        if !std::io::stdin().is_terminal() {
            std::io::stdin()
                .take(4 * 1024 * 1024 + 1)
                .read_to_end(&mut input)?;
        }
        let cwd = std::env::current_dir()?;
        let env = std::env::vars()
            .filter(|(k, _)| {
                !k.eq_ignore_ascii_case("LUUNA_API_TOKEN") && !k.eq_ignore_ascii_case("LUUNA_URL")
            })
            .collect();
        let args = if args.is_empty() {
            vec!["--help".into()]
        } else {
            args.to_vec()
        };
        let out = match name {
            "atlas" => luuna_components::run_atlas_native(&cwd, &args, env, input)
                .await
                .map(|o| (o.exit_code, o.stdout.into_bytes(), o.stderr.into_bytes())),
            "beacon" => luuna_components::run_beacon_native(&cwd, &args, env, input)
                .await
                .map(|o| (o.exit_code, o.stdout, o.stderr)),
            "missions" => luuna_components::run_missions_native(&cwd, &args, env, input)
                .await
                .map(|o| (o.exit_code, o.stdout, o.stderr)),
            _ => return Err(std::io::Error::other("Unknown component")),
        }
        .map_err(std::io::Error::other)?;
        std::io::stdout().write_all(&out.1)?;
        std::io::stderr().write_all(&out.2)?;
        Ok::<_, std::io::Error>(out.0)
    }
    .await;
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("Luuna component: {error}");
            1
        }
    }
}

/// The environment a component command sees: this process's, without the runtime connection.
fn component_environment() -> std::collections::BTreeMap<String, String> {
    std::env::vars()
        .filter(|(k, _)| {
            !k.eq_ignore_ascii_case("LUUNA_API_TOKEN") && !k.eq_ignore_ascii_case("LUUNA_URL")
        })
        .collect()
}

/// `lu intent <verb>` (ADR 0080): the Intent commands run in this process on the real terminal,
/// because plant, think, flow, adopt and tend open an editor or an interactive session. The
/// streams, the working directory and the exit status are the process's own.
async fn run_intent(args: &[String]) -> i32 {
    let args = if args.is_empty() {
        vec!["--help".to_string()]
    } else {
        args.to_vec()
    };
    let env = component_environment();
    tokio::task::spawn_blocking(move || {
        let mut io = luuna_intent_cli::io::ProcessIo::from_process().with_environment(env);
        luuna_intent_cli::run_cli(&args, &mut io)
    })
    .await
    .unwrap_or_else(|error| {
        eprintln!("Luuna intent: {error}");
        1
    })
}

/// One Intent command with captured output, for the guide: no terminal, empty stdin.
fn run_intent_captured(cwd: &Path, args: &[String]) -> Outcome {
    let mut io = luuna_intent_cli::io::MemoryIo::new(cwd);
    io.env = component_environment();
    io.env.insert("NO_COLOR".into(), "1".into());
    io.stdin_is_tty = false;
    io.stdout_is_tty = false;
    let code = luuna_intent_cli::run_cli(args, &mut io);
    Outcome {
        code,
        stdout: strip_ansi(&io.stdout),
        stderr: strip_ansi(&io.stderr),
    }
}

/// The `lu <group> <verb> --help` page of a component verb (ADR 0076): the component's own
/// options and subcommands under a usage line that names the lu verb. The component's help is
/// read in a scratch folder, so asking for help never touches a store.
pub async fn verb_page(
    program: &str,
    group: &crate::map::Group,
    verb: &crate::map::Verb,
    sub: &[String],
) -> String {
    let crate::map::Target::Component {
        component, head, ..
    } = verb.target
    else {
        return String::new();
    };
    let mut args: Vec<String> = head.iter().map(|s| s.to_string()).collect();
    args.extend(sub.iter().cloned());
    args.push("--help".into());
    let scratch = std::env::temp_dir();
    if component == "intent" {
        // Intent's own help already names `lu intent <verb>` (ADR 0080). Its usage and summary
        // lines give way to the map's, as every component page's do; its description and
        // options follow.
        let help = run_intent_captured(&scratch, &args);
        let mut out = crate::map::component_page(program, group, verb, sub, "");
        let body: Vec<&str> = help
            .stdout
            .lines()
            .skip_while(|l| l.starts_with("Usage: ") || l.trim().is_empty())
            .skip_while(|l| !l.trim().is_empty())
            .collect();
        let body = body.join("\n");
        let body = body.trim();
        if !body.is_empty() {
            let at = out.find("\nRuns ").unwrap_or(out.len());
            out.insert_str(
                at,
                &format!(
                    "\n{}\n",
                    body.replace("lu intent ", &format!("{program} intent "))
                ),
            );
        }
        return out;
    }
    let help = ComponentRunner
        .run(component, args, &scratch.to_string_lossy())
        .await;
    crate::map::component_page(program, group, verb, sub, &help.stdout)
}

/// The subcommand words a `--help` asks about: the words after the verb that come before the
/// first option and before `--` (`lu tickets dep add --help` asks about `add`).
pub fn help_subcommand(after_verb: &[String]) -> Vec<String> {
    after_verb
        .iter()
        .take_while(|w| !w.starts_with('-'))
        .cloned()
        .collect()
}
