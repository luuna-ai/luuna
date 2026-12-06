//! Bringing a repository onto this machine with Luuna, step by step, in both
//! component store modes, with the Missions ticket store checked after every
//! step (luuna-6c77). The runtime's ticket writer and the `lu tickets` command
//! code must leave one line per ticket, each line byte-identical to the
//! canonical Missions serialization of its record, so a `merge=union` merge of
//! two branches that both carry a record collapses it to one line. After every
//! step `doctor` must report no duplicate ids, and a runtime edit and a CLI
//! update of the same issue must both succeed.
//!
//! The CLI side runs the same native command code `lu tickets` runs
//! (`luuna_components::run_missions_native`). Uses git and the native
//! component libraries on synthetic data; no network, toolchain or model.
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use luuna_runtime::{router, AppState, DefaultStore, RuntimeConfig};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use tower::ServiceExt;

const TOKEN: &str = "synthetic-test-token-with-at-least-32-bytes";
const ISSUES: &str = ".luuna/missions/issues.jsonl";

fn configuration(data_dir: PathBuf) -> RuntimeConfig {
    RuntimeConfig {
        data_dir,
        pi_program: if cfg!(windows) { "python" } else { "python3" }.into(),
        pi_launcher_args: vec![],
        git_program: "git".into(),
        provider: None,
        model: None,
        token: TOKEN.into(),
        max_run_seconds: 10,
    }
}

async fn request(
    app: &Router,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header("Authorization", format!("Bearer {TOKEN}"));
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .output()
        .unwrap();
    assert!(
        output.status.success() || args.first() == Some(&"merge-file"),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// A fresh main checkout with one commit and an origin remote.
fn checkout(parent: &Path) -> PathBuf {
    let dir = parent.join("app");
    fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "commit.gpgsign", "false"]);
    git(
        &dir,
        &["remote", "add", "origin", "https://example.invalid/app.git"],
    );
    fs::write(dir.join("README.md"), "fixture\n").unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "first"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    }
    dir.canonicalize().unwrap()
}

/// The environment the `lu tickets` process passes to the command code.
fn cli_env(home: &Path) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert("PATH".into(), std::env::var("PATH").unwrap_or_default());
    env.insert("HOME".into(), home.to_string_lossy().into_owned());
    env.insert("USER".into(), "fixture".into());
    env.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
    env
}

/// One `lu tickets` invocation through the native command code.
async fn cli(root: &Path, home: &Path, args: &[&str]) -> (i32, Value, String) {
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let outcome = luuna_components::run_missions_native(root, &args, cli_env(home), Vec::new())
        .await
        .expect("native missions call");
    (
        outcome.exit_code,
        serde_json::from_slice(&outcome.stdout).unwrap_or(Value::Null),
        format!(
            "{}{}",
            String::from_utf8_lossy(&outcome.stdout),
            String::from_utf8_lossy(&outcome.stderr)
        ),
    )
}

fn line_id(line: &[u8]) -> Option<String> {
    serde_json::from_slice::<Value>(line)
        .ok()?
        .get("id")?
        .as_str()
        .map(str::to_owned)
}

fn lines(bytes: &[u8]) -> Vec<&[u8]> {
    bytes
        .split(|b| *b == b'\n')
        .filter(|l| !l.iter().all(u8::is_ascii_whitespace))
        .collect()
}

/// The JSON keys of Go's `model.Issue`, in struct order (luuna-missions
/// `model::KNOWN_KEYS`). A fresh `lu tickets create` writes them in this order.
const KNOWN_KEYS: [&str; 21] = [
    "id",
    "title",
    "status",
    "type",
    "priority",
    "createdAt",
    "updatedAt",
    "assignee",
    "description",
    "closeReason",
    "blocks",
    "blockedBy",
    "labels",
    "convoy",
    "plan_id",
    "plan_step_index",
    "requires_plan",
    "discoveredFrom",
    "intent",
    "extensions",
    "closedAt",
];

