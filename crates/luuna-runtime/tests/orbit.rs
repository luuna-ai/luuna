//! Orbit (ADR 0036) through the authenticated API: status, exec, recipe runs,
//! sync and the sandbox plan over two fixture repositories. Commands are Python
//! one-liners; no model is involved.
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use luuna_runtime::{router, AppState, RuntimeConfig};
use serde_json::{json, Value};
use std::{fs, path::Path, path::PathBuf, process::Command};
use tower::ServiceExt;

const TOKEN: &str = "synthetic-test-token-with-at-least-32-bytes";

struct Harness {
    app: Router,
    root: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("luuna-orbit-test-{}", uuid::Uuid::new_v4()));
        let state = AppState::open(RuntimeConfig {
            data_dir: root.clone(),
            pi_program: python().into(),
            pi_launcher_args: vec![],
            git_program: "git".into(),
            provider: None,
            model: None,
            token: TOKEN.into(),
            max_run_seconds: 10,
        })
        .unwrap();
        Self {
            app: router(state),
            root,
        }
    }

    async fn request(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("Authorization", format!("Bearer {TOKEN}"));
        if body.is_some() {
            request = request.header("Content-Type", "application/json");
        }
        let response = self
            .app
            .clone()
            .oneshot(
                request
                    .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 32 * 1024 * 1024)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn python() -> String {
    if cfg!(windows) { "python" } else { "python3" }.into()
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn repository(dir: &Path, name: &str) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    fs::write(dir.join("README.md"), format!("{name} fixture\n")).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "initial"]);
    git(
        dir,
        &[
            "remote",
            "add",
            "origin",
            &format!("https://example.invalid/{name}.git"),
        ],
    );
}

fn manifest_repository(id: &str, checks: Value) -> Value {
    json!({"id": id, "remote": format!("https://example.invalid/{id}.git"), "default_branch": "main",
        "profiles": ["python"], "execution": "native", "checks": checks})
}

