//! The free-disk guard of ADR 0109 (luuna-109a). It lives in its own test
//! binary because it sets `LUUNA_MIN_FREE_DISK_MB` for the whole process.
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use luuna_runtime::{router, AppState, RuntimeConfig};
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "synthetic-test-token-with-at-least-32-bytes";

#[tokio::test]
async fn a_writer_is_refused_with_a_reason_below_the_free_disk_threshold() {
    // No disk has a billion MiB free, so every writer start is below it.
    std::env::set_var("LUUNA_MIN_FREE_DISK_MB", "1000000000");
    let root = tempfile::tempdir().unwrap();
    let state = AppState::open(RuntimeConfig {
        data_dir: root.path().join("data"),
        pi_program: "node".into(),
        pi_launcher_args: vec![],
        git_program: "git".into(),
        provider: None,
        model: None,
        token: TOKEN.into(),
        max_run_seconds: 10,
    })
    .unwrap();
    let app = router(state);
    for (path, body) in [
        ("/api/v1/runs/run-anything/implement", None),
        (
            "/api/v1/runs/run-anything/repair",
            Some(json!({"candidate_hash": "0".repeat(64)})),
        ),
    ] {
        let mut request = Request::builder()
            .method("POST")
            .uri(path)
            .header("Authorization", format!("Bearer {TOKEN}"));
        if body.is_some() {
            request = request.header("Content-Type", "application/json");
        }
        let response = app
            .clone()
            .oneshot(
                request
                    .body(body.map_or_else(Body::empty, |b: Value| Body::from(b.to_string())))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await.unwrap())
                .unwrap();
        assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{path}: {body}");
        let error = body["error"].as_str().unwrap();
        assert!(error.contains("not enough free disk space"), "{error}");
        assert!(error.contains("LUUNA_MIN_FREE_DISK_MB"), "{error}");
    }
}