/// The one serialization of a record line: compact JSON, the known keys in
/// struct order, any other keys after them sorted, and Go's
/// HTML-safe escapes. Missions' own rewrite keeps a line's stored key order
/// (it merges onto what it read), so a rewrite is not an oracle; this is.
fn canonical_line(line: &[u8]) -> Vec<u8> {
    let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(line) else {
        return Vec::new();
    };
    let mut ordered = serde_json::Map::new();
    for key in KNOWN_KEYS {
        if let Some(value) = object.get(key) {
            ordered.insert(key.to_owned(), value.clone());
        }
    }
    // Keys Missions does not define follow, sorted (ADR 0104).
    let mut unknown: Vec<(&String, &Value)> = object
        .iter()
        .filter(|(key, _)| !KNOWN_KEYS.contains(&key.as_str()))
        .collect();
    unknown.sort_by(|a, b| a.0.cmp(b.0));
    for (key, value) in unknown {
        ordered.insert(key.clone(), value.clone());
    }
    serde_json::to_string(&Value::Object(ordered))
        .unwrap()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
        .into_bytes()
}

/// A project being onboarded, and the problems found so far. Problems are
/// collected rather than panicking so one run reports every failing step.
struct Onboarding {
    app: Router,
    _data: tempfile::TempDir,
    _parent: tempfile::TempDir,
    home: tempfile::TempDir,
    checkout: PathBuf,
    /// The folder holding `.luuna/missions` (the checkout or the runtime workspace).
    root: PathBuf,
    /// Runtime ticket id -> Missions issue id.
    tickets: Vec<(String, String)>,
    problems: Vec<String>,
    probe: u32,
}

impl Onboarding {
    async fn start(default_store: DefaultStore) -> Self {
        let data = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let checkout = checkout(parent.path());
        let app = router(
            AppState::open(configuration(data.path().to_path_buf()))
                .unwrap()
                .with_default_store(default_store),
        );
        Self {
            app,
            _data: data,
            _parent: parent,
            home: tempfile::tempdir().unwrap(),
            root: checkout.clone(),
            checkout,
            tickets: Vec::new(),
            problems: Vec::new(),
            probe: 0,
        }
    }

    async fn req(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        request(&self.app, method, path, body).await
    }

    fn problem(&mut self, step: &str, what: String) {
        self.problems.push(format!("[{step}] {what}"));
    }