#[tokio::test]
async fn orbit_reports_runs_and_sandboxes_a_projects_repositories() {
    let harness = Harness::new();
    let workspace = tempfile::tempdir().unwrap();
    let github = workspace.path().join("github");
    let (app, lib) = (github.join("app"), github.join("lib"));
    repository(&app, "app");
    repository(&lib, "lib");
    fs::create_dir_all(github.join("unrelated")).unwrap();
    let (status, view) = harness
        .request("POST", "/api/v1/projects", Some(json!({"id": "orbit", "name": "Orbit", "repositories": [
            {"id": "app", "path": app.to_string_lossy()}, {"id": "lib", "path": lib.to_string_lossy()}]})))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{view}");

    // Recipes need a confirmed manifest.
    let (status, refused) = harness
        .request(
            "POST",
            "/api/v1/projects/orbit/orbit/run",
            Some(json!({"recipe": "test"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let test = json!([{"id": "test", "executable": python(), "args": ["-c", "print('app tests ran')"], "required": true,
        "timeout_seconds": 60, "capabilities": ["python"], "cwd": "."}]);
    let build = json!([{"id": "build", "executable": python(), "args": ["-c", "pass"], "required": true,
        "timeout_seconds": 60, "capabilities": ["python"], "cwd": "."}]);
    let manifest = json!({"schema_version": "0.1", "id": "orbit", "name": "Orbit", "revision": 1,
        "repositories": [manifest_repository("app", test), manifest_repository("lib", build)], "relationships": [],
        "policy": {"approval": "plan", "testing_prerequisite": true, "publish": "automatic_pr", "merge": "human",
            "max_explorers": 1, "max_implementers": 1, "max_task_repairs": 2}});
    let (status, view) = harness
        .request(
            "PUT",
            "/api/v1/projects/orbit/manifest",
            Some(json!({"expected_revision": 0, "manifest": manifest})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");

    fs::write(lib.join("scratch.txt"), "untracked").unwrap();
    let (status, orbit) = harness
        .request("GET", "/api/v1/projects/orbit/orbit", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{orbit}");
    assert_eq!(orbit["manifest_revision"], 1);
    assert_eq!(orbit["recipes"], json!(["build", "test"]));
    let repositories = orbit["repositories"].as_array().unwrap();
    assert_eq!(repositories.len(), 2);
    assert_eq!(repositories[0]["repository_id"], "app");
    assert_eq!(repositories[0]["branch"], "main");
    assert_eq!(repositories[0]["present"], true);
    assert_eq!(repositories[0]["recipes"], json!(["test"]));
    assert_eq!(repositories[0]["remote"], "https://example.invalid/app.git");
    assert_eq!(repositories[1]["dirty"]["untracked"], 1);
    assert!(repositories[1]["error"].is_null(), "{}", repositories[1]);

    // Exec in every repository, in parallel, keeping repository order.
    let (status, executed) = harness
        .request("POST", "/api/v1/projects/orbit/orbit/exec", Some(json!({"executable": python(),
            "args": ["-c", "import pathlib, sys; t = pathlib.Path('README.md').read_text(); print(t.strip()); sys.exit(3 if t.startswith('lib') else 0)"],
            "parallel": true})))
        .await;
    assert_eq!(status, StatusCode::OK, "{executed}");
    assert_eq!(executed["kind"], "exec");
    let results = executed["results"].as_array().unwrap();
    assert_eq!(results[0]["repository_id"], "app");
    assert_eq!(results[0]["status"], "succeeded", "{}", results[0]);
    assert!(results[0]["stdout_excerpt"]
        .as_str()
        .unwrap()
        .contains("app fixture"));
    assert_eq!(results[1]["status"], "failed");
    assert_eq!(results[1]["exit_code"], 3);

    let (status, refused) = harness
        .request(
            "POST",
            "/api/v1/projects/orbit/orbit/exec",
            Some(json!({"executable": python(), "repositories": ["nope"]})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(refused["error"].as_str().unwrap().contains("nope"));
    let (status, _) = harness
        .request(
            "POST",
            "/api/v1/projects/orbit/orbit/exec",
            Some(json!({"executable": python(), "timeout_seconds": 0})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // A recipe runs where the manifest defines it and is skipped elsewhere.
    let (status, ran) = harness
        .request(
            "POST",
            "/api/v1/projects/orbit/orbit/run",
            Some(json!({"recipe": "test"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ran}");
    assert_eq!(ran["results"][0]["status"], "succeeded");
    assert!(ran["results"][0]["stdout_excerpt"]
        .as_str()
        .unwrap()
        .contains("app tests ran"));
    assert_eq!(ran["results"][1]["status"], "skipped");
    let (status, _) = harness
        .request(
            "POST",
            "/api/v1/projects/orbit/orbit/run",
            Some(json!({"recipe": "lint"})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // The sandbox plan lists only the project's checkouts.
    let (status, plan) = harness
        .request("GET", "/api/v1/projects/orbit/orbit/sandbox", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["network"], "open");
    let mounted: Vec<&str> = plan["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["repository_id"].as_str().unwrap())
        .collect();
    assert_eq!(mounted, ["app", "lib"]);
    assert!(!plan.to_string().contains("unrelated"));
    assert!(Path::new(plan["home"].as_str().unwrap()).is_dir());
    let (_, closed) = harness
        .request(
            "GET",
            "/api/v1/projects/orbit/orbit/sandbox?network=none",
            None,
        )
        .await;
    assert_eq!(closed["network"], "none");
    let (status, _) = harness
        .request(
            "GET",
            "/api/v1/projects/orbit/orbit/sandbox?network=wide",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // A missing checkout is reported, skipped by exec and left out of the plan;
    // sync without fetch leaves present checkouts alone.
    fs::remove_dir_all(&lib).unwrap();
    let (_, orbit) = harness
        .request("GET", "/api/v1/projects/orbit/orbit", None)
        .await;
    assert_eq!(orbit["repositories"][1]["present"], false);
    let (_, executed) = harness
        .request(
            "POST",
            "/api/v1/projects/orbit/orbit/exec",
            Some(json!({"executable": python(), "args": ["-c", "pass"]})),
        )
        .await;
    assert_eq!(executed["results"][1]["status"], "skipped");
    let (_, plan) = harness
        .request("GET", "/api/v1/projects/orbit/orbit/sandbox", None)
        .await;
    assert_eq!(plan["repositories"].as_array().unwrap().len(), 1);
    let (status, synced) = harness
        .request(
            "POST",
            "/api/v1/projects/orbit/orbit/sync",
            Some(json!({"repositories": ["app"], "fetch": false})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{synced}");
    assert_eq!(synced["results"][0]["action"], "unchanged");

    let (_, events) = harness
        .request("GET", "/api/v1/projects/orbit/events", None)
        .await;
    let kinds: Vec<&str> = events
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    for kind in ["orbit.executed", "orbit.recipe_ran", "orbit.synced"] {
        assert!(kinds.contains(&kind), "{kind} missing from {kinds:?}");
    }
    // Events summarize outcomes and never carry output.
    assert!(!events.to_string().contains("app fixture"));
}

fn git_out(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// ADR 0079: tidy previews, stashes (never `.luuna/`, never ignored files),
/// restores exactly, and ignores untracked output in this checkout only.
#[tokio::test]
async fn tidy_sets_a_developers_changes_aside_and_brings_them_back() {
    let harness = Harness::new();
    let workspace = tempfile::tempdir().unwrap();
    let app = workspace.path().join("app");
    repository(&app, "app");
    fs::write(app.join(".gitignore"), "ignored.log\n").unwrap();
    git(&app, &["add", ".gitignore"]);
    git(&app, &["commit", "-q", "-m", "ignore"]);
    let (status, view) = harness
        .request(
            "POST",
            "/api/v1/projects",
            Some(json!({"id": "tidy", "name": "Tidy", "repositories": [
            {"id": "app", "path": app.to_string_lossy()}]})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{view}");
    let tidy = |action: &'static str| {
        let harness = &harness;
        async move {
            harness
                .request(
                    "POST",
                    "/api/v1/projects/tidy/orbit/tidy",
                    Some(json!({"action": action})),
                )
                .await
        }
    };

    // Clean, with only Luuna's own store changed: ready.
    fs::create_dir_all(app.join(".luuna/missions")).unwrap();
    fs::write(app.join(".luuna/missions/issue.json"), "{}").unwrap();
    let (status, preview) = tidy("preview").await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["kind"], "tidy");
    let result = &preview["results"][0];
    assert_eq!(result["status"], "succeeded", "{preview}");
    assert_eq!(result["action"], "ready", "{preview}");
    assert!(
        result["reason"].as_str().unwrap().contains(".luuna/"),
        "{preview}"
    );

    // A developer's staged, unstaged and untracked work, plus ignored output.
    fs::write(app.join("README.md"), "edited\n").unwrap();
    fs::write(app.join("staged.txt"), "staged\n").unwrap();
    git(&app, &["add", "staged.txt"]);
    fs::write(app.join("notes.txt"), "untracked\n").unwrap();
    fs::write(app.join("ignored.log"), "ignored\n").unwrap();
    let (_, preview) = tidy("preview").await;
    let result = &preview["results"][0];
    assert_eq!(result["action"], "needs tidy", "{preview}");
    let excerpt = result["stdout_excerpt"].as_str().unwrap();
    assert!(
        excerpt.contains("README.md")
            && excerpt.contains("notes.txt")
            && excerpt.contains("staged.txt"),
        "{excerpt}"
    );
    assert!(!excerpt.contains(".luuna"), "{excerpt}");
    // The preview changed nothing.
    assert_eq!(
        fs::read_to_string(app.join("README.md")).unwrap(),
        "edited\n"
    );

    // Untracked-only ignore is refused while tracked files changed.
    let (_, refused) = tidy("ignore_untracked").await;
    assert_eq!(refused["results"][0]["status"], "blocked", "{refused}");

    let (status, stashed) = tidy("stash").await;
    assert_eq!(status, StatusCode::OK, "{stashed}");
    assert_eq!(stashed["results"][0]["status"], "succeeded", "{stashed}");
    assert_eq!(stashed["results"][0]["action"], "stashed", "{stashed}");
    assert_eq!(
        fs::read_to_string(app.join("README.md")).unwrap(),
        "app fixture\n"
    );
    assert!(!app.join("notes.txt").exists());
    assert!(!app.join("staged.txt").exists());
    // Ignored files and Luuna's store stay where they are.
    assert!(app.join("ignored.log").exists());
    assert!(app.join(".luuna/missions/issue.json").exists());
    assert!(git_out(&app, &["stash", "list"]).contains("luuna tidy"));
    let (_, ready) = tidy("preview").await;
    assert_eq!(ready["results"][0]["action"], "ready", "{ready}");

    let (status, restored) = tidy("restore").await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["results"][0]["action"], "restored", "{restored}");
    assert_eq!(
        fs::read_to_string(app.join("README.md")).unwrap(),
        "edited\n"
    );
    assert_eq!(
        fs::read_to_string(app.join("notes.txt")).unwrap(),
        "untracked\n"
    );
    // Staged work is staged again.
    assert!(git_out(&app, &["diff", "--cached", "--name-only"]).contains("staged.txt"));
    assert!(git_out(&app, &["stash", "list"]).is_empty());
    let (_, nothing) = tidy("restore").await;
    assert_eq!(nothing["results"][0]["status"], "skipped", "{nothing}");

    // Untracked output only: ignored in this checkout, nothing committed.
    git(&app, &["add", "-A", "--", ".", ":(exclude).luuna"]);
    git(&app, &["commit", "-q", "-m", "work"]);
    fs::create_dir_all(app.join("__pycache__")).unwrap();
    fs::write(app.join("__pycache__/x.pyc"), "x").unwrap();
    fs::write(app.join("report [1].txt"), "x").unwrap();
    let (_, ignored) = tidy("ignore_untracked").await;
    assert_eq!(ignored["results"][0]["action"], "ignored", "{ignored}");
    let exclude = fs::read_to_string(app.join(".git/info/exclude")).unwrap();
    assert!(
        exclude.contains("/__pycache__/") && exclude.contains("/report \\[1\\].txt"),
        "{exclude}"
    );
    let (_, ready) = tidy("preview").await;
    assert_eq!(ready["results"][0]["action"], "ready", "{ready}");
    assert!(git_out(
        &app,
        &["status", "--porcelain", "--", ".", ":(exclude).luuna"]
    )
    .is_empty());
}

/// ADR 0096: the Git tab lists changes, diffs a path, stages, commits, branches
/// and stashes in a registered checkout, refuses option-like and escaping
/// input, and records each action as a project event.
#[tokio::test]
async fn the_git_tab_stages_commits_and_branches_in_a_registered_checkout() {
    let harness = Harness::new();
    let workspace = tempfile::tempdir().unwrap();
    let app = workspace.path().join("app");
    repository(&app, "app");
    git(&app, &["config", "user.name", "Fixture"]);
    git(&app, &["config", "user.email", "fixture@example.invalid"]);
    let (status, view) = harness
        .request(
            "POST",
            "/api/v1/projects",
            Some(json!({"id": "gt", "name": "Git tab", "repositories": [
            {"id": "app", "path": app.to_string_lossy()}]})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{view}");
    fs::write(app.join("README.md"), "edited\n").unwrap();
    fs::write(app.join("new file.txt"), "new\n").unwrap();

    let (status, view) = harness
        .request("GET", "/api/v1/projects/gt/orbit/git", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["repository_id"], "app");
    let panel = &view["panel"];
    assert_eq!(panel["branch"], "main", "{view}");
    let files = panel["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "{view}");
    assert_eq!(panel["log"][0]["subject"], "initial");

    let (status, diff) = harness
        .request(
            "GET",
            "/api/v1/projects/gt/orbit/git/diff?repository=app&path=README.md",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{diff}");
    assert!(diff["diff"].as_str().unwrap().contains("+edited"), "{diff}");
    let (status, diff) = harness
        .request(
            "GET",
            "/api/v1/projects/gt/orbit/git/diff?path=new%20file.txt",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{diff}");
    assert!(diff["diff"].as_str().unwrap().contains("+new"), "{diff}");

    let act = |body: Value| {
        let harness = &harness;
        async move {
            harness
                .request("POST", "/api/v1/projects/gt/orbit/git", Some(body))
                .await
        }
    };
    for refused in [
        json!({"action": "stage", "paths": ["../outside"]}),
        json!({"action": "switch", "branch": "--force"}),
        json!({"action": "commit", "message": "  "}),
        json!({"action": "reset"}),
    ] {
        let (status, body) = act(refused.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused} {body}");
    }
    let (status, view) = act(json!({"action": "stage", "paths": ["README.md"]})).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let staged: Vec<&Value> = view["panel"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["index"] == "M")
        .collect();
    assert_eq!(staged.len(), 1, "{view}");
    let (status, view) = act(json!({"action": "commit", "message": "Edit the readme"})).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["panel"]["log"][0]["subject"], "Edit the readme");
    assert_eq!(view["panel"]["files"].as_array().unwrap().len(), 1);

    let (status, view) = act(json!({"action": "create_branch", "branch": "feature/tab"})).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["panel"]["branch"], "feature/tab");
    let (status, view) = act(json!({"action": "stash", "message": "parked"})).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert!(
        view["panel"]["files"].as_array().unwrap().is_empty(),
        "{view}"
    );
    assert_eq!(view["panel"]["stashes"].as_array().unwrap().len(), 1);
    let (status, view) = act(json!({"action": "switch", "branch": "main"})).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let (status, view) = act(json!({"action": "stash_pop"})).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert!(app.join("new file.txt").exists());

    // An untracked name Git would quote (non-ASCII, a quote) still diffs as a new file.
    fs::write(app.join("café \"q\".txt"), "accent\n").unwrap();
    let (status, diff) = harness
        .request(
            "GET",
            "/api/v1/projects/gt/orbit/git/diff?path=caf%C3%A9%20%22q%22.txt",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{diff}");
    assert!(diff["diff"].as_str().unwrap().contains("+accent"), "{diff}");
    fs::remove_file(app.join("café \"q\".txt")).unwrap();

    // A diff past the preview limit is cut, not refused (here 9 MiB, past the
    // generic 8 MiB output cap too).
    fs::write(app.join("big.txt"), "x".repeat(9 * 1024 * 1024)).unwrap();
    let (status, diff) = harness
        .request(
            "GET",
            "/api/v1/projects/gt/orbit/git/diff?path=big.txt",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{diff}");
    let text = diff["diff"].as_str().unwrap();
    assert!(text.contains("diff cut at"), "{}", &text[..200]);
    assert!(text.len() < 300 * 1024);
    fs::remove_file(app.join("big.txt")).unwrap();

    // Unstaging a staged rename restores both sides: nothing is left staged.
    git(&app, &["add", "--all"]);
    git(&app, &["commit", "-q", "-m", "add new file"]);
    git(&app, &["mv", "README.md", "RENAMED.md"]);
    let (status, view) = act(json!({"action": "unstage", "paths": ["RENAMED.md"]})).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let staged: Vec<&Value> = view["panel"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["index"] != "." && f["index"] != "?")
        .collect();
    assert!(staged.is_empty(), "{view}");
    fs::rename(app.join("RENAMED.md"), app.join("README.md")).unwrap();

    // Push names one explicit, non-forced refspec: a configured forced push
    // refspec cannot rewind the remote.
    let remote = workspace.path().join("remote.git");
    git(
        workspace.path(),
        &["init", "-q", "--bare", remote.to_str().unwrap()],
    );
    git(&app, &["remote", "add", "backup", remote.to_str().unwrap()]);
    git(&app, &["push", "-q", "-u", "backup", "main"]);
    let pushed = git_out(&remote, &["rev-parse", "refs/heads/main"]);
    // feature/tab lacks main's last commit, so this refspec would rewind main.
    git(
        &app,
        &[
            "config",
            "remote.backup.push",
            "+refs/heads/feature/tab:refs/heads/main",
        ],
    );
    let (status, view) = act(json!({"action": "push"})).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["panel"]["upstream"]["name"], "backup/main", "{view}");
    assert_eq!(git_out(&remote, &["rev-parse", "refs/heads/main"]), pushed);

    let (_, events) = harness
        .request("GET", "/api/v1/projects/gt/events", None)
        .await;
    let recorded = events.to_string();
    assert!(recorded.contains("orbit.git"), "{recorded}");
}
