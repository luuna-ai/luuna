//! Native component commands for the terminal guide.
//! Atlas, Beacon, Missions and Intent use compiled Rust libraries.
//! All command environments exclude the runtime connection URL and token. Intent's, which every
//! process Intent starts receives, also excludes Luuna's other credentials (`intent_environment`).
use std::collections::BTreeMap;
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

/// The agent instructions files each `onboard` writes, chosen as the components choose them
/// (rule R86, ADR 0086): their names joined with " and ", and whether the first one is created.
pub fn instructions_file(repository: &Path, exists: &dyn Fn(&Path) -> bool) -> (String, bool) {
    let targets =
        crate::agent_onboarding::targets(repository, exists, &|p: &Path| std::fs::read(p));
    let created = !exists(&crate::agent_onboarding::join(repository, targets.write[0]));
    let names: Vec<String> = targets
        .write
        .iter()
        .map(|name| {
            if cfg!(windows) {
                name.replace('/', "\\")
            } else {
                name.to_string()
            }
        })
        .collect();
    (names.join(" and "), created)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_colour_codes_are_stripped() {
        assert_eq!(strip_ansi("\u{1b}[32mok\u{1b}[0m"), "ok");
    }

    #[test]
    fn intent_environment_leaves_luuna_credentials_out() {
        let secret = "test-secret-intent-env-scrub";
        let luuna = [
            "LUUNA_API_TOKEN",
            "luuna_api_token",
            "LUUNA_URL",
            "LUUNA_GITHUB_TOKEN",
            "LUUNA_PI_AUTH_FILE",
            "LUUNA_PI_ANTHROPIC_API_KEY",
            "LUUNA_PI_COMMAND",
            "LUUNA_PI_ARGS_JSON",
            "Luuna_Pi_Future_Setting",
        ];
        let providers = ["ANTHROPIC_API_KEY", "OPENROUTER_API_KEY"];
        let rest = [
            ("PATH", "/usr/bin:/bin"),
            ("HOME", "/home/someone"),
            ("TERM", "xterm-256color"),
            ("TMUX", "/tmp/tmux-1/default,1,0"),
            ("TMUX_PANE", "%3"),
            ("ZELLIJ_SESSION_NAME", "work"),
            ("DISPLAY", ":0"),
            ("GIT_CONFIG_GLOBAL", "/home/someone/.gitconfig"),
            ("LUUNA_ROOTS_USER", "human:someone"),
            ("ROOTS_SESSION", "session"),
            ("VISUAL", "vi"),
            ("LUUNA_DATA_DIR", "/home/someone/.luuna"),
        ];
        let vars = || {
            luuna
                .iter()
                .chain(&providers)
                .map(|name| (name.to_string(), secret.to_string()))
                .chain(rest.iter().map(|(k, v)| (k.to_string(), v.to_string())))
                .collect::<Vec<_>>()
        };

        let env = intent_environment(vars());
        for name in luuna {
            assert!(!env.contains_key(name), "{name} reached Intent");
        }
        for name in providers {
            assert_eq!(env.get(name).map(String::as_str), Some(secret), "{name}");
        }
        for (name, value) in rest {
            assert_eq!(env.get(name).map(String::as_str), Some(value), "{name}");
        }
        assert_eq!(env.len(), providers.len() + rest.len());

        let mut loaded = vars();
        loaded.push(("LUUNA_PRIVATE_SETTINGS_LOADED".into(), "1".into()));
        let env = intent_environment(loaded);
        for name in luuna.iter().chain(&["LUUNA_PRIVATE_SETTINGS_LOADED"]) {
            assert!(!env.contains_key(*name), "{name} reached Intent");
        }
        for name in providers {
            assert_eq!(env.get(name).map(String::as_str), Some(secret), "{name}");
        }
        for (name, value) in rest {
            assert_eq!(env.get(name).map(String::as_str), Some(value), "{name}");
        }
        assert_eq!(env.len(), providers.len() + rest.len());
    }

    #[test]
    fn intent_environment_drops_only_the_provider_keys_lu_injected() {
        let secret = "test-secret-intent-env-scrub";
        let vars = |marker: bool, list: &str| {
            let mut vars = vec![
                ("ANTHROPIC_API_KEY".to_owned(), "shell-anthropic".to_owned()),
                ("OPENROUTER_API_KEY".to_owned(), secret.to_owned()),
                ("OPENAI_API_KEY".to_owned(), secret.to_owned()),
                ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
                (PRIVATE_SETTINGS_NAMES.to_owned(), list.to_owned()),
            ];
            if marker {
                vars.push(("LUUNA_PRIVATE_SETTINGS_LOADED".to_owned(), "1".to_owned()));
            }
            vars
        };
        let list = " OPENROUTER_API_KEY,openai_api_key,PATH,,";
        for marker in [true, false] {
            let env = intent_environment(vars(marker, list));
            let names: Vec<&str> = env.keys().map(String::as_str).collect();
            assert_eq!(names, ["ANTHROPIC_API_KEY", "PATH"], "marker {marker}");
            assert_eq!(env["ANTHROPIC_API_KEY"], "shell-anthropic");
            assert_eq!(env["PATH"], "/usr/bin:/bin");
        }

        let env = intent_environment(vars(true, "PATH"));
        let names: Vec<&str> = env.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "ANTHROPIC_API_KEY",
                "OPENAI_API_KEY",
                "OPENROUTER_API_KEY",
                "PATH"
            ]
        );
    }

    #[test]
    fn injected_key_names_lists_only_saved_keys_the_shell_left_unset() {
        let saved: BTreeMap<String, String> = [
            "ANTHROPIC_API_KEY",
            "OPENROUTER_API_KEY",
            "LUUNA_GITHUB_TOKEN",
            "LUUNA_API_TOKEN",
            "LUUNA_DATA_DIR",
        ]
        .into_iter()
        .map(|name| {
            (
                name.to_owned(),
                format!("test-secret-intent-env-scrub-{name}"),
            )
        })
        .collect();
        assert_eq!(
            injected_key_names(&saved, |name| name != "ANTHROPIC_API_KEY").as_deref(),
            Some("OPENROUTER_API_KEY,LUUNA_GITHUB_TOKEN")
        );
        assert_eq!(injected_key_names(&saved, |_| false), None);
        let token = BTreeMap::from([(
            "LUUNA_API_TOKEN".to_owned(),
            "test-secret-intent-env-scrub-token".to_owned(),
        )]);
        assert_eq!(injected_key_names(&token, |_| true), None);
    }

    #[test]
    fn intent_environment_drops_every_secret_the_private_settings_can_hold() {
        let not_secret = [
            "LUUNA_DATA_DIR",
            "LUUNA_COMPONENTS_ROOT",
            "LUUNA_BUN",
            crate::credentials::KEYCHAIN_NAMES,
        ];
        let settings: Vec<&str> = crate::setup::settings_names().collect();
        for name in not_secret {
            assert!(settings.contains(&name), "{name} is no longer a setting");
        }
        let saved: BTreeMap<String, String> = settings
            .iter()
            .map(|name| {
                let value = if not_secret.contains(name) {
                    "not-secret".to_owned()
                } else {
                    format!("test-secret-intent-env-scrub-{name}")
                };
                (name.to_string(), value)
            })
            .collect();
        let list = injected_key_names(&saved, |_| true).expect("saved provider keys");
        let vars = saved.into_iter().chain([
            ("LUUNA_PRIVATE_SETTINGS_LOADED".to_owned(), "1".to_owned()),
            (PRIVATE_SETTINGS_NAMES.to_owned(), list),
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ]);

        let env = intent_environment(vars);
        let names: Vec<&str> = env.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "LUUNA_BUN",
                "LUUNA_COMPONENTS_ROOT",
                "LUUNA_DATA_DIR",
                "LUUNA_KEYCHAIN_NAMES",
                "PATH"
            ]
        );
        for (name, value) in &env {
            assert!(!value.contains("test-secret"), "{name} carries a secret");
        }
    }

    #[test]
    fn instructions_file_follows_rule_r86() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let exists = |p: &Path| p.exists();
        let missing = root.join("absent");
        assert_eq!(
            instructions_file(&missing, &exists),
            ("CLAUDE.md".into(), true)
        );
        assert_eq!(instructions_file(root, &exists), ("CLAUDE.md".into(), true));
        std::fs::write(root.join("AGENTS.md"), "# Agents\n").unwrap();
        assert_eq!(
            instructions_file(root, &exists),
            ("AGENTS.md".into(), false)
        );
        std::fs::write(root.join("CLAUDE.md"), "# Claude\n").unwrap();
        assert_eq!(
            instructions_file(root, &exists),
            ("CLAUDE.md and AGENTS.md".into(), false)
        );
        std::fs::write(root.join("CLAUDE.md"), "@AGENTS.md\n").unwrap();
        assert_eq!(
            instructions_file(root, &exists),
            ("AGENTS.md".into(), false)
        );
        std::fs::remove_file(root.join("AGENTS.md")).unwrap();
        assert_eq!(instructions_file(root, &exists), ("AGENTS.md".into(), true));
    }

    #[test]
    fn only_the_verbs_that_read_stdin_wait_for_it() {
        let yes: &[(&str, &[&str])] = &[
            ("missions", &["guard"]),
            ("atlas", &["hook"]),
            (
                "atlas",
                &["record", "d", "--type", "convention", "--stdin", "--json"],
            ),
            ("missions", &["plan", "submit", "x", "--plan", "-"]),
            ("missions", &["plan", "submit", "x", "--plan=-", "--json"]),
            ("atlas", &["delete-domain", "d"]),
            ("atlas", &["compact", "--auto"]),
        ];
        let no: &[(&str, &[&str])] = &[
            ("atlas", &["setup", "codex", "--check"]),
            ("atlas", &["status"]),
            ("atlas", &["prime"]),
            ("atlas", &["record", "d", "--type", "convention", "content"]),
            ("atlas", &["record", "d", "--", "--stdin"]),
            ("missions", &["plan", "submit", "x", "--plan", "plan.json"]),
            ("missions", &["plan", "show", "x"]),
            ("missions", &["ready"]),
            ("missions", &["prime", "--compact"]),
            ("atlas", &["guard"]),
            ("missions", &["hook"]),
            ("beacon", &["list"]),
            ("beacon", &["import", "-"]),
            ("atlas", &["delete-domain", "d", "--yes"]),
            ("atlas", &["delete-domain", "d", "--dry-run"]),
            ("atlas", &["delete-domain", "d", "--json"]),
            ("atlas", &["compact", "--analyze"]),
            ("atlas", &["compact", "--auto", "--analyze"]),
            ("atlas", &["compact", "--auto", "--yes"]),
            ("atlas", &["compact", "--auto", "--dry-run"]),
            ("atlas", &["compact", "--apply", "--records", "a,b"]),
            ("atlas", &["--help"]),
            ("missions", &[]),
        ];
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for (c, a) in yes {
            assert!(reads_stdin(c, &argv(a)), "{c} {a:?} should read stdin");
        }
        for (c, a) in no {
            assert!(!reads_stdin(c, &argv(a)), "{c} {a:?} must not read stdin");
        }
    }

    #[test]
    fn every_verb_documented_as_reading_stdin_reads_it() {
        use crate::map::{component_argv, Target, GROUPS};
        let mut found = 0;
        for group in GROUPS {
            for verb in group.verbs {
                if let Target::Component {
                    component,
                    head,
                    tail,
                } = &verb.target
                {
                    if verb.summary.contains("stdin") {
                        found += 1;
                        assert!(
                            reads_stdin(component, &component_argv(head, tail, &[])),
                            "{} documents stdin but reads none",
                            verb.word
                        );
                    }
                }
            }
        }
        assert!(found >= 2, "found {found}");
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

/// One byte past the components' 4 MiB input limit, so oversized input is refused, never cut.
const STDIN_LIMIT: u64 = 4 * 1024 * 1024 + 1;

/// Whether a component command reads its standard input. Only these wait for piped input; every
/// other command runs with empty input, so a caller whose stdin is an open pipe that never closes
/// (an agent tool, a task runner, an editor task) cannot hang it.
pub fn reads_stdin(component: &str, args: &[String]) -> bool {
    let options = &args[..args.iter().position(|a| a == "--").unwrap_or(args.len())];
    let has = |flag: &str| options.iter().any(|a| a == flag);
    // delete-domain and compact --auto ask "(y/N)" and read the answer unless one of these skips it.
    let asks = !has("--yes") && !has("--dry-run") && !has("--json");
    match (component, options.first().map(String::as_str)) {
        ("missions", Some("guard")) | ("atlas", Some("hook")) => true,
        ("missions", Some("plan")) => {
            options.get(1).is_some_and(|s| s == "submit")
                && (has("--plan=-") || options.windows(2).any(|w| w[0] == "--plan" && w[1] == "-"))
        }
        ("atlas", Some("record")) => has("--stdin"),
        ("atlas", Some("delete-domain")) => asks,
        ("atlas", Some("compact")) => asks && has("--auto") && !has("--analyze"),
        _ => false,
    }
}

/// Native CLI streams preserve bytes, stderr and exit status; piped stdin reaches only the
/// commands that read it (`reads_stdin`).
pub async fn dispatch(name: &str, args: &[String]) -> i32 {
    use std::io::{IsTerminal, Read, Write};
    if name == "intent" {
        return run_intent(args).await;
    }
    let result = async {
        let args = if args.is_empty() {
            vec!["--help".into()]
        } else {
            args.to_vec()
        };
        let mut input = Vec::new();
        if reads_stdin(name, &args) && !std::io::stdin().is_terminal() {
            std::io::stdin().take(STDIN_LIMIT).read_to_end(&mut input)?;
        }
        let cwd = std::env::current_dir()?;
        let env = std::env::vars()
            .filter(|(k, _)| {
                !k.eq_ignore_ascii_case("LUUNA_API_TOKEN") && !k.eq_ignore_ascii_case("LUUNA_URL")
            })
            .collect();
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

/// Set by a `lu` that relaunches with its private settings: the names, never the values, of the
/// provider keys that relaunch set from the settings, comma-separated. [`intent_environment`]
/// drops exactly those keys, so the processes Intent starts keep the keys the user's own shell
/// exported.
pub const PRIVATE_SETTINGS_NAMES: &str = "LUUNA_PRIVATE_SETTINGS_NAMES";

/// Luuna's own credentials and connection, which no process Intent starts needs. The settings
/// marker and the names list go with them, so a `lu` that an agent command starts loads its own
/// settings instead of trusting a marker for credentials that were removed.
const LUUNA_CREDENTIALS: [&str; 6] = [
    "LUUNA_API_TOKEN",
    "LUUNA_URL",
    "LUUNA_GITHUB_TOKEN",
    "LUUNA_PI_AUTH_FILE",
    "LUUNA_PRIVATE_SETTINGS_LOADED",
    PRIVATE_SETTINGS_NAMES,
];

/// Every `LUUNA_PI_*` variable configures Luuna's Pi (its command, its arguments, its auth file,
/// the provider-key aliases Pi accepts), and no process Intent starts needs one.
const PI_PREFIX: &str = "LUUNA_PI_";

/// The names, never the values, of the provider keys a relaunch sets from the saved settings
/// `saved`: the [`crate::credentials::NAMES`] entries, in that order, that `saved` holds and the
/// shell leaves unset (`unset`; `main` passes [`crate::setup::unset`], as its relaunch loop
/// does), joined by commas. `None` when there are none, so no empty list is ever set.
pub fn injected_key_names(
    saved: &BTreeMap<String, String>,
    unset: impl Fn(&str) -> bool,
) -> Option<String> {
    let names: Vec<&str> = crate::credentials::NAMES
        .iter()
        .copied()
        .filter(|name| saved.contains_key(*name) && unset(name))
        .collect();
    (!names.is_empty()).then(|| names.join(","))
}

/// The environment Intent sees and hands to every process it starts (git, the editor, a split
/// pane, an agent command): `vars` without Luuna's credentials. Intent reads only
/// `LUUNA_ROOTS_USER` and `LUUNA_ROOTS_AGENT`, and none of its children needs a Luuna
/// credential or Pi setting.
///
/// Always dropped: [`LUUNA_CREDENTIALS`] and every name that starts with [`PI_PREFIX`]. A
/// provider key ([`crate::credentials::NAMES`]) is dropped only when [`PRIVATE_SETTINGS_NAMES`]
/// names it, because `lu` set it from its private settings when it relaunched. A key the user's
/// own shell exported stays, because an agent command (`claude -p`, `codex exec`) may need it.
/// The settings marker alone cannot tell the two apart: a relaunched `lu` hands the marker to
/// every process it starts, and the shell's keys travel with it, while on macOS saved keys
/// usually live in the keychain, whose values reach only the runtime. A stale list only drops
/// more. Names compare without regard to case, as the other component filters do.
fn intent_environment(
    vars: impl IntoIterator<Item = (String, String)>,
) -> BTreeMap<String, String> {
    let vars: Vec<(String, String)> = vars.into_iter().collect();
    let injected: Vec<String> = vars
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case(PRIVATE_SETTINGS_NAMES))
        .flat_map(|(_, list)| list.split(','))
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect();
    let is = |name: &str, list: &[&str]| list.iter().any(|item| name.eq_ignore_ascii_case(item));
    vars.into_iter()
        .filter(|(name, _)| {
            let pi = name
                .get(..PI_PREFIX.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PI_PREFIX));
            let loaded = is(name, crate::credentials::NAMES)
                && injected.iter().any(|item| name.eq_ignore_ascii_case(item));
            !(is(name, &LUUNA_CREDENTIALS) || pi || loaded)
        })
        .collect()
}

/// The environment an Intent command sees: this process's, without Luuna's credentials.
fn component_environment() -> BTreeMap<String, String> {
    intent_environment(std::env::vars())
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