    /// register project -> discover -> confirm manifest -> enable components
    /// -> intent init. Every step must succeed.
    async fn onboard(&mut self) {
        let (status, body) = self
            .req(
                "POST",
                "/api/v1/projects",
                Some(json!({
                    "id": "app",
                    "name": "App",
                    "repositories": [{"id": "api", "path": self.checkout.to_string_lossy()}],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "register: {body}");
        let revision = body["revision"].as_u64().unwrap_or(0);
        let (status, discovery) = self
            .req("POST", "/api/v1/projects/app/discover", None)
            .await;
        assert_eq!(status, StatusCode::CREATED, "discover: {discovery}");
        // The developer answers discovery's question with one required check.
        let mut manifest = discovery["proposed_manifest"].clone();
        for repository in manifest["repositories"].as_array_mut().unwrap() {
            repository["checks"] = json!([{
                "id": "readme", "executable": if cfg!(windows) { "python" } else { "python3" },
                "args": ["-c", "pass"], "required": true, "timeout_seconds": 10,
                "capabilities": ["python"], "cwd": ".",
            }]);
        }
        let (status, body) = self
            .req(
                "PUT",
                "/api/v1/projects/app/manifest",
                Some(json!({"expected_revision": revision, "manifest": manifest})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "confirm manifest: {body}");
        let (status, body) = self
            .req("POST", "/api/v1/projects/app/components", None)
            .await;
        assert_eq!(status, StatusCode::OK, "enable components: {body}");
        self.root = PathBuf::from(body["workspace_path"].as_str().unwrap());
        let (status, body) = self
            .req(
                "POST",
                "/api/v1/projects/app/intent",
                Some(json!({"by": "alice"})),
            )
            .await;
        if self.root == self.checkout {
            // Repository mode: the runtime never initialises intent in the
            // developer's checkout; `lu intent init` there is the developer's.
            assert_eq!(status, StatusCode::CONFLICT, "intent init: {body}");
            assert!(
                body["error"].as_str().unwrap().contains("lu intent init"),
                "{body}"
            );
        } else {
            assert!(status.is_success(), "intent init: {status} {body}");
        }
        self.check("onboarded").await;
    }

    fn issues(&self) -> Vec<u8> {
        fs::read(self.root.join(ISSUES)).unwrap_or_default()
    }

    async fn create_ticket(&mut self, key: &str, title: &str) -> (String, String) {
        let (status, body) = self
            .req(
                "POST",
                "/api/v1/projects/app/tickets",
                Some(json!({
                    "idempotency_key": key,
                    "title": title,
                    "intent": "Prove the store stays canonical.",
                    "acceptance_criteria": ["One line per ticket."],
                    "repository_ids": ["api"],
                })),
            )
            .await;
        assert!(status.is_success(), "create ticket: {status} {body}");
        let ticket = body["id"].as_str().unwrap().to_owned();
        let (status, source) = self
            .req("GET", &format!("/api/v1/tickets/{ticket}/source"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "source: {source}");
        let issue = source["source_id"].as_str().unwrap().to_owned();
        self.tickets.push((ticket.clone(), issue.clone()));
        (ticket, issue)
    }

    async fn revision(&self, ticket: &str) -> u64 {
        let (_, body) = self
            .req("GET", &format!("/api/v1/tickets/{ticket}"), None)
            .await;
        body["revision"].as_u64().unwrap_or(0)
    }

    async fn reconcile(&mut self, step: &str, ticket: &str) {
        let revision = self.revision(ticket).await;
        let (status, body) = self
            .req(
                "POST",
                &format!("/api/v1/tickets/{ticket}/reconcile"),
                Some(json!({"expected_revision": revision})),
            )
            .await;
        if !status.is_success() {
            self.problem(step, format!("reconcile {ticket}: {status} {body}"));
        }
    }

    /// A runtime ("edit ticket") change of the title.
    async fn runtime_edit(&mut self, step: &str, ticket: &str, title: &str) -> bool {
        self.reconcile(step, ticket).await;
        let revision = self.revision(ticket).await;
        let (status, body) = self
            .req(
                "PUT",
                &format!("/api/v1/tickets/{ticket}"),
                Some(json!({"expected_revision": revision, "title": title})),
            )
            .await;
        if !status.is_success() {
            self.problem(step, format!("runtime edit of {ticket}: {status} {body}"));
            return false;
        }
        true
    }

    async fn cli_ok(&mut self, step: &str, args: &[&str]) -> bool {
        let (code, _, out) = cli(&self.root, self.home.path(), args).await;
        if code != 0 {
            self.problem(
                step,
                format!("lu tickets {}: exit {code}: {}", args.join(" "), out.trim()),
            );
            return false;
        }
        true
    }

    /// Store-shape invariants only: one line per id, each line canonical,
    /// doctor clean.
    async fn shape(&mut self, step: &str) {
        let bytes = self.issues();
        let mut seen: HashMap<String, usize> = HashMap::new();
        for (number, line) in lines(&bytes).into_iter().enumerate() {
            match line_id(line) {
                Some(id) => {
                    if let Some(first) = seen.insert(id.clone(), number + 1) {
                        self.problem(step, format!("{id} is on lines {first} and {}", number + 1));
                    }
                }
                None => self.problem(step, format!("line {} has no id", number + 1)),
            }
        }
        for line in lines(&bytes) {
            let canonical = canonical_line(line);
            if canonical != line {
                self.problem(
                    step,
                    format!(
                        "{} is not canonical:\n  stored:    {}\n  canonical: {}",
                        line_id(line).unwrap_or_default(),
                        String::from_utf8_lossy(line),
                        String::from_utf8_lossy(&canonical)
                    ),
                );
            }
        }
        let (_, doctor, out) = cli(&self.root, self.home.path(), &["doctor", "--json"]).await;
        let duplicates = doctor["checks"]
            .as_array()
            .and_then(|c| c.iter().find(|c| c["name"] == "duplicate-ids"))
            .cloned();
        match duplicates {
            Some(check) if check["status"] == "pass" => {}
            Some(check) => self.problem(step, format!("doctor duplicate-ids: {check}")),
            None => self.problem(
                step,
                format!("doctor output has no duplicate-ids check: {}", out.trim()),
            ),
        }
    }

    /// The invariants after a step, then the probe that luuna-6c77 broke: a
    /// runtime edit and a CLI update of every ticket both succeed, and the
    /// store is still well formed afterwards.
    async fn check(&mut self, step: &str) {
        self.shape(step).await;
        let tickets = self.tickets.clone();
        for (ticket, issue) in &tickets {
            self.probe += 1;
            let title = format!("Probe {} after {step}", self.probe);
            self.runtime_edit(step, ticket, &title).await;
            self.cli_ok(step, &["update", issue, "--priority", "1", "--json"])
                .await;
            self.reconcile(step, ticket).await;
        }
        if !tickets.is_empty() {
            self.shape(&format!("{step} + probes")).await;
        }
    }

    /// Ticket lifecycle shared by both store modes.
    async fn ticket_lifecycle(&mut self) {
        let (ticket, issue) = self.create_ticket("t1", "Onboarding ticket").await;
        self.check("runtime create").await;

        self.cli_ok(
            "cli claim",
            &["update", &issue, "--claim", "--as", "cli-agent", "--json"],
        )
        .await;
        self.check("cli claim").await;
        self.cli_ok(
            "cli update",
            &["update", &issue, "--title", "Renamed by the CLI", "--json"],
        )
        .await;
        self.check("cli update").await;
        self.cli_ok(
            "cli close",
            &["close", &issue, "--reason", "Done by the CLI", "--json"],
        )
        .await;
        self.check("cli close").await;
        self.cli_ok(
            "cli reopen",
            &["update", &issue, "--status", "open", "--json"],
        )
        .await;
        self.check("cli reopen").await;

        self.runtime_edit("runtime edit", &ticket, "Edited by the runtime")
            .await;
        self.check("runtime edit").await;
        let revision = self.revision(&ticket).await;
        let (status, body) = self
            .req(
                "POST",
                &format!("/api/v1/tickets/{ticket}/close"),
                Some(json!({"expected_revision": revision, "reason": "Closed by the runtime"})),
            )
            .await;
        if !status.is_success() {
            self.problem("runtime close", format!("{status} {body}"));
        }
        self.check("runtime close").await;
        let revision = self.revision(&ticket).await;
        let (status, body) = self
            .req(
                "POST",
                &format!("/api/v1/tickets/{ticket}/reopen"),
                Some(json!({"expected_revision": revision})),
            )
            .await;
        if !status.is_success() {
            self.problem("runtime reopen", format!("{status} {body}"));
        }
        self.check("runtime reopen").await;

        self.reconcile("reconcile", &ticket).await;
        self.check("reconcile").await;
        let (status, body) = self
            .req("POST", "/api/v1/projects/app/tickets/reconcile", None)
            .await;
        if !status.is_success() || !body["failed"].as_array().is_some_and(Vec::is_empty) {
            self.problem("reconcile-all", format!("{status} {body}"));
        }
        self.check("reconcile-all").await;

        // Extensions through the CLI, then keys Missions does not define
        // (a newer tool's fields), written out of order: the next rewrite
        // puts them after the known keys, sorted.
        self.cli_ok(
            "cli extensions",
            &[
                "update",
                &issue,
                "--extensions",
                r#"{"zeta":{"b":2,"a":1},"alpha":"<x>"}"#,
                "--json",
            ],
        )
        .await;
        self.check("cli extensions").await;
        let bytes = self.issues();
        let injected: Vec<u8> = lines(&bytes)
            .into_iter()
            .flat_map(|l| {
                let line = if line_id(l).as_deref() == Some(issue.as_str()) {
                    let mut text = l.to_vec();
                    text.pop();
                    [text, br#","zz_future":1,"aa_future":"y"}"#.to_vec()].concat()
                } else {
                    l.to_vec()
                };
                [line, b"\n".to_vec()].concat()
            })
            .collect();
        fs::write(self.root.join(ISSUES), injected).unwrap();
        self.cli_ok(
            "unknown keys",
            &["update", &issue, "--priority", "2", "--json"],
        )
        .await;
        self.check("unknown keys").await;
    }

    /// Two branches that each added the same ticket record, merged as
    /// `merge=union` merges them: branch A holds the line the runtime wrote
    /// when it created the ticket; branch B holds the line the `lu tickets`
    /// code writes for that same record when it rewrites the file. With one
    /// canonical serialization both sides added the same line and the union
    /// keeps it once.
    async fn union_merge(&mut self) {
        let base = self.issues();
        let (_, issue) = self
            .create_ticket("t-merge", "Merged on two branches")
            .await;
        let ours = self.issues();
        let Some(written) = lines(&ours)
            .into_iter()
            .find(|l| line_id(l).as_deref() == Some(issue.as_str()))
            .map(<[u8]>::to_vec)
        else {
            self.problem("union merge", format!("{issue} was not written"));
            return;
        };
        let theirs = [base.as_slice(), &canonical_line(&written), b"\n"].concat();
        let scratch = tempfile::tempdir().unwrap();
        let (b, o, t) = (
            scratch.path().join("base"),
            scratch.path().join("ours"),
            scratch.path().join("theirs"),
        );
        fs::write(&b, &base).unwrap();
        fs::write(&o, &ours).unwrap();
        fs::write(&t, &theirs).unwrap();
        let merged = git(
            scratch.path(),
            &[
                "merge-file",
                "-p",
                "--union",
                &o.to_string_lossy(),
                &b.to_string_lossy(),
                &t.to_string_lossy(),
            ],
        );
        fs::write(self.root.join(ISSUES), merged).unwrap();
        self.check("union merge").await;
        self.union_merge_of_edit_histories().await;
    }

    /// Two branches that reached the same record by different edit
    /// histories (ADR 0104): branch A claims the ticket through the CLI
    /// rewrite; branch B holds that same record as a fresh write would put it
    /// (struct order). With canonical key order on every write both sides made
    /// the same change and the union keeps one line.
    async fn union_merge_of_edit_histories(&mut self) {
        let step = "union merge of edit histories";
        let (_, issue) = self.create_ticket("t-history", "Two histories").await;
        let base = self.issues();
        self.cli_ok(
            step,
            &["update", &issue, "--claim", "--as", "branch-a", "--json"],
        )
        .await;
        let ours = self.issues();
        let theirs: Vec<u8> = lines(&ours)
            .into_iter()
            .flat_map(|l| {
                let line = if line_id(l).as_deref() == Some(issue.as_str()) {
                    canonical_line(l)
                } else {
                    l.to_vec()
                };
                [line, b"\n".to_vec()].concat()
            })
            .collect();
        let scratch = tempfile::tempdir().unwrap();
        let (b, o, t) = (
            scratch.path().join("base"),
            scratch.path().join("ours"),
            scratch.path().join("theirs"),
        );
        fs::write(&b, &base).unwrap();
        fs::write(&o, &ours).unwrap();
        fs::write(&t, &theirs).unwrap();
        let merged = git(
            scratch.path(),
            &[
                "merge-file",
                "-p",
                "--union",
                &o.to_string_lossy(),
                &b.to_string_lossy(),
                &t.to_string_lossy(),
            ],
        );
        fs::write(self.root.join(ISSUES), merged).unwrap();
        self.check(step).await;
    }
}

fn report(onboarding: &Onboarding) {
    assert!(
        onboarding.problems.is_empty(),
        "{} problem(s):\n{}",
        onboarding.problems.len(),
        onboarding.problems.join("\n")
    );
}

#[tokio::test]
async fn runtime_store_onboarding_keeps_one_canonical_line_per_ticket() {
    let mut onboarding = Onboarding::start(DefaultStore::Runtime).await;
    onboarding.onboard().await;
    assert_ne!(onboarding.root, onboarding.checkout, "runtime store");
    onboarding.ticket_lifecycle().await;
    onboarding.union_merge().await;
    report(&onboarding);
}

#[tokio::test]
async fn repository_store_onboarding_keeps_one_canonical_line_per_ticket() {
    let mut onboarding = Onboarding::start(DefaultStore::Repository).await;
    onboarding.onboard().await;
    assert_eq!(onboarding.root, onboarding.checkout, "repository store");
    onboarding.ticket_lifecycle().await;
    onboarding.union_merge().await;
    report(&onboarding);
}

#[tokio::test]
async fn migrating_the_runtime_store_into_the_checkout_keeps_one_canonical_line_per_ticket() {
    let mut onboarding = Onboarding::start(DefaultStore::Runtime).await;
    onboarding.onboard().await;
    onboarding
        .create_ticket("t-before", "Created before migration")
        .await;
    onboarding.check("runtime create before migration").await;
    let (status, body) = onboarding
        .req(
            "POST",
            "/api/v1/projects/app/store-mode/migrate",
            Some(json!({"repository": "api"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "migrate: {body}");
    let (_, body) = onboarding
        .req("GET", "/api/v1/projects/app/components", None)
        .await;
    onboarding.root = PathBuf::from(body["workspace_path"].as_str().unwrap());
    assert_eq!(onboarding.root, onboarding.checkout);
    onboarding.check("migrate").await;
    onboarding.ticket_lifecycle().await;
    onboarding.union_merge().await;
    report(&onboarding);
}

/// The damaged pattern found in luuna-6c77: one id on two lines, the first
/// in the CLI's key order and closed, the second with every key sorted (the
/// runtime writer's order) and open but older. `doctor --fix` keeps the newest
/// copy, and afterwards a runtime edit and a CLI update both succeed.
#[tokio::test]
async fn doctor_fix_repairs_two_serializations_of_one_ticket() {
    let mut onboarding = Onboarding::start(DefaultStore::Repository).await;
    onboarding.onboard().await;
    let (ticket, issue) = onboarding
        .create_ticket("t-damaged", "Damaged ticket")
        .await;
    onboarding
        .cli_ok("close", &["close", &issue, "--reason", "Closed", "--json"])
        .await;
    // The runtime learns of the close before the store is damaged.
    onboarding.reconcile("close", &ticket).await;
    let bytes = onboarding.issues();
    let cli_line = lines(&bytes)
        .into_iter()
        .find(|l| line_id(l).as_deref() == Some(&issue))
        .unwrap()
        .to_vec();
    let mut older: serde_json::Map<String, Value> = serde_json::from_slice(&cli_line).unwrap();
    older.insert("status".into(), json!("open"));
    older.remove("closedAt");
    older.remove("closeReason");
    older.insert("updatedAt".into(), json!("2000-01-01T00:00:00.000Z"));
    // Every key sorted (serde_json here preserves insertion order, so sort
    // explicitly): createdAt before id, as in the report.
    let older: BTreeMap<String, Value> = older.into_iter().collect();
    let sorted = serde_json::to_vec(&older).unwrap();
    assert!(
        sorted.starts_with(b"{\"acceptance") || sorted.starts_with(b"{\"createdAt"),
        "sorted keys"
    );
    let damaged = [bytes.as_slice(), &sorted, b"\n"].concat();
    fs::write(onboarding.root.join(ISSUES), &damaged).unwrap();
    // The checks see the damage, so they would catch it after any step.
    onboarding.shape("damaged").await;
    let seen = onboarding.problems.join("\n");
    assert!(seen.contains(&format!("{issue} is on lines")), "{seen}");
    assert!(seen.contains("doctor duplicate-ids"), "{seen}");
    onboarding.problems.clear();
    // The oracle tells the orders apart, and agrees with a fresh CLI create.
    assert_ne!(canonical_line(&sorted), sorted);
    let (code, created, out) = cli(
        &onboarding.root,
        onboarding.home.path(),
        &["create", "--title", "A <fresh> & new one", "--json"],
    )
    .await;
    assert_eq!(code, 0, "{out}");
    let fresh = created["id"].as_str().unwrap().to_owned();
    let bytes = onboarding.issues();
    let fresh_line = lines(&bytes)
        .into_iter()
        .find(|l| line_id(l).as_deref() == Some(fresh.as_str()))
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&canonical_line(fresh_line)),
        String::from_utf8_lossy(fresh_line),
        "the oracle matches the CLI's own serialization"
    );

    let (code, _, out) = cli(
        &onboarding.root,
        onboarding.home.path(),
        &["update", &issue, "--priority", "1", "--json"],
    )
    .await;
    assert_ne!(code, 0, "a damaged store is refused: {out}");
    assert!(
        out.contains("lu tickets doctor --fix"),
        "the refusal names the fix: {out}"
    );

    // A runtime edit on the damaged store fails without spending its
    // revision: after the repair a different edit at the same revision goes
    // through (not 409 "A different edit ... already recorded").
    let (_, current) = onboarding
        .req("GET", &format!("/api/v1/tickets/{ticket}"), None)
        .await;
    let revision = current["revision"].as_u64().unwrap();
    let (status, body) = onboarding
        .req(
            "PUT",
            &format!("/api/v1/tickets/{ticket}"),
            Some(json!({"expected_revision": revision, "title": "Edit on the damaged store"})),
        )
        .await;
    assert!(
        !status.is_success(),
        "a damaged store refuses the runtime edit: {body}"
    );
    let (code, _, out) = cli(
        &onboarding.root,
        onboarding.home.path(),
        &["doctor", "--fix", "--json"],
    )
    .await;
    assert_eq!(code, 0, "doctor --fix: {out}");
    let (_, shown, out) = cli(
        &onboarding.root,
        onboarding.home.path(),
        &["show", &issue, "--json"],
    )
    .await;
    assert_eq!(
        shown["issue"]["status"], "closed",
        "the newest copy is kept: {out}"
    );
    onboarding.reconcile("after doctor --fix", &ticket).await;
    assert_eq!(
        onboarding.revision(&ticket).await,
        revision,
        "the repair restores the record the runtime knew, so the revision is unchanged"
    );
    let (status, body) = onboarding
        .req(
            "PUT",
            &format!("/api/v1/tickets/{ticket}"),
            Some(json!({"expected_revision": revision, "title": "A different edit after the repair"})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a different edit after doctor --fix: {body}"
    );
    onboarding.check("doctor --fix").await;
    report(&onboarding);
}
