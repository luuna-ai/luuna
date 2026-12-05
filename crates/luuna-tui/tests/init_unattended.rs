//! `lu init --yes` (ADR 0085): the guide's flow with its answers taken from flags, against a
//! mock runtime. Unanswered steps change nothing, each answered step runs the cataloged action
//! the interactive guide runs, refusals are skipped or stop the run with exit code 1, the Codex
//! integration is offered in both modes, and the binary runs its private setup without a
//! terminal, skipping only the hidden provider-key prompt. Nothing here reaches a real runtime,
//! the developer's settings or the keychain.
mod support;
use luuna_tui::cli::parse_arguments;
use luuna_tui::client::{Client, Controller, Signal};
use luuna_tui::commands::{Fut, Input};
use luuna_tui::components::{Component, ComponentRunner, Outcome, Runner, COMPONENTS};
use luuna_tui::failures::Failure;
use luuna_tui::help::help_command;
use luuna_tui::prime::{prime, prime_unattended, unattended_answers, Answers, GuideUi};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::{json, serve, status, Mock, Reply, Request};

const HASH: &str = "sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const PROVIDER_KEYS: [&str; 8] = [
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "MISTRAL_API_KEY",
    "GROQ_API_KEY",
    "XAI_API_KEY",
    "OPENROUTER_API_KEY",
];

fn input(args: &[&str]) -> Input {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    parse_arguments(&args, help_command("init")).unwrap()
}

fn answers(args: &[&str]) -> Result<Answers, String> {
    Answers::from_input(&input(args))
}

/// A temporary folder named `demo` (so the defaults are `demo`), and its path as the guide
/// sends it.
fn checkout() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("demo");
    std::fs::create_dir(&root).unwrap();
    let text = root.to_string_lossy().into_owned();
    (dir, text)
}

#[derive(Clone, Copy, Default)]
struct Refuse {
    registration: bool,
    manifest: bool,
}

/// A runtime with one project to register, as guide_flow's, at `root`.
fn runtime(root: &str, refuse: Refuse) -> Mock {
    let root = root.to_string();
    let state = Arc::new(Mutex::new((false, 0)));
    serve(move |request: &Request| -> Reply {
        let mut state = state.lock().unwrap();
        let view = json!({"project":{"id":"demo","name":"demo","revision": if state.0 {1} else {0}},"repositories":[{"project_id":"demo","repository_id":"demo","local_path":root,"observation":{"branch":"main","head_commit":"abc123","identity":{"remote":"git@example.com:demo.git"},"dirty":{"staged":0,"unstaged":0,"untracked":0}}}],"manifest": if state.0 { json!({"revision":1,"hash":HASH}) } else { Value::Null },"discovery":null});
        let manifest = json!({"schema_version":"1","id":"demo","name":"demo","revision":1,"repositories":[{"id":"demo","remote":"git@example.com:demo.git","default_branch":"main","profiles":["node"],"execution":"native","checks":[{"id":"unit","executable":"npm","args":["test"],"required":true,"timeout_seconds":600,"capabilities":[]}]}],"relationships":[],"policy":{"approval":"plan","publish":"automatic_pr","merge":"human"}});
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/api/v1/health" | "/health") => {
                json(json!({"status":"ok","pi_version":"1.3.0","native_execution":true}))
            }
            ("GET", "/api/v1/doctor" | "/doctor") => json(json!({"ok":true,"items":[]})),
            ("GET", "/api/v1/projects") => json(json!([])),
            ("POST", "/api/v1/projects") if refuse.registration => status(
                409,
                r#"{"error":"repository demo is already registered elsewhere"}"#,
            ),
            ("POST", "/api/v1/projects") | ("GET", "/api/v1/projects/demo") => json(view),
            ("POST", "/api/v1/projects/demo/discover") => json(
                json!({"id":"d1","repositories":[{"repository_id":"demo","profiles":["node"],"proposed_checks":[{"check":manifest["repositories"][0]["checks"][0],"confidence":"observed","evidence":["package.json"]}]}],"proposed_manifest":manifest,"manifest_problems":[],"questions":[]}),
            ),
            ("PUT", "/api/v1/projects/demo/manifest") if refuse.manifest => {
                status(409, r#"{"error":"manifest revision changed"}"#)
            }
            ("PUT", "/api/v1/projects/demo/manifest") => {
                state.0 = true;
                json(
                    json!({"project":{"id":"demo","name":"demo","revision":1},"repositories":view["repositories"],"manifest":{"revision":1,"hash":HASH}}),
                )
            }
            ("POST", "/api/v1/projects/demo/baselines") => {
                json(json!({"id":"run-b","state":"queued"}))
            }
            ("GET", "/api/v1/runs/run-b") => {
                state.1 += 1;
                json(json!({"id":"run-b","state":"completed"}))
            }
            ("GET", "/api/v1/projects/demo/baselines") => json(
                json!([{"run_id":"run-b","status":"passed","manifest_revision":1,"required_checks":["unit","tests"],"results":[{"recipe_id":"unit","status":"passed","exit_code":0,"tests_detected":4}]}]),
            ),
            ("GET", "/api/v1/projects/demo/components") => json(json!({"enabled":false})),
            ("POST", "/api/v1/projects/demo/components") => {
                json(json!({"enabled":true,"workspace_path":"/data/components/projects/demo"}))
            }
            _ => status(404, r#"{"error":"not served by this mock"}"#),
        }
    })
}

