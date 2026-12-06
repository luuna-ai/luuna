//! The autonomy setting (ADR 0106 point 1) through the authenticated API: a
//! person sets it by expected revision, pauses and resumes it without one,
//! and the runtime writes the readable project file.
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use luuna_runtime::{router, AppState, RuntimeConfig};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};
use tower::ServiceExt;

const TOKEN: &str = "synthetic-test-token-with-at-least-32-bytes";

async fn call(app: &Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("Authorization", format!("Bearer {TOKEN}"));
    if body.is_some() {
        request = request.header("Content-Type", "application/json");
    }
    let response = app
        .clone()
        .oneshot(
            request
                .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .status()
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn a_person_sets_pauses_and_resumes_autonomy() {
    let root = std::env::temp_dir().join(format!("luuna-autonomy-{}", uuid::Uuid::new_v4()));
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("README.md"), "fixture\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "initial"]);
    git(
        &repo,
        &["remote", "add", "origin", "https://example.invalid/app.git"],
    );
    let data = root.join("data");
    let state = AppState::open(RuntimeConfig {
        data_dir: data.clone(),
        pi_program: "pi".into(),
        pi_launcher_args: vec![],
        git_program: "git".into(),
        provider: None,
        model: None,
        token: TOKEN.into(),
        max_run_seconds: 10,
    })
    .unwrap();
    let app = router(state);
    let (status, view) = call(
        &app,
        "POST",
        "/api/v1/projects",
        Some(json!({"id":"fixture","name":"Fixture","repositories":[{"id":"app","path":repo.to_string_lossy()}]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{view}");

    let path = "/api/v1/projects/fixture/autonomy";
    let (status, view) = call(&app, "GET", path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["revision"], 0);
    assert!(view["setting"].is_null());

    let (status, _) = call(
        &app,
        "POST",
        &format!("{path}/pause"),
        Some(json!({"by": "Ada"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "nothing to pause");

    let (status, _) = call(
        &app,
        "PUT",
        path,
        Some(json!({"expected_revision": 0, "acknowledged_by": "agent:claude", "setting": {"schema": "luuna-autonomy/1", "enabled": true}})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = call(
        &app,
        "PUT",
        path,
        Some(json!({"expected_revision": 0, "acknowledged_by": "Ada", "setting": {"schema": "luuna-autonomy/1", "max_concurrent": 0}})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, set) = call(
        &app,
        "PUT",
        path,
        Some(json!({"expected_revision": 0, "acknowledged_by": "Ada", "setting": {"schema": "luuna-autonomy/1", "enabled": true, "level": "propose"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{set}");
    assert_eq!(set["revision"], 1);
    assert_eq!(set["setting"]["max_new_per_day"], 20);
    assert!(set["hash"].as_str().unwrap().starts_with("sha256:"));

    let (status, _) = call(
        &app,
        "PUT",
        path,
        Some(json!({"expected_revision": 0, "acknowledged_by": "Ada", "setting": null})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, paused) = call(
        &app,
        "POST",
        &format!("{path}/pause"),
        Some(json!({"by": "Ada", "reason": "going out"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(paused["revision"], 2);
    assert_eq!(paused["setting"]["paused"], true);
    let file: Value =
        serde_json::from_slice(&fs::read(data.join("projects/fixture/autonomy.json")).unwrap())
            .unwrap();
    assert_eq!(file["revision"], 2);

    let (status, resumed) = call(
        &app,
        "POST",
        &format!("{path}/resume"),
        Some(json!({"by": "Ada"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resumed["setting"]["paused"], false);
    assert_eq!(resumed["hash"], set["hash"]);

    let (_, events) = call(&app, "GET", "/api/v1/projects/fixture/events", None).await;
    let kinds: Vec<&str> = events
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|e| e["type"].as_str())
                .filter(|k| matches!(*k, "autonomy.set" | "autonomy.paused" | "autonomy.resumed"))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        kinds,
        ["autonomy.set", "autonomy.paused", "autonomy.resumed"]
    );
    let _ = fs::remove_dir_all(root);
}
