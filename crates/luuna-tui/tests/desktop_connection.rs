//! `lu desktop-connection`, the desktop app's only automatic start (ADR 0065), against a fake
//! runtime: it mints a token when none is saved, never hands over a token the runtime rejects,
//! refuses a custom LUUNA_URL, and prints nothing but its one JSON line on stdout.
mod support;
use luuna_tui::setup::desktop_connection_with;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use support::{serve, status, Request};

/// Saves private settings the way `lu init` does: owner-only JSON.
fn save(private: &Path, vars: &[(&str, &str)]) {
    std::fs::create_dir_all(private).unwrap();
    let path = private.join("environment.json");
    let map: BTreeMap<&str, &str> = vars.iter().copied().collect();
    std::fs::write(&path, serde_json::to_vec(&map).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn saved_token(private: &Path) -> Option<String> {
    let text = std::fs::read(private.join("environment.json")).ok()?;
    let vars: BTreeMap<String, String> = serde_json::from_slice(&text).ok()?;
    vars.get("LUUNA_API_TOKEN").cloned()
}

fn bearer(request: &Request) -> Option<String> {
    request
        .header("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::to_owned)
}

#[tokio::test(flavor = "multi_thread")]
async fn no_saved_token_mints_one_and_prints_one_json_line() {
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    let checked = private.clone();
    // Nothing answers the first health check, so the token is minted; the runtime is up by the
    // second one (as if another launch started it), so no runtime executable is spawned.
    let health = Arc::new(AtomicUsize::new(0));
    let probes = health.clone();
    let mock =
        serve(
            move |request: &Request| match (request.method.as_str(), request.path.as_str()) {
                ("GET", "/api/v1/health") if probes.fetch_add(1, Ordering::SeqCst) == 0 => {
                    status(503, r#"{"error":"starting"}"#)
                }
                ("GET", "/api/v1/health") => support::json(json!({"status":"ok"})),
                ("GET", "/api/v1/projects") if bearer(request) == saved_token(&checked) => {
                    support::json(json!([]))
                }
                _ => status(401, r#"{"error":"unauthorized"}"#),
            },
        );
    let url = mock.url();
    let line = desktop_connection_with(&|_| None, &url, private.clone())
        .await
        .expect("a connection line");
    assert!(!line.contains('\n'), "exactly one line: {line}");
    let connection: Value = serde_json::from_str(&line).unwrap();
    let token = saved_token(&private).expect("the minted token is saved");
    assert_eq!(token.len(), 64);
    assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(connection, json!({"url": url, "token": token}));
    assert!(health.load(Ordering::SeqCst) >= 2);
}

/// luuna-2a39: a runtime that answers health with 503 is starting. Luuna waits for it to become
/// ready and never spawns a second runtime beside it (none is installed beside the test binary,
/// so a spawn would fail with a missing-executable error).
#[tokio::test(flavor = "multi_thread")]
async fn a_runtime_still_starting_is_waited_for_and_never_joined_by_a_second() {
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    save(&private, &[("LUUNA_API_TOKEN", "saved-token")]);
    let health = Arc::new(AtomicUsize::new(0));
    let probes = health.clone();
    let mock =
        serve(
            move |request: &Request| match (request.method.as_str(), request.path.as_str()) {
                ("GET", "/api/v1/health") if probes.fetch_add(1, Ordering::SeqCst) < 6 => {
                    status(503, r#"{"status":"starting"}"#)
                }
                ("GET", "/api/v1/health") => support::json(json!({"status":"ok"})),
                ("GET", "/api/v1/projects")
                    if bearer(request).as_deref() == Some("saved-token") =>
                {
                    support::json(json!([]))
                }
                _ => status(401, r#"{"error":"unauthorized"}"#),
            },
        );
    let url = mock.url();
    let line = desktop_connection_with(&|_| None, &url, private)
        .await
        .expect("a connection to the runtime once it is ready");
    let connection: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(connection, json!({"url": url, "token": "saved-token"}));
    assert!(health.load(Ordering::SeqCst) >= 7);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_token_is_an_error_and_never_handed_over() {
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    save(
        &private,
        &[("LUUNA_API_TOKEN", "stale-token-from-an-earlier-runtime")],
    );
    let mock = serve(|request: &Request| match request.path.as_str() {
        "/api/v1/health" => support::json(json!({"status":"ok"})),
        _ => status(401, r#"{"error":"unauthorized"}"#),
    });
    let error = desktop_connection_with(&|_| None, &mock.url(), private.clone())
        .await
        .expect_err("a rejected token is refused");
    let message = error.to_string();
    assert!(message.contains("rejects the service token"), "{message}");
    assert!(
        !message.contains("stale-token"),
        "the token never appears: {message}"
    );
    // The check used the saved token, and the saved settings were left alone.
    assert!(mock.take().iter().any(|r| r.path == "/api/v1/projects"
        && bearer(r).as_deref() == Some("stale-token-from-an-earlier-runtime")));
    assert_eq!(
        saved_token(&private).as_deref(),
        Some("stale-token-from-an-earlier-runtime")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_custom_luuna_url_is_refused_before_anything_is_contacted() {
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    save(&private, &[("LUUNA_API_TOKEN", "saved-token")]);
    let mock = serve(|_: &Request| support::json(json!({"status":"ok"})));
    let custom = "http://127.0.0.1:9";
    let env = |name: &str| (name == "LUUNA_URL").then(|| custom.to_string());
    let error = desktop_connection_with(&env, &mock.url(), private)
        .await
        .expect_err("only the default runtime is started");
    assert!(error.to_string().contains("unset LUUNA_URL"), "{error}");
    assert!(mock.take().is_empty(), "nothing was contacted");
}

/// The built binary: a refusal goes to stderr with a failing exit, and stdout, which the desktop
/// parses as the connection, stays empty.
#[test]
fn the_command_prints_nothing_on_stdout_when_it_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_luuna-tui"))
        .arg("desktop-connection")
        .current_dir(dir.path())
        .env("HOME", dir.path().join("home"))
        .env("LUUNA_TUI_CONFIG", dir.path().join("config/tui.json"))
        .env("LUUNA_KEYCHAIN", "off")
        .env("LUUNA_URL", "http://127.0.0.1:9")
        .env("LUUNA_API_TOKEN", "desktop-connection-fixture-token")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("LUUNA_DATA_DIR")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        output.stdout.is_empty(),
        "stdout: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Luuna desktop connection:") && stderr.contains("unset LUUNA_URL"),
        "{stderr}"
    );
    assert!(
        !stderr.contains("desktop-connection-fixture-token"),
        "{stderr}"
    );
}