fn calls(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .map(|r| format!("{} {}", r.method, r.path))
        .collect()
}

fn body(requests: &[Request], method: &str, path: &str) -> Value {
    requests
        .iter()
        .find(|r| r.method == method && r.path == path)
        .unwrap_or_else(|| panic!("no {method} {path} in {:?}", calls(requests)))
        .json()
}

/// The face of `init --yes` in these tests: it keeps the frames and fails on any question.
#[derive(Default)]
struct NoQuestions {
    frames: Mutex<Vec<Value>>,
}

impl NoQuestions {
    fn lines(&self) -> String {
        self.frames
            .lock()
            .unwrap()
            .iter()
            .filter_map(|f| f["text"].as_str().map(plain))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// A marked line (U+E000 style U+E001 text U+E002) as its text.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut style = false;
    for c in text.chars() {
        match c {
            '\u{E000}' => style = true,
            '\u{E001}' => style = false,
            '\u{E002}' => {}
            c if !style => out.push(c),
            _ => {}
        }
    }
    out
}

impl GuideUi for NoQuestions {
    fn send(&self, frame: Value) {
        self.frames.lock().unwrap().push(frame);
    }
    fn ask(&self, _kind: &'static str, frame: Value) -> Fut<'_, Result<Value, Failure>> {
        panic!("init --yes asked a question: {frame}");
    }
}

/// Component CLIs that record each run and answer like the real ones, in `root` only.
struct FakeComponents {
    root: String,
    runs: Mutex<Vec<String>>,
}

impl FakeComponents {
    fn new(root: &str) -> FakeComponents {
        FakeComponents {
            root: root.to_string(),
            runs: Mutex::new(Vec::new()),
        }
    }
    fn runs(&self) -> Vec<String> {
        self.runs.lock().unwrap().clone()
    }
}

impl Runner for FakeComponents {
    fn available(&self) -> Vec<Component> {
        COMPONENTS.to_vec()
    }
    fn run<'a>(&'a self, name: &'a str, args: Vec<String>, cwd: &'a str) -> Fut<'a, Outcome> {
        Box::pin(async move {
            assert_eq!(cwd, self.root, "components run in the checkout");
            self.runs
                .lock()
                .unwrap()
                .push(format!("{name} {}", args.join(" ")));
            let stdout = match args[0].as_str() {
                "onboard" => format!("<!-- luuna-{name}:start -->\n## {name}\nRun lu {name} prime.\n<!-- luuna-{name}:end -->\n"),
                _ => String::new(),
            };
            Outcome {
                code: 0,
                stdout,
                stderr: String::new(),
            }
        })
    }
}

async fn unattended(
    mock: &Mock,
    ui: &NoQuestions,
    runner: &dyn Runner,
    args: &[&str],
    root: &str,
) -> luuna_tui::prime::Outcome {
    let client = Client::new(&mock.url(), "init-yes-test-token").unwrap();
    let flags = vec![("path".to_string(), root.to_string())];
    prime_unattended(
        &client,
        ui,
        runner,
        &answers(args).unwrap(),
        &flags,
        Path::new(root),
        Signal::never(),
        "lu",
    )
    .await
    .unwrap()
}

#[test]
fn answers_parse_and_refuse_bad_flags() {
    assert_eq!(answers(&[]).unwrap(), Answers::default());
    assert_eq!(
        answers(&[
            "--name",
            " Demo App ",
            "--repository-id",
            "demo",
            "--check",
            "cargo test --workspace",
            "--check",
            "npm test",
            "--confirm-manifest",
            "--baseline",
            "run",
            "--suite",
            "enable",
            "--agents",
            "claude, codex, pi,OpenCode",
            "--ticket",
            "skip",
        ])
        .unwrap(),
        Answers {
            name: Some("Demo App".into()),
            repository_id: Some("demo".into()),
            checks: vec!["cargo test --workspace".into(), "npm test".into()],
            confirm_manifest: true,
            explore: false,
            baseline: true,
            suite: true,
            claude: true,
            codex: true,
            pi: true,
            opencode: true,
        }
    );
    assert_eq!(
        answers(&["--baseline", "skip", "--suite", "skip", "--agents", "none"]).unwrap(),
        Answers::default()
    );
    let codex = answers(&["--agents", "codex"]).unwrap();
    assert!(codex.codex && !codex.claude && !codex.pi && !codex.opencode);
    let pi = answers(&["--agents", "pi"]).unwrap();
    assert!(pi.pi && pi.any_agent() && !pi.claude && !pi.opencode);
    for (args, named) in [
        (vec!["--baseline", "maybe"], "--baseline"),
        (vec!["--suite", "on"], "--suite"),
        (vec!["--agents", "cursor"], "--agents"),
        (vec!["--agents", "claude,none"], "--agents"),
        (vec!["--ticket", "create"], "--ticket"),
        (vec!["--check", "npm test"], "--confirm-manifest"),
        (vec!["--check", " ", "--confirm-manifest"], "--check"),
        (vec!["--project", "demo", "--name", "x"], "--project"),
        (
            vec!["--project", "demo", "--repository-id", "x"],
            "--project",
        ),
        (vec!["--repository-id", "Demo App"], "--repository-id"),
        (vec!["--name", "  "], "--name"),
        (vec!["elsewhere"], "--path"),
    ] {
        let error = answers(&args).unwrap_err();
        assert!(error.contains(named), "{args:?}: {error}");
    }
    let argv = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
    assert_eq!(
        unattended_answers(&argv(&["--path", "/x", "--baseline", "run"])),
        None
    );
    assert_eq!(
        unattended_answers(&argv(&["--yes=false", "--baseline", "run"])),
        None
    );
    // Arguments that do not parse are a usage error before the private setup, with or without
    // --yes: they never pass for an interactive init (ADR 0085 decision 7).
    for (args, named) in [
        (vec!["--yes", "--unknown"], "Unknown option --unknown"),
        (vec!["--yes", "--check"], "--check needs a value"),
        (vec!["--unknown"], "Unknown option --unknown"),
    ] {
        match unattended_answers(&argv(&args)) {
            Some(Err(message)) => assert!(message.contains(named), "{args:?}: {message}"),
            other => panic!("{args:?} is a usage error, not {other:?}"),
        }
    }
    assert_eq!(
        unattended_answers(&argv(&["--yes", "--baseline", "run"])),
        Some(Ok(Answers {
            baseline: true,
            ..Answers::default()
        }))
    );
    assert!(matches!(
        unattended_answers(&argv(&["--yes", "--suite", "on"])),
        Some(Err(_))
    ));
    assert_eq!(
        Answers::given(&input(&["--path", "/x", "--suite", "skip", "--check", "a"])),
        ["check", "suite"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unattended_defaults_register_and_discover_and_change_nothing_else() {
    let (_dir, root) = checkout();
    let mock = runtime(&root, Refuse::default());
    let components = FakeComponents::new(&root);
    let ui = NoQuestions::default();
    let outcome = unattended(&mock, &ui, &components, &[], &root).await;
    assert_eq!(outcome.code, 0, "{}", ui.lines());
    assert_eq!(outcome.project.as_deref(), Some("demo"));
    assert!(outcome.problems.is_empty(), "{:?}", outcome.problems);
    assert_eq!(
        outcome.states,
        [
            "done", "done", "done", "skipped", "skipped", "skipped", "skipped", "skipped",
            "skipped"
        ]
    );
    let requests = mock.take();
    assert_eq!(
        body(&requests, "POST", "/api/v1/projects"),
        json!({"name":"demo","repositories":[{"id":"demo","path":root}]})
    );
    let made = calls(&requests);
    assert!(made.contains(&"POST /api/v1/projects/demo/discover".to_string()));
    for call in &made {
        assert!(
            call.starts_with("GET ")
                || call == "POST /api/v1/projects"
                || call == "POST /api/v1/projects/demo/discover",
            "unanswered steps change nothing: {call}"
        );
    }
    assert!(components.runs().is_empty(), "{:?}", components.runs());
    let lines = ui.lines();
    for expected in [
        "Registered",
        "The proposed manifest · Skip for now",
        "Enable the suite for this project? · Skip for now",
        "no --agents given",
        "create-ticket demo",
    ] {
        assert!(lines.contains(expected), "missing {expected:?} in\n{lines}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unattended_answers_run_each_requested_step() {
    let (_dir, root) = checkout();
    let git = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&root)
        .status()
        .unwrap();
    assert!(git.success());
    let mock = runtime(&root, Refuse::default());
    let components = FakeComponents::new(&root);
    let ui = NoQuestions::default();
    let outcome = unattended(
        &mock,
        &ui,
        &components,
        &[
            "--name",
            "Demo App",
            "--repository-id",
            "demo",
            "--check",
            "cargo test --workspace",
            "--check",
            "npm test",
            "--confirm-manifest",
            "--baseline",
            "run",
            "--suite",
            "enable",
            "--agents",
            "claude,codex",
        ],
        &root,
    )
    .await;
    assert_eq!(outcome.code, 0, "{}", ui.lines());
    assert!(outcome.problems.is_empty(), "{:?}", outcome.problems);
    assert_eq!(
        outcome.states,
        ["done", "done", "done", "done", "skipped", "done", "done", "done", "skipped"]
    );
    assert_eq!(outcome.ticket, None);
    for done in [
        "registered demo",
        "manifest r1",
        "baseline demo passed",
        "suite enabled",
        "AGENTS.md in demo",
        "Claude Code hooks",
        "Codex integration",
    ] {
        assert!(
            outcome.done.iter().any(|d| d == done),
            "{done} in {:?}",
            outcome.done
        );
    }
    let requests = mock.take();
    assert_eq!(
        body(&requests, "POST", "/api/v1/projects"),
        json!({"name":"Demo App","repositories":[{"id":"demo","path":root}]})
    );
    // The discovered check is kept; `npm test` is already required, so only one is added.
    assert_eq!(
        body(&requests, "PUT", "/api/v1/projects/demo/manifest")["manifest"]["repositories"][0]
            ["checks"],
        json!([
            {"id":"unit","executable":"npm","args":["test"],"required":true,"timeout_seconds":600,"capabilities":[]},
            {"id":"tests","executable":"cargo","args":["test","--workspace"],"required":true,"timeout_seconds":600,"capabilities":[]}
        ])
    );
    let made = calls(&requests);
    let count = |call: &str| made.iter().filter(|c| *c == call).count();
    assert_eq!(count("PUT /api/v1/projects/demo/manifest"), 1);
    assert_eq!(count("POST /api/v1/projects/demo/baselines"), 1);
    assert_eq!(count("POST /api/v1/projects/demo/components"), 1);
    assert!(!made
        .iter()
        .any(|c| c.ends_with("/memory") || c.ends_with("/tickets")));
    assert_eq!(
        body(&requests, "POST", "/api/v1/projects/demo/baselines"),
        json!({"repository_id":"demo"})
    );
    assert_eq!(
        components.runs(),
        [
            "missions init",
            "atlas init",
            "beacon init",
            // Intent (ADR 0080) gets its store and its own hooks; it writes no section.
            "intent init",
            "missions onboard --stdout",
            "atlas onboard --stdout",
            "beacon onboard --stdout",
            "missions onboard",
            "atlas onboard",
            "beacon onboard",
            "missions setup claude",
            "atlas setup claude",
            "intent setup claude",
            "atlas setup codex",
        ]
    );
    let lines = ui.lines();
    for expected in [
        "Added required check tests to demo: cargo test --workspace",
        "npm test is already a required check of demo.",
        "Manifest r1 confirmed",
        "demo baseline passed",
        "Memory Codex integration in AGENTS.md and .codex/config.toml",
    ] {
        assert!(lines.contains(expected), "missing {expected:?} in\n{lines}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_skippable_step_is_skipped_and_exits_one() {
    let (_dir, root) = checkout();
    let mock = runtime(
        &root,
        Refuse {
            manifest: true,
            ..Refuse::default()
        },
    );
    let components = FakeComponents::new(&root);
    let ui = NoQuestions::default();
    let outcome = unattended(
        &mock,
        &ui,
        &components,
        &["--confirm-manifest", "--baseline", "run"],
        &root,
    )
    .await;
    assert_eq!(outcome.code, 1, "{}", ui.lines());
    let made = calls(&mock.take());
    assert_eq!(
        made.iter()
            .filter(|c| *c == "PUT /api/v1/projects/demo/manifest")
            .count(),
        1,
        "init --yes never retries a refusal"
    );
    assert!(
        made.contains(&"GET /api/v1/projects/demo/components".to_string()),
        "the later steps still ran: {made:?}"
    );
    assert!(!made.iter().any(|c| c.ends_with("/baselines")));
    assert_eq!(outcome.states[3], "skipped");
    assert_eq!(outcome.states[5], "skipped");
    assert!(
        outcome
            .problems
            .iter()
            .any(|p| p.contains("Manifest confirmation refused: manifest revision changed")),
        "{:?}",
        outcome.problems
    );
    assert!(
        outcome
            .problems
            .iter()
            .any(|p| p.contains("--baseline run was not carried out")),
        "{:?}",
        outcome.problems
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_registration_stops_with_code_one() {
    let (_dir, root) = checkout();
    let mock = runtime(
        &root,
        Refuse {
            registration: true,
            ..Refuse::default()
        },
    );
    let components = FakeComponents::new(&root);
    let ui = NoQuestions::default();
    let outcome = unattended(&mock, &ui, &components, &["--suite", "enable"], &root).await;
    assert_eq!(outcome.code, 1, "{}", ui.lines());
    let made = calls(&mock.take());
    assert!(
        !made.iter().any(|c| c.ends_with("/discover")),
        "nothing ran after the stop: {made:?}"
    );
    assert_eq!(&outcome.states[..3], ["done", "current", "pending"]);
    assert_eq!(outcome.problems.len(), 1, "{:?}", outcome.problems);
    assert!(outcome.problems[0].contains("Registration"));
    assert!(ui.lines().contains("Stopped. Nothing was undone"));
    // A folder that does not exist stops before anything is registered.
    let mock = runtime(&root, Refuse::default());
    let ui = NoQuestions::default();
    let missing = format!("{root}-missing");
    let outcome = unattended(&mock, &ui, &components, &[], &missing).await;
    assert_eq!(outcome.code, 1);
    assert!(outcome.problems[0].contains("is not a folder"));
    assert!(!mock.take().iter().any(|r| r.method != "GET"));
}

#[tokio::test(flavor = "multi_thread")]
async fn codex_alone_writes_agents_md_and_the_codex_hook() {
    let (_dir, root) = checkout();
    let mock = runtime(&root, Refuse::default());
    let runner = ComponentRunner::locate(Path::new(&root));
    let ui = NoQuestions::default();
    let outcome = unattended(&mock, &ui, &runner, &["--agents", "codex"], &root).await;
    assert_eq!(outcome.code, 0, "{}", ui.lines());
    assert!(outcome.problems.is_empty(), "{:?}", outcome.problems);
    let root = PathBuf::from(&root);
    // Missions, Atlas, Beacon and the Codex setup all write the one Luuna section (ADR 0086).
    let agents = std::fs::read_to_string(root.join("AGENTS.md")).unwrap();
    assert_eq!(
        agents.matches("<!-- luuna:start -->").count(),
        1,
        "{agents}"
    );
    assert_eq!(agents.matches("<!-- luuna:end -->").count(), 1, "{agents}");
    for old in [
        "<!-- missions:start -->",
        "<!-- luuna-atlas:start -->",
        "<!-- luuna-beacon:start -->",
    ] {
        assert!(!agents.contains(old), "{old} in\n{agents}");
    }
    let codex = std::fs::read_to_string(root.join(".codex/config.toml")).unwrap();
    assert!(codex.contains("command = \"lu prime\""), "{codex}");
    // CLAUDE.md is created as a pointer to AGENTS.md, not given a section (ADR 0094).
    assert_eq!(
        std::fs::read_to_string(root.join("CLAUDE.md")).unwrap(),
        luuna_tui::harness::POINTER
    );
    assert!(!root.join(".claude").exists());
    assert!(!root.join(".pi").exists() && !root.join(".opencode").exists());
    for store in ["missions", "atlas", "beacon"] {
        assert!(root.join(".luuna").join(store).is_dir(), "{store}");
    }
    assert!(outcome.done.iter().any(|d| d == "AGENTS.md in demo"));
    assert!(outcome.done.iter().any(|d| d == "Codex integration"));
}

#[tokio::test(flavor = "multi_thread")]
async fn pi_and_opencode_write_their_files_and_one_agents_md() {
    let (_dir, root) = checkout();
    let mock = runtime(&root, Refuse::default());
    let runner = ComponentRunner::locate(Path::new(&root));
    let ui = NoQuestions::default();
    let outcome = unattended(&mock, &ui, &runner, &["--agents", "pi,opencode"], &root).await;
    assert_eq!(outcome.code, 0, "{}", ui.lines());
    assert!(outcome.problems.is_empty(), "{:?}", outcome.problems);
    let root = PathBuf::from(&root);
    // AGENTS.md holds the one Luuna section; CLAUDE.md only imports it (ADR 0094).
    let agents = std::fs::read_to_string(root.join("AGENTS.md")).unwrap();
    assert!(
        agents.starts_with(luuna_tui::harness::AGENTS_HEAD),
        "{agents}"
    );
    assert_eq!(
        agents.matches("<!-- luuna:start -->").count(),
        1,
        "{agents}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("CLAUDE.md")).unwrap(),
        luuna_tui::harness::POINTER
    );
    assert_eq!(
        std::fs::read_to_string(root.join(luuna_tui::harness::PI_EXTENSION)).unwrap(),
        luuna_tui::harness::PI_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(root.join(luuna_tui::harness::OPENCODE_COMMAND)).unwrap(),
        luuna_tui::harness::OPENCODE_SOURCE
    );
    // No Claude Code hooks or Codex block were asked for.
    assert!(!root.join(".claude").exists() && !root.join(".codex").exists());
    for done in [
        "AGENTS.md in demo",
        "Pi integration",
        "OpenCode integration",
    ] {
        assert!(
            outcome.done.iter().any(|d| d == done),
            "{done} in {:?}",
            outcome.done
        );
    }
}

#[derive(Clone)]
enum Answer {
    Default,
    Pick(&'static str),
    Marks(Vec<bool>),
}

/// An interactive face with scripted answers, as guide_flow's.
struct Scripted {
    answers: Mutex<VecDeque<Answer>>,
    frames: Mutex<Vec<Value>>,
}

impl GuideUi for Scripted {
    fn send(&self, frame: Value) {
        self.frames.lock().unwrap().push(frame);
    }
    fn ask(&self, kind: &'static str, frame: Value) -> Fut<'_, Result<Value, Failure>> {
        Box::pin(async move {
            let answer = self
                .answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| panic!("no scripted answer for {frame}"));
            self.frames.lock().unwrap().push(frame.clone());
            Ok(match (kind, answer) {
                ("text", Answer::Default) => json!(""),
                ("choice", Answer::Pick(label)) => {
                    let options = frame["options"].as_array().unwrap();
                    json!(options
                        .iter()
                        .position(|o| o["label"].as_str().unwrap().contains(label))
                        .unwrap_or_else(|| panic!("{label} not offered in {frame}")))
                }
                ("checklist", Answer::Marks(marks)) => json!(marks),
                (kind, _) => panic!("scripted answer does not fit a {kind} question: {frame}"),
            })
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_interactive_agents_step_offers_codex_last() {
    let (_dir, root) = checkout();
    let mock = runtime(&root, Refuse::default());
    let components = FakeComponents::new(&root);
    let ui = Scripted {
        answers: Mutex::new(
            vec![
                Answer::Pick("This checkout"),
                Answer::Default,
                Answer::Default,
                Answer::Pick("No, one"),
                Answer::Pick("Skip"),
                Answer::Pick("Not now"),
                Answer::Pick("Skip"),
                Answer::Marks(vec![false, false, false, false, true, false, false]),
                Answer::Pick("Skip"),
            ]
            .into(),
        ),
        frames: Mutex::new(Vec::new()),
    };
    let client = Client::new(&mock.url(), "guide-test-token").unwrap();
    let leave = Controller::default();
    let outcome = prime(
        &client,
        &ui,
        &components,
        &[("path".to_string(), root.clone())],
        Path::new(&root),
        leave.signal(),
        "lu",
    )
    .await
    .unwrap();
    assert_eq!(outcome.code, 0);
    let checklist = ui
        .frames
        .lock()
        .unwrap()
        .iter()
        .find(|f| f["ui"] == "checklist")
        .cloned()
        .unwrap();
    let options = checklist["options"].as_array().unwrap();
    assert_eq!(options.len(), 7, "{checklist}");
    assert_eq!(options[4]["label"], "Set up Codex");
    assert_eq!(options[4]["checked"], false);
    assert_eq!(
        options[4]["hint"],
        "AGENTS.md section and .codex/config.toml session hook"
    );
    assert_eq!(components.runs(), ["atlas setup codex"]);
    assert!(outcome.done.iter().any(|d| d == "Codex integration"));
}

/// Runs the built binary with no terminal, an isolated home, settings folder and keychain, the
/// mock runtime and a synthetic token; `LUUNA_PI_COMMAND` is set so no Pi is downloaded.
fn lu(args: &[&str], dir: &Path, url: &str, loaded: bool) -> (i32, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_luuna-tui"));
    command
        .args(args)
        .current_dir(dir)
        .env("HOME", dir.join("home"))
        .env("LUUNA_TUI_CONFIG", dir.join("config/tui.json"))
        .env("LUUNA_KEYCHAIN", "off")
        .env("LUUNA_URL", url)
        .env("LUUNA_API_TOKEN", "init-yes-fixture-token")
        .env("LUUNA_PI_COMMAND", "synthetic-pi")
        .env("LUUNA_CLI_NAME", "lu")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("LUUNA_PI_ARGS_JSON")
        .env_remove("LUUNA_PI_AUTH_FILE")
        .env_remove("LUUNA_DATA_DIR")
        .env_remove("NO_COLOR")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for key in PROVIDER_KEYS {
        command.env_remove(key);
        command.env_remove(format!("LUUNA_PI_{key}"));
    }
    if loaded {
        command.env("LUUNA_PRIVATE_SETTINGS_LOADED", "1");
    } else {
        command.env_remove("LUUNA_PRIVATE_SETTINGS_LOADED");
    }
    let mut child = command.spawn().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let err = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("{args:?} did not finish within 60 s");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    (
        status.code().unwrap_or(-1),
        out.join().unwrap(),
        err.join().unwrap(),
    )
}

#[test]
fn init_yes_runs_the_private_setup_without_a_terminal_and_skips_only_the_key_prompt() {
    let (dir, root) = checkout();
    let mock = runtime(&root, Refuse::default());
    let (code, out, err) = lu(
        &["init", "--yes", "--path", &root],
        dir.path(),
        &mock.url(),
        false,
    );
    assert_eq!(code, 0, "stdout:\n{out}\nstderr:\n{err}");
    assert!(out.contains("Registered demo"), "{out}");
    assert!(out.contains("Step 9 of 9: Ticket"), "{out}");
    assert!(!out.contains('\u{1b}'), "plain text only:\n{out:?}");
    assert!(!out.contains('\u{E000}'), "no style markers:\n{out:?}");
    assert!(err.contains("lu init --yes asks nothing"), "{err}");
    assert!(err.contains("lu auth set"), "{err}");
    assert!(!err.contains("Provider key (hidden)"), "{err}");
    assert!(dir.path().join("config/private/environment.json").is_file());
    let made = calls(&mock.take());
    assert!(made.contains(&"GET /api/v1/doctor".to_string()), "{made:?}");
    assert!(!made.iter().any(|c| c.starts_with("PUT ")
        || c.ends_with("/baselines")
        || c == "POST /api/v1/projects/demo/components"));
}

#[test]
fn init_yes_json_prints_one_object() {
    let (dir, root) = checkout();
    let mock = runtime(&root, Refuse::default());
    let (code, out, err) = lu(
        &["init", "--yes", "--path", &root, "--json"],
        dir.path(),
        &mock.url(),
        true,
    );
    assert_eq!(code, 0, "stdout:\n{out}\nstderr:\n{err}");
    let result: Value = serde_json::from_str(out.trim()).expect("one JSON object on stdout");
    assert_eq!(result["guide"], "init");
    assert_eq!(result["code"], 0);
    assert_eq!(result["project"], "demo");
    assert_eq!(result["ticket"], Value::Null);
    let steps = result["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 9);
    assert_eq!(steps[1], json!({"step":"Project","state":"done"}));
    assert_eq!(steps[7], json!({"step":"Agents","state":"skipped"}));
    assert_eq!(result["done"], json!(["registered demo"]));
    assert_eq!(result["problems"], json!([]));
    assert!(
        err.contains("Registered demo"),
        "the text goes to stderr: {err}"
    );
    assert!(!dir.path().join("config/private").exists());
}

#[test]
fn usage_errors_exit_two_before_setup() {
    let (dir, root) = checkout();
    let mock = runtime(&root, Refuse::default());
    let (code, _, err) = lu(
        &["init", "--yes", "--path", &root, "--baseline", "maybe"],
        dir.path(),
        &mock.url(),
        false,
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("--baseline is run or skip"), "{err}");
    assert!(!dir.path().join("config/private").exists());
    let (code, _, err) = lu(
        &["init", "--check", "npm test"],
        dir.path(),
        &mock.url(),
        false,
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("--check") && err.contains("--yes"), "{err}");
    let (code, _, err) = lu(&["init"], dir.path(), &mock.url(), false);
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("needs a terminal") && err.contains("--yes"),
        "{err}"
    );
    assert!(!dir.path().join("config/private").exists());
    assert!(
        mock.take().iter().all(|r| r.method == "GET"),
        "usage errors change nothing"
    );
}

/// `init --yes` with arguments that do not parse, in a real terminal. The parse failure used to
/// make the invocation look interactive, so the private setup ran there (saving settings and
/// asking for a provider key) before the usage error. It now exits 2 at once: nothing is
/// saved, asked or sent.
#[test]
fn a_parse_error_under_yes_in_a_terminal_exits_two_before_any_setup() {
    use portable_pty::{native_pty_system, CommandBuilder, PtySize};
    for (args, named) in [
        (&["init", "--yes", "--check"][..], "--check needs a value"),
        (
            &["init", "--yes", "--unknown"][..],
            "Unknown option --unknown",
        ),
    ] {
        let (dir, root) = checkout();
        let mock = runtime(&root, Refuse::default());
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 30,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("a real PTY");
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_luuna-tui"));
        command.args(args);
        command.cwd(dir.path());
        command.env("HOME", dir.path().join("home"));
        command.env("LUUNA_TUI_CONFIG", dir.path().join("config/tui.json"));
        command.env("LUUNA_KEYCHAIN", "off");
        command.env("LUUNA_URL", mock.url());
        command.env("LUUNA_API_TOKEN", "init-yes-fixture-token");
        command.env("LUUNA_PI_COMMAND", "synthetic-pi");
        command.env("LUUNA_CLI_NAME", "lu");
        for name in [
            "XDG_CONFIG_HOME",
            "LUUNA_PI_ARGS_JSON",
            "LUUNA_PI_AUTH_FILE",
            "LUUNA_DATA_DIR",
            "LUUNA_PRIVATE_SETTINGS_LOADED",
        ] {
            command.env_remove(name);
        }
        for key in PROVIDER_KEYS {
            command.env_remove(key);
            command.env_remove(format!("LUUNA_PI_{key}"));
        }
        let mut child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let captured = Arc::new(Mutex::new(Vec::new()));
        let output = captured.clone();
        let mut reader = pair.master.try_clone_reader().unwrap();
        std::thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(n) = reader.read(&mut bytes) {
                if n == 0 {
                    break;
                }
                output.lock().unwrap().extend_from_slice(&bytes[..n]);
            }
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!(
                    "{args:?} did not exit within 20 s; it ran the private setup: {}",
                    String::from_utf8_lossy(&captured.lock().unwrap())
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        // The reader may still be draining the PTY.
        let wait = Instant::now() + Duration::from_secs(5);
        while !String::from_utf8_lossy(&captured.lock().unwrap()).contains(named)
            && Instant::now() < wait
        {
            std::thread::sleep(Duration::from_millis(30));
        }
        let text = String::from_utf8_lossy(&captured.lock().unwrap()).into_owned();
        assert_eq!(status.exit_code(), 2, "{args:?}: {text}");
        assert!(text.contains("lu init: "), "{args:?}: {text}");
        assert!(text.contains(named), "{args:?}: {text}");
        assert!(!text.contains("Provider key"), "{args:?} asked: {text}");
        assert!(
            !dir.path().join("config/private").exists(),
            "{args:?} saved settings"
        );
        assert!(
            !dir.path().join("home").exists(),
            "{args:?} wrote to its home"
        );
        assert!(mock.take().is_empty(), "{args:?} reached the runtime");
    }
}
