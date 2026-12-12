mod support;
use luuna_tui::setup::git;
use std::process::Command;

#[tokio::test]
async fn explicit_stash_preserves_tracked_and_untracked_work_and_can_be_restored() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.name", "Fixture"],
        vec!["config", "user.email", "fixture@example.invalid"],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .unwrap()
            .success());
    }
    std::fs::write(root.join("tracked"), "original\n").unwrap();
    git(root, &["add", "tracked"]).await.unwrap();
    git(root, &["commit", "-qm", "fixture"]).await.unwrap();
    std::fs::write(root.join("tracked"), "developer edit\n").unwrap();
    std::fs::write(root.join("untracked"), "new work\n").unwrap();
    assert!(!git(root, &["status", "--short"]).await.unwrap().is_empty());
    git(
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
    .unwrap();
    assert!(git(root, &["status", "--short"]).await.unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(root.join("tracked")).unwrap(),
        "original\n"
    );
    assert!(!root.join("untracked").exists());
    git(root, &["stash", "pop"]).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("tracked")).unwrap(),
        "developer edit\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("untracked")).unwrap(),
        "new work\n"
    );
}

#[test]
fn configuration_command_writes_to_the_selected_file_and_rejects_invalid_edits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new/tui.json");
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_luuna-tui"))
            .args(args)
            .env("LUUNA_TUI_CONFIG", &path)
            .output()
            .unwrap()
    };
    let saved = invoke(&["config", "set", "keyboard_enhancement", "false"]);
    assert!(
        saved.status.success(),
        "{}",
        String::from_utf8_lossy(&saved.stderr)
    );
    let before = std::fs::read(&path).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&before).unwrap()["keyboard_enhancement"],
        false
    );
    assert!(!invoke(&["config", "set", "keyboard_enhancement", "42"])
        .status
        .success());
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[tokio::test]
async fn setup_checks_the_existing_runtimes_authenticated_diagnostics() {
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
    };
    let paths = Arc::new(Mutex::new(Vec::new()));
    let seen = paths.clone();
    let server = support::serve(move |request| {
        assert_eq!(
            request.header("authorization"),
            Some("Bearer synthetic-service-token")
        );
        seen.lock().unwrap().push(request.path.clone());
        match request.path.as_str() {
            "/api/v1/health" => support::json(serde_json::json!({"status":"ok"})),
            "/api/v1/doctor" => support::json(serde_json::json!({"ok":true,"items":[]})),
            _ => panic!("unexpected setup request: {}", request.path),
        }
    });
    let vars = BTreeMap::from([
        ("LUUNA_URL".into(), server.url()),
        ("LUUNA_API_TOKEN".into(), "synthetic-service-token".into()),
    ]);
    luuna_tui::setup::ensure_runtime(&vars).await.unwrap();
    assert_eq!(
        *paths.lock().unwrap(),
        vec!["/api/v1/health", "/api/v1/doctor"]
    );
}

#[test]
fn help_still_works_without_a_home_directory_or_saved_settings() {
    let result = Command::new(env!("CARGO_BIN_EXE_luuna-tui"))
        .arg("--help")
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("APPDATA")
        .env_remove("LUUNA_TUI_CONFIG")
        .env_remove("LUUNA_PRIVATE_SETTINGS_LOADED")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!result.stdout.is_empty());
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "downloads the latest Pi dependency graph; run explicitly"]
async fn installed_setup_installs_the_latest_pi_without_a_source_checkout() {
    const CHILD: &str = "LUUNA_TEST_EMBEDDED_BOOTSTRAP";
    if std::env::var_os(CHILD).is_some() {
        let release = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
        assert!(!release.join("tools/pi/package-lock.json").exists());
        let mut vars = std::collections::BTreeMap::new();
        luuna_tui::setup::prepare(&release, &mut vars)
            .await
            .unwrap();
        let arguments: Vec<String> = serde_json::from_str(&vars["LUUNA_PI_ARGS_JSON"]).unwrap();
        let output = Command::new(&vars["LUUNA_PI_COMMAND"])
            .args(&arguments)
            .arg("--version")
            .output()
            .unwrap();
        assert!(output.status.success(), "Pi version probe failed");
        let latest = Command::new("npm")
            .args(["view", "@earendil-works/pi-coding-agent", "version"])
            .output()
            .unwrap();
        assert!(latest.status.success(), "npm view failed");
        let latest = String::from_utf8_lossy(&latest.stdout).trim().to_owned();
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), latest);
        // A later launch brings an older Luuna-owned Pi up to the latest release.
        let tools = luuna_tui::setup::directory().unwrap().join("tools");
        let downgraded = Command::new("npm")
            .args([
                "install",
                "--ignore-scripts",
                "--no-audit",
                "--no-fund",
                "--no-save",
                "@earendil-works/pi-coding-agent@1.3.0",
            ])
            .current_dir(tools.join("pi"))
            .output()
            .unwrap();
        assert!(downgraded.status.success(), "installing Pi 1.3.0 failed");
        let pi_command = vars["LUUNA_PI_COMMAND"].clone();
        let version = || {
            let output = Command::new(&pi_command)
                .args(&arguments)
                .arg("--version")
                .output()
                .unwrap();
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        assert_eq!(version(), "1.3.0");
        // Checked today: a launch leaves it alone until a day has passed.
        luuna_tui::setup::update_owned_pi(&vars, None).await;
        assert_eq!(version(), "1.3.0");
        // Another process is installing Pi: a launch waits for it, then
        // updates as usual.
        std::fs::remove_file(tools.join(".pi-latest-checked")).unwrap();
        let held = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(tools.join(".pi-install.lock"))
            .unwrap();
        held.lock().unwrap();
        let release_lock = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(2));
            drop(held);
        });
        let started = std::time::Instant::now();
        let path = std::env::var_os("PATH");
        luuna_tui::setup::update_owned_pi(&vars, path.as_deref()).await;
        release_lock.join().unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_secs(2));
        assert_eq!(version(), latest);
        assert!(!tools.join("pi.next").exists() && !tools.join("pi.old").exists());
        // Init on the latest release keeps the installed tree.
        let marker = tools.join("pi/kept");
        std::fs::write(&marker, "").unwrap();
        luuna_tui::setup::prepare(&release, &mut vars)
            .await
            .unwrap();
        assert!(marker.exists(), "an up-to-date Pi was reinstalled");
        assert_eq!(version(), latest);
        // A damaged install whose manifest still names the latest release is
        // repaired by init.
        std::fs::remove_file(&arguments[0]).unwrap();
        luuna_tui::setup::prepare(&release, &mut vars)
            .await
            .unwrap();
        assert_eq!(version(), latest);
        let saved = luuna_tui::setup::directory()
            .unwrap()
            .join("environment.json");
        assert!(luuna_tui::setup::load(&saved)
            .unwrap()
            .contains_key("LUUNA_API_TOKEN"));
        return;
    }
    // Tool installation is sizeable. Use disk-backed temporary storage, never /tmp.
    let dir = tempfile::tempdir_in("/var/tmp").unwrap();
    let release = dir.path().join("release/bin");
    std::fs::create_dir_all(&release).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "installed_setup_installs_the_latest_pi_without_a_source_checkout",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env(CHILD, &release)
        .env("HOME", dir.path().join("home"))
        .env("LUUNA_TUI_CONFIG", dir.path().join("config/tui.json"))
        .env("OPENROUTER_API_KEY", "synthetic-unused-provider-key");
    for name in [
        "LUUNA_API_TOKEN",
        "LUUNA_PI_COMMAND",
        "LUUNA_PI_ARGS_JSON",
        "LUUNA_BUN",
        "LUUNA_COMPONENTS_ROOT",
        "LUUNA_PI_AUTH_FILE",
    ] {
        child.env_remove(name);
    }
    assert!(
        child.status().unwrap().success(),
        "Disposable first-run setup failed"
    );
}

#[test]
fn minted_tokens_are_long_random_and_different() {
    let first = luuna_tui::setup::mint_token().unwrap();
    let second = luuna_tui::setup::mint_token().unwrap();
    assert_eq!(first.len(), 64);
    assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(first, second);
}

fn closed_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

#[tokio::test]
async fn a_token_is_minted_and_saved_when_none_is_set_and_nothing_answers() {
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    let url = closed_url();
    let mut vars = BTreeMap::new();
    let minted =
        luuna_tui::setup::mint_service_token(&mut vars, |_| None, &url, || Ok(private.clone()))
            .await
            .unwrap();
    assert!(minted);
    let token = vars["LUUNA_API_TOKEN"].clone();
    assert_eq!(token.len(), 64);
    let saved = luuna_tui::setup::load(&private.join("environment.json")).unwrap();
    assert_eq!(saved.get("LUUNA_API_TOKEN"), Some(&token));
    assert!(saved.contains_key("LUUNA_DATA_DIR"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&private.join("environment.json")), 0o600);
        assert_eq!(mode(&private), 0o700);
    }
    // A second launch keeps the saved token.
    let again =
        luuna_tui::setup::mint_service_token(&mut vars, |_| None, &url, || Ok(private.clone()))
            .await
            .unwrap();
    assert!(!again);
    assert_eq!(vars["LUUNA_API_TOKEN"], token);
}

#[tokio::test]
async fn no_token_is_minted_over_a_set_token_another_url_or_a_running_runtime() {
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    let url = closed_url();
    let unused = || -> std::io::Result<std::path::PathBuf> { panic!("nothing should be saved") };
    // An explicit LUUNA_API_TOKEN wins.
    let mut vars = BTreeMap::new();
    let env = |name: &str| (name == "LUUNA_API_TOKEN").then(|| "explicit".to_string());
    assert!(
        !luuna_tui::setup::mint_service_token(&mut vars, env, &url, unused)
            .await
            .unwrap()
    );
    // A runtime elsewhere is not Luuna's to give a token.
    let env = |name: &str| (name == "LUUNA_URL").then(|| "http://127.0.0.1:1".to_string());
    assert!(
        !luuna_tui::setup::mint_service_token(&mut vars, env, &url, unused)
            .await
            .unwrap()
    );
    // A runtime someone started by hand already has a token Luuna cannot know.
    let server = support::serve(|request| match request.path.as_str() {
        "/api/v1/health" | "/health" => support::json(serde_json::json!({"status":"ok"})),
        other => panic!("unexpected request: {other}"),
    });
    let running = server.url();
    assert!(!luuna_tui::setup::mint_service_token(
        &mut vars,
        |_| None,
        &running,
        || Ok(private.clone())
    )
    .await
    .unwrap());
    assert!(vars.is_empty());
    assert!(!private.exists());
}

#[test]
fn help_never_mints_a_token() {
    let dir = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_luuna-tui"))
        .args(["doctor", "--help"])
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path().join("config"))
        .env_remove("LUUNA_TUI_CONFIG")
        .env_remove("LUUNA_API_TOKEN")
        .env_remove("LUUNA_URL")
        .env_remove("LUUNA_PRIVATE_SETTINGS_LOADED")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    // Nothing is created: no private folder, token or settings file.
    assert!(!dir.path().join("config").exists());
}

#[tokio::test]
async fn concurrent_first_launches_share_one_token() {
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    let url = closed_url();
    let launch = || {
        let private = private.clone();
        let url = url.clone();
        async move {
            let mut vars = BTreeMap::new();
            luuna_tui::setup::mint_service_token(&mut vars, |_| None, &url, || Ok(private))
                .await
                .unwrap();
            vars
        }
    };
    let launches = tokio::join!(launch(), launch(), launch());
    let saved = luuna_tui::setup::load(&private.join("environment.json")).unwrap();
    // Every launch ends with the saved token and data folder.
    for vars in [&launches.0, &launches.1, &launches.2] {
        assert_eq!(vars, &saved);
    }
    assert!(!private.join(".mint.lock").exists());
}

#[tokio::test]
async fn init_stops_the_runtime_it_started_so_new_settings_apply() {
    use std::collections::BTreeMap;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let stopped = Arc::new(AtomicBool::new(false));
    let seen = stopped.clone();
    let server = support::serve(move |request| match request.path.as_str() {
        "/api/v1/health" | "/health" if !seen.load(Ordering::SeqCst) => {
            support::json(serde_json::json!({"status":"ok"}))
        }
        "/api/v1/projects" if !seen.load(Ordering::SeqCst) => {
            support::json(serde_json::json!({"projects":[]}))
        }
        "/api/v1/shutdown" => {
            assert_eq!(
                request.header("authorization"),
                Some("Bearer saved-service-token-0123456789abcdef")
            );
            seen.store(true, Ordering::SeqCst);
            support::json(serde_json::json!({"status":"shutting_down"}))
        }
        _ => support::status(503, "{\"error\":\"stopped\"}"),
    });
    let vars = BTreeMap::from([(
        "LUUNA_API_TOKEN".to_string(),
        "saved-service-token-0123456789abcdef".to_string(),
    )]);
    luuna_tui::setup::stop_owned_runtime(&vars, &server.url())
        .await
        .unwrap();
    assert!(stopped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_runtime_another_launch_started_is_adopted_with_its_saved_settings() {
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    let url = closed_url();
    let mut first = BTreeMap::new();
    luuna_tui::setup::mint_service_token(&mut first, |_| None, &url, || Ok(private.clone()))
        .await
        .unwrap();
    // The first launch's runtime now answers.
    let server = support::serve(|request| match request.path.as_str() {
        "/api/v1/health" | "/health" => support::json(serde_json::json!({"status":"ok"})),
        other => panic!("unexpected request: {other}"),
    });
    let mut second = BTreeMap::new();
    let minted = luuna_tui::setup::mint_service_token(
        &mut second,
        |_| None,
        &server.url(),
        || Ok(private.clone()),
    )
    .await
    .unwrap();
    assert!(!minted);
    assert_eq!(second, first);
}

#[tokio::test]
async fn a_runtime_that_rejects_the_saved_token_is_not_stopped() {
    use std::collections::BTreeMap;
    let server = support::serve(|request| match request.path.as_str() {
        "/api/v1/health" | "/health" => support::json(serde_json::json!({"status":"ok"})),
        "/api/v1/projects" => support::status(401, "{\"error\":\"authentication required\"}"),
        other => panic!("unexpected request: {other}"),
    });
    let vars = BTreeMap::from([(
        "LUUNA_API_TOKEN".to_string(),
        "saved-service-token-0123456789abcdef".to_string(),
    )]);
    luuna_tui::setup::stop_owned_runtime(&vars, &server.url())
        .await
        .unwrap();
}

fn lu(home: &std::path::Path, args: &[&str], stdin: &str, env: &[(&str, &str)]) -> (bool, String) {
    use std::io::Write as _;
    let mut command = Command::new(env!("CARGO_BIN_EXE_luuna-tui"));
    command
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env_remove("LUUNA_TUI_CONFIG")
        .env_remove("LUUNA_PRIVATE_SETTINGS_LOADED")
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("LUUNA_KEYCHAIN")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (name, value) in env {
        command.env(name, value);
    }
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

#[test]
fn auth_saves_to_the_settings_file_without_a_keychain_and_never_shows_the_value() {
    let dir = tempfile::tempdir().unwrap();
    let off = [("LUUNA_KEYCHAIN", "off")];
    let (ok, text) = lu(
        dir.path(),
        &["auth", "set", "OPENROUTER_API_KEY"],
        "sk-or-secret-1\n",
        &off,
    );
    assert!(ok, "{text}");
    assert!(text.contains("private settings file"), "{text}");
    let saved =
        luuna_tui::setup::load(&dir.path().join("config/luuna/private/environment.json")).unwrap();
    assert_eq!(saved["OPENROUTER_API_KEY"], "sk-or-secret-1");
    let (ok, text) = lu(dir.path(), &["auth", "status"], "", &off);
    assert!(ok, "{text}");
    assert!(
        text.contains("OPENROUTER_API_KEY   private settings file"),
        "{text}"
    );
    assert!(text.contains("ANTHROPIC_API_KEY    not set"), "{text}");
    assert!(!text.contains("sk-or-secret-1"), "{text}");
    let exported = [("LUUNA_KEYCHAIN", "off"), ("OPENROUTER_API_KEY", "sk-env")];
    let (_, text) = lu(dir.path(), &["auth", "status"], "", &exported);
    assert!(text.contains("OPENROUTER_API_KEY   environment"), "{text}");
    let (ok, text) = lu(
        dir.path(),
        &["auth", "remove", "OPENROUTER_API_KEY"],
        "",
        &off,
    );
    assert!(ok, "{text}");
    let saved =
        luuna_tui::setup::load(&dir.path().join("config/luuna/private/environment.json")).unwrap();
    assert!(!saved.contains_key("OPENROUTER_API_KEY"));
    let (ok, text) = lu(
        dir.path(),
        &["auth", "set", "CLAUDE_CODE_OAUTH_TOKEN"],
        "x\n",
        &off,
    );
    assert!(
        !ok && text.contains("not a credential Luuna keeps"),
        "{text}"
    );
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn auth_keeps_a_key_in_the_secret_service_and_out_of_the_settings_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    // A stand-in `secret-tool` that keeps secrets in a folder, one file per account.
    let bin = dir.path().join("bin");
    let store = dir.path().join("secrets");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&store).unwrap();
    let script = format!(
        "#!/bin/sh\nstore={}\ncase \"$1\" in\n store) shift; while [ \"$1\" != account ]; do shift; done; cat > \"$store/$2\";;\n lookup) cat \"$store/$5\" 2>/dev/null || exit 1;;\n clear) [ -e \"$store/stuck\" ] && exit 1; rm -f \"$store/$5\";;\nesac\n",
        store.display()
    );
    std::fs::write(bin.join("secret-tool"), script).unwrap();
    std::fs::set_permissions(
        bin.join("secret-tool"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let env = [("PATH", path.as_str())];
    let (ok, text) = lu(
        dir.path(),
        &["auth", "set", "OPENROUTER_API_KEY"],
        "sk-or-secret-2\n",
        &env,
    );
    assert!(ok, "{text}");
    assert!(text.contains("Secret Service"), "{text}");
    assert_eq!(
        std::fs::read_to_string(store.join("OPENROUTER_API_KEY")).unwrap(),
        "sk-or-secret-2"
    );
    let file = dir.path().join("config/luuna/private/environment.json");
    let raw = std::fs::read_to_string(&file).unwrap();
    assert!(!raw.contains("sk-or-secret-2"), "{raw}");
    let (_, text) = lu(dir.path(), &["auth", "status"], "", &env);
    assert!(text.contains("OPENROUTER_API_KEY   keychain"), "{text}");
    // A Secret Service that fails to clear: the removal fails and keeps the
    // marker, so a later removal can still delete the secret.
    std::fs::write(store.join("stuck"), "").unwrap();
    let (ok, text) = lu(
        dir.path(),
        &["auth", "remove", "OPENROUTER_API_KEY"],
        "",
        &env,
    );
    assert!(!ok, "{text}");
    assert!(std::fs::read_to_string(&file)
        .unwrap()
        .contains("OPENROUTER_API_KEY"));
    std::fs::remove_file(store.join("stuck")).unwrap();
    let (ok, _) = lu(
        dir.path(),
        &["auth", "remove", "OPENROUTER_API_KEY"],
        "",
        &env,
    );
    assert!(ok);
    assert!(!store.join("OPENROUTER_API_KEY").exists());
}

#[test]
fn concurrent_auth_sets_never_lose_each_others_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let off = [("LUUNA_KEYCHAIN", "off")];
    let names = [
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
        "MISTRAL_API_KEY",
        "GROQ_API_KEY",
        "XAI_API_KEY",
    ];
    // Create the private folder first, as any earlier launch would.
    assert!(
        lu(
            dir.path(),
            &["auth", "set", "OPENROUTER_API_KEY"],
            "sk-or\n",
            &off
        )
        .0
    );
    std::thread::scope(|scope| {
        for name in names {
            let home = dir.path();
            scope.spawn(move || {
                let (ok, text) = lu(
                    home,
                    &["auth", "set", name],
                    &format!("value-{name}\n"),
                    &off,
                );
                assert!(ok, "{name}: {text}");
            });
        }
    });
    let raw =
        std::fs::read_to_string(dir.path().join("config/luuna/private/environment.json")).unwrap();
    for name in names.iter().chain(["OPENROUTER_API_KEY"].iter()) {
        assert!(raw.contains(name), "{name} was lost: {raw}");
    }
}

/// ADR 0070: minting the first token keeps a credential `lu auth set` saved
/// after this launch read its settings.
#[tokio::test]
async fn minting_the_first_token_keeps_credentials_saved_meanwhile() {
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    std::fs::create_dir_all(&private).unwrap();
    // The launch read empty settings; then `lu auth set` saved these.
    let mut vars = BTreeMap::new();
    std::fs::write(
        private.join("environment.json"),
        r#"{"OPENAI_API_KEY":"file-key","LUUNA_KEYCHAIN_NAMES":"OPENROUTER_API_KEY","LUUNA_DATA_DIR":"/elsewhere"}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let private_mode = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(&private, private_mode).unwrap();
        let file_mode = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(private.join("environment.json"), file_mode).unwrap();
    }
    let url = closed_url();
    assert!(luuna_tui::setup::mint_service_token(
        &mut vars,
        |_| None,
        &url,
        || Ok(private.clone())
    )
    .await
    .unwrap());
    let saved = luuna_tui::setup::load(&private.join("environment.json")).unwrap();
    assert_eq!(saved, vars);
    assert_eq!(saved["OPENAI_API_KEY"], "file-key");
    assert_eq!(saved["LUUNA_KEYCHAIN_NAMES"], "OPENROUTER_API_KEY");
    assert_eq!(saved["LUUNA_DATA_DIR"], "/elsewhere");
    assert_eq!(saved["LUUNA_API_TOKEN"].len(), 64);
}

// ADR 0089: one local identity, and OpenAI OAuth as a mode of Luuna's own Pi.
// Every value is synthetic; no note or error may contain a token.
const SHELL_TOKEN: &str = "shell-service-token-0123456789abcdef0123456789abcdef";
const SAVED_TOKEN: &str = "saved-service-token-0123456789abcdef0123456789abcdef";

fn assert_no_token(texts: &[String]) {
    for text in texts {
        assert!(
            !text.contains(SHELL_TOKEN) && !text.contains(SAVED_TOKEN),
            "a token value was printed: {text}"
        );
    }
}

/// Private settings as an earlier `lu init` left them (0600 in a 0700 folder).
fn write_settings(private: &std::path::Path, vars: &[(&str, &str)]) {
    std::fs::create_dir_all(private).unwrap();
    let vars: std::collections::BTreeMap<_, _> = vars.iter().copied().collect();
    let path = private.join("environment.json");
    std::fs::write(&path, serde_json::to_vec(&vars).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(private, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

/// Settings that run Luuna's own Pi from `tools`, as `lu init` saves them.
fn owned_pi_settings(tools: &std::path::Path) -> std::collections::BTreeMap<String, String> {
    let entry = tools.join("pi/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js");
    std::collections::BTreeMap::from([
        (
            "LUUNA_PI_COMMAND".to_owned(),
            "/usr/local/bin/node".to_owned(),
        ),
        (
            "LUUNA_PI_ARGS_JSON".to_owned(),
            serde_json::to_string(&[entry]).unwrap(),
        ),
    ])
}

/// A runtime that answers health and lists projects only for `token`.
fn runtime_accepting(token: &'static str, other: u16) -> support::Mock {
    support::serve(move |request| match request.path.as_str() {
        "/api/v1/health" | "/health" => support::json(serde_json::json!({"status":"ok"})),
        "/api/v1/projects"
            if other == 0
                && request.header("authorization") == Some(&format!("Bearer {token}")) =>
        {
            support::json(serde_json::json!({"projects":[]}))
        }
        "/api/v1/projects" => support::status(other.max(401), "{\"error\":\"refused\"}"),
        path => panic!("unexpected request: {path}"),
    })
}

#[tokio::test]
async fn init_saves_the_identity_the_environment_supplies_instead_of_minting() {
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    let data = dir
        .path()
        .join("launcher-data")
        .to_string_lossy()
        .into_owned();
    let auth = dir
        .path()
        .join("pi-auth.json")
        .to_string_lossy()
        .into_owned();
    let url = closed_url();
    let env = |name: &str| match name {
        "LUUNA_API_TOKEN" => Some(SHELL_TOKEN.to_owned()),
        "LUUNA_DATA_DIR" => Some(data.clone()),
        "LUUNA_PI_AUTH_FILE" => Some(auth.clone()),
        _ => None,
    };
    let mut vars = BTreeMap::new();
    let notes =
        luuna_tui::setup::adopt_environment_identity(&mut vars, env, &url, || Ok(private.clone()))
            .await
            .unwrap();
    let saved = luuna_tui::setup::load(&private.join("environment.json")).unwrap();
    assert_eq!(saved["LUUNA_API_TOKEN"], SHELL_TOKEN);
    assert_eq!(saved["LUUNA_DATA_DIR"], data);
    assert_eq!(saved["LUUNA_PI_AUTH_FILE"], auth);
    assert_eq!(saved, vars);
    assert_eq!(notes.len(), 3, "{notes:?}");
    assert_no_token(&notes);
    // No second identity: a later launch keeps the adopted token.
    assert!(!luuna_tui::setup::mint_service_token(
        &mut vars,
        |_| None,
        &url,
        || Ok(private.clone())
    )
    .await
    .unwrap());
    let saved = luuna_tui::setup::load(&private.join("environment.json")).unwrap();
    assert_eq!(saved["LUUNA_API_TOKEN"], SHELL_TOKEN);
    assert_eq!(saved["LUUNA_DATA_DIR"], data);
}

#[tokio::test]
async fn init_adopts_the_token_and_data_folder_of_the_runtime_that_accepts_them() {
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    let old = dir.path().join("old-data");
    std::fs::create_dir_all(&old).unwrap();
    let old = old.to_string_lossy().into_owned();
    let new = dir
        .path()
        .join("launcher-data")
        .to_string_lossy()
        .into_owned();
    write_settings(
        &private,
        &[("LUUNA_API_TOKEN", SAVED_TOKEN), ("LUUNA_DATA_DIR", &old)],
    );
    let server = runtime_accepting(SHELL_TOKEN, 0);
    let mut vars = luuna_tui::setup::load(&private.join("environment.json")).unwrap();
    let env = |name: &str| match name {
        "LUUNA_API_TOKEN" => Some(SHELL_TOKEN.to_owned()),
        "LUUNA_DATA_DIR" => Some(new.clone()),
        _ => None,
    };
    let notes = luuna_tui::setup::adopt_environment_identity(&mut vars, env, &server.url(), || {
        Ok(private.clone())
    })
    .await
    .unwrap();
    let saved = luuna_tui::setup::load(&private.join("environment.json")).unwrap();
    assert_eq!(saved["LUUNA_API_TOKEN"], SHELL_TOKEN);
    assert_eq!(saved["LUUNA_DATA_DIR"], new);
    assert_eq!(saved, vars);
    assert!(
        notes
            .iter()
            .any(|note| note.contains(&old) && note.contains("left in place")),
        "{notes:?}"
    );
    assert!(std::path::Path::new(&old).is_dir());
    assert_no_token(&notes);
}

#[tokio::test]
async fn init_mints_no_second_identity_beside_a_runtime_started_elsewhere() {
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    let server = support::serve(|request| match request.path.as_str() {
        "/api/v1/health" | "/health" => support::json(serde_json::json!({"status":"ok"})),
        other => panic!("unexpected request: {other}"),
    });
    let mut vars = BTreeMap::new();
    let error = luuna_tui::setup::adopt_environment_identity(
        &mut vars,
        |_| None,
        &server.url(),
        || Ok(private.clone()),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("LUUNA_API_TOKEN") && error.contains("LUUNA_DATA_DIR"),
        "{error}"
    );
    assert!(vars.is_empty());
    assert!(!private.exists());
}

#[tokio::test]
async fn init_refuses_a_supplied_token_the_running_runtime_rejects() {
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    write_settings(
        &private,
        &[
            ("LUUNA_API_TOKEN", SAVED_TOKEN),
            ("LUUNA_DATA_DIR", "/luuna-synthetic/data"),
        ],
    );
    let file = private.join("environment.json");
    let before = std::fs::read(&file).unwrap();
    let server = runtime_accepting(SAVED_TOKEN, 401);
    let mut vars = luuna_tui::setup::load(&file).unwrap();
    let env = |name: &str| (name == "LUUNA_API_TOKEN").then(|| SHELL_TOKEN.to_owned());
    let error = luuna_tui::setup::adopt_environment_identity(&mut vars, env, &server.url(), || {
        Ok(private.clone())
    })
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("split identity"), "{error}");
    assert!(error.contains("Nothing was saved"), "{error}");
    assert_no_token(&[error]);
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[tokio::test]
async fn init_saves_nothing_when_the_running_runtime_cannot_confirm_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    write_settings(&private, &[("LUUNA_API_TOKEN", SAVED_TOKEN)]);
    let file = private.join("environment.json");
    let before = std::fs::read(&file).unwrap();
    let server = runtime_accepting(SHELL_TOKEN, 503);
    let mut vars = luuna_tui::setup::load(&file).unwrap();
    let env = |name: &str| (name == "LUUNA_API_TOKEN").then(|| SHELL_TOKEN.to_owned());
    let error = luuna_tui::setup::adopt_environment_identity(&mut vars, env, &server.url(), || {
        Ok(private.clone())
    })
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("HTTP 503"), "{error}");
    assert!(error.contains("nothing was saved"), "{error}");
    assert!(
        !error.contains("refused"),
        "the runtime's text was repeated: {error}"
    );
    assert_no_token(&[error]);
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[tokio::test]
async fn init_refuses_a_relative_oauth_auth_file() {
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    let env =
        |name: &str| (name == "LUUNA_PI_AUTH_FILE").then(|| "relative/pi-auth.json".to_owned());
    let mut vars = BTreeMap::new();
    let error = luuna_tui::setup::adopt_environment_identity(&mut vars, env, &closed_url(), || {
        Ok(private.clone())
    })
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("absolute"), "{error}");
    assert!(!private.exists());
    // A relative path saved earlier stops the runtime start instead of
    // falling back to an API key.
    let tools = dir.path().join("tools");
    let mut vars = owned_pi_settings(&tools);
    vars.insert("LUUNA_PI_AUTH_FILE".into(), "relative/pi-auth.json".into());
    let error = luuna_tui::setup::owned_pi_launch(&|_: &str| None, &vars, &tools)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("does not fall back to an API key"),
        "{error}"
    );
    assert!(!tools.join("pi-oauth").exists());
}

/// A runtime whose doctor report answers `doctor` for `token` and 401 otherwise.
fn runtime_reporting(token: &'static str, doctor: serde_json::Value) -> support::Mock {
    support::serve(move |request| match request.path.as_str() {
        "/api/v1/health" | "/health" => support::json(serde_json::json!({"status":"ok"})),
        "/api/v1/doctor" if request.header("authorization") == Some(&format!("Bearer {token}")) => {
            support::json(doctor.clone())
        }
        "/api/v1/doctor" => support::status(401, "{\"error\":\"authentication required\"}"),
        path => panic!("unexpected request: {path}"),
    })
}

#[tokio::test]
async fn doctor_names_a_split_identity_when_the_runtime_rejects_the_saved_token() {
    use std::collections::BTreeMap;
    let server = runtime_reporting(SHELL_TOKEN, serde_json::json!({"ok":true,"items":[]}));
    let vars = BTreeMap::from([
        ("LUUNA_API_TOKEN".to_owned(), SAVED_TOKEN.to_owned()),
        (
            "LUUNA_DATA_DIR".to_owned(),
            "/luuna-synthetic/data".to_owned(),
        ),
    ]);
    let notes = luuna_tui::setup::doctor_notes_for(&vars, |_| None, &server.url(), None).await;
    assert!(
        notes
            .iter()
            .any(|note| note.starts_with("Split identity") && note.contains("lu init")),
        "{notes:?}"
    );
    assert_no_token(&notes);
}

#[tokio::test]
async fn doctor_names_a_split_identity_when_the_data_folders_differ() {
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    let running = dir.path().join("launcher-data");
    let kept = dir.path().join("luuna-data");
    std::fs::create_dir_all(&running).unwrap();
    std::fs::create_dir_all(&kept).unwrap();
    let (running, kept) = (
        running.to_string_lossy().into_owned(),
        kept.to_string_lossy().into_owned(),
    );
    let server = runtime_reporting(
        SAVED_TOKEN,
        serde_json::json!({"ok":true,"items":[],"data_dir":running}),
    );
    let vars = BTreeMap::from([
        ("LUUNA_API_TOKEN".to_owned(), SAVED_TOKEN.to_owned()),
        ("LUUNA_DATA_DIR".to_owned(), kept.clone()),
    ]);
    let notes = luuna_tui::setup::doctor_notes_for(&vars, |_| None, &server.url(), None).await;
    assert!(
        notes.iter().any(|note| note.starts_with("Split identity")
            && note.contains(&running)
            && note.contains(&kept)),
        "{notes:?}"
    );
    assert_no_token(&notes);
}

#[tokio::test]
async fn doctor_reports_no_split_identity_when_token_and_data_folder_match() {
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    // The runtime reports the real path; the settings may name it through a
    // symbolic link (macOS's /var is /private/var). Both are the same folder.
    let real = std::fs::canonicalize(&data)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let server = runtime_reporting(
        SAVED_TOKEN,
        serde_json::json!({"ok":true,"items":[],"data_dir":real}),
    );
    let vars = BTreeMap::from([
        ("LUUNA_API_TOKEN".to_owned(), SAVED_TOKEN.to_owned()),
        (
            "LUUNA_DATA_DIR".to_owned(),
            data.to_string_lossy().into_owned(),
        ),
    ]);
    let notes = luuna_tui::setup::doctor_notes_for(&vars, |_| None, &server.url(), None).await;
    assert_eq!(notes.len(), 1, "only the Pi line is expected: {notes:?}");
    assert!(notes[0].starts_with("Pi:"), "{notes:?}");
    let doctor: Vec<_> = server
        .take()
        .into_iter()
        .filter(|request| request.path == "/api/v1/doctor")
        .collect();
    assert_eq!(doctor.len(), 1);
    assert_eq!(
        doctor[0].header("authorization"),
        Some(format!("Bearer {SAVED_TOKEN}").as_str())
    );
}

#[tokio::test]
async fn doctor_checks_the_shells_token_when_none_is_saved() {
    use std::collections::BTreeMap;
    let server = runtime_reporting(
        SHELL_TOKEN,
        serde_json::json!({"ok":true,"items":[],"data_dir":"/luuna-synthetic/data"}),
    );
    let env = |name: &str| (name == "LUUNA_API_TOKEN").then(|| SHELL_TOKEN.to_owned());
    let notes =
        luuna_tui::setup::doctor_notes_for(&BTreeMap::new(), env, &server.url(), None).await;
    assert!(
        notes
            .iter()
            .any(|note| note.contains("only in this shell") && note.contains("lu init")),
        "{notes:?}"
    );
    assert!(
        !notes
            .iter()
            .any(|note| note.to_lowercase().contains("split identity")),
        "{notes:?}"
    );
    let doctor: Vec<_> = server
        .take()
        .into_iter()
        .filter(|request| request.path == "/api/v1/doctor")
        .collect();
    assert_eq!(doctor.len(), 1);
    assert_eq!(
        doctor[0].header("authorization"),
        Some(format!("Bearer {SHELL_TOKEN}").as_str())
    );
    assert_no_token(&notes);
}

#[tokio::test]
async fn doctor_says_which_pi_luuna_launches_and_in_which_mode() {
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    let tools = dir.path().join("tools");
    let url = closed_url();
    let auth = dir
        .path()
        .join("pi-auth.json")
        .to_string_lossy()
        .into_owned();
    let mut oauth = owned_pi_settings(&tools);
    oauth.insert("LUUNA_PI_AUTH_FILE".into(), auth);
    let notes = luuna_tui::setup::doctor_notes_for(&oauth, |_| None, &url, Some(&tools)).await;
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].contains("Luuna's own") && notes[0].contains("OpenAI OAuth"),
        "{notes:?}"
    );
    let keys = owned_pi_settings(&tools);
    let notes = luuna_tui::setup::doctor_notes_for(&keys, |_| None, &url, Some(&tools)).await;
    assert!(
        notes[0].contains("Luuna's own") && notes[0].contains("provider API keys"),
        "{notes:?}"
    );
    let chosen = |name: &str| (name == "LUUNA_PI_COMMAND").then(|| "/opt/pi/bin/pi".to_owned());
    let notes = luuna_tui::setup::doctor_notes_for(&keys, chosen, &url, Some(&tools)).await;
    assert!(
        notes[0].contains("your own") && notes[0].contains("never updates"),
        "{notes:?}"
    );
    let notes =
        luuna_tui::setup::doctor_notes_for(&BTreeMap::new(), |_| None, &url, Some(&tools)).await;
    assert!(notes[0].contains("not set up"), "{notes:?}");
}

#[test]
fn owned_pi_with_an_auth_file_launches_through_the_oauth_launcher() {
    let dir = tempfile::tempdir().unwrap();
    let tools = dir.path().join("tools");
    let auth = dir
        .path()
        .join("pi-auth.json")
        .to_string_lossy()
        .into_owned();
    let mut vars = owned_pi_settings(&tools);
    vars.insert("LUUNA_PI_AUTH_FILE".into(), auth.clone());
    let before = vars.clone();
    let launcher = tools.join("pi-oauth/oauth-launch.mjs");
    let package = tools.join("pi/node_modules/@earendil-works/pi-coding-agent");
    let expected = |auth: &str| {
        vec![
            launcher.to_string_lossy().into_owned(),
            "--luuna-auth-file".to_owned(),
            auth.to_owned(),
            "--luuna-pi-root".to_owned(),
            package.to_string_lossy().into_owned(),
        ]
    };
    // Saved in the private settings.
    let args = luuna_tui::setup::owned_pi_launch(&|_: &str| None, &vars, &tools)
        .unwrap()
        .unwrap();
    assert_eq!(args, expected(&auth));
    let source = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tools/pi/oauth-launch.mjs"
    ))
    .unwrap();
    assert_eq!(std::fs::read(&launcher).unwrap(), source);
    assert_eq!(vars, before, "the saved settings keep the plain form");
    // Or set in the environment, which wins.
    let exported = dir
        .path()
        .join("exported-auth.json")
        .to_string_lossy()
        .into_owned();
    let env = |name: &str| (name == "LUUNA_PI_AUTH_FILE").then(|| exported.clone());
    vars.remove("LUUNA_PI_AUTH_FILE");
    let args = luuna_tui::setup::owned_pi_launch(&env, &vars, &tools)
        .unwrap()
        .unwrap();
    assert_eq!(args, expected(&exported));
    // Without an auth file, Luuna's own Pi keeps the plain form.
    assert_eq!(
        luuna_tui::setup::owned_pi_launch(&|_: &str| None, &vars, &tools).unwrap(),
        None
    );
}

#[test]
fn a_user_chosen_pi_is_never_wrapped() {
    let dir = tempfile::tempdir().unwrap();
    let tools = dir.path().join("tools");
    let auth = dir
        .path()
        .join("pi-auth.json")
        .to_string_lossy()
        .into_owned();
    let mut owned = owned_pi_settings(&tools);
    owned.insert("LUUNA_PI_AUTH_FILE".into(), auth.clone());
    // A Pi named in the environment.
    for name in ["LUUNA_PI_COMMAND", "LUUNA_PI_ARGS_JSON"] {
        let env = |asked: &str| (asked == name).then(|| "/opt/pi/bin/pi".to_owned());
        assert_eq!(
            luuna_tui::setup::owned_pi_launch(&env, &owned, &tools).unwrap(),
            None
        );
    }
    // A saved Pi the user chose: their own program, or an OAuth launcher
    // they configured by hand.
    let own_program = std::collections::BTreeMap::from([
        ("LUUNA_PI_COMMAND".to_owned(), "/opt/pi/bin/pi".to_owned()),
        ("LUUNA_PI_AUTH_FILE".to_owned(), auth.clone()),
    ]);
    let hand_made = std::collections::BTreeMap::from([
        (
            "LUUNA_PI_COMMAND".to_owned(),
            "/usr/local/bin/node".to_owned(),
        ),
        (
            "LUUNA_PI_ARGS_JSON".to_owned(),
            serde_json::to_string(&[
                "/opt/luuna/tools/pi/oauth-launch.mjs",
                "--luuna-auth-file",
                &auth,
                "--luuna-pi-root",
                "/opt/pi/node_modules/@earendil-works/pi-coding-agent",
            ])
            .unwrap(),
        ),
        ("LUUNA_PI_AUTH_FILE".to_owned(), auth.clone()),
    ]);
    for vars in [own_program, hand_made] {
        assert_eq!(
            luuna_tui::setup::owned_pi_launch(&|_: &str| None, &vars, &tools).unwrap(),
            None
        );
    }
    assert!(!tools.join("pi-oauth").exists());
}

/// [`lu`] that also removes the named variables from the inherited environment.
fn lu_without(
    home: &std::path::Path,
    args: &[&str],
    stdin: &str,
    env: &[(&str, &str)],
    remove: &[&str],
) -> (bool, String) {
    use std::io::Write as _;
    let mut command = Command::new(env!("CARGO_BIN_EXE_luuna-tui"));
    command
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env_remove("LUUNA_TUI_CONFIG")
        .env_remove("LUUNA_PRIVATE_SETTINGS_LOADED")
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("LUUNA_KEYCHAIN")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for name in remove {
        command.env_remove(name);
    }
    for (name, value) in env {
        command.env(name, value);
    }
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

#[test]
fn auth_saves_and_forgets_the_oauth_auth_file_path() {
    let dir = tempfile::tempdir().unwrap();
    let off = [("LUUNA_KEYCHAIN", "off")];
    let remove = ["LUUNA_PI_AUTH_FILE"];
    let auth = dir
        .path()
        .join("pi-auth.json")
        .to_string_lossy()
        .into_owned();
    let file = dir.path().join("config/luuna/private/environment.json");
    let (ok, text) = lu_without(
        dir.path(),
        &["auth", "set", "LUUNA_PI_AUTH_FILE"],
        &format!("{auth}\n"),
        &off,
        &remove,
    );
    assert!(ok, "{text}");
    assert!(text.contains("private settings file"), "{text}");
    assert_eq!(
        luuna_tui::setup::load(&file).unwrap()["LUUNA_PI_AUTH_FILE"],
        auth
    );
    let (ok, text) = lu_without(dir.path(), &["auth", "status"], "", &off, &remove);
    assert!(ok, "{text}");
    assert!(
        text.contains("LUUNA_PI_AUTH_FILE   private settings file"),
        "{text}"
    );
    let (ok, text) = lu_without(
        dir.path(),
        &["auth", "set", "LUUNA_PI_AUTH_FILE"],
        "relative/pi-auth.json\n",
        &off,
        &remove,
    );
    assert!(!ok && text.contains("absolute"), "{text}");
    assert_eq!(
        luuna_tui::setup::load(&file).unwrap()["LUUNA_PI_AUTH_FILE"],
        auth
    );
    let (ok, text) = lu_without(
        dir.path(),
        &["auth", "remove", "LUUNA_PI_AUTH_FILE"],
        "",
        &off,
        &remove,
    );
    assert!(ok, "{text}");
    assert!(!luuna_tui::setup::load(&file)
        .unwrap()
        .contains_key("LUUNA_PI_AUTH_FILE"));
    let (ok, text) = lu_without(dir.path(), &["auth", "status"], "", &off, &remove);
    assert!(ok, "{text}");
    assert!(text.contains("LUUNA_PI_AUTH_FILE   not set"), "{text}");
}

#[test]
fn a_blank_pi_override_still_launches_luunas_own_pi_through_the_oauth_launcher() {
    let dir = tempfile::tempdir().unwrap();
    let tools = dir.path().join("tools");
    let auth = dir
        .path()
        .join("pi-auth.json")
        .to_string_lossy()
        .into_owned();
    let mut vars = owned_pi_settings(&tools);
    vars.insert("LUUNA_PI_AUTH_FILE".into(), auth.clone());
    let expected = vec![
        tools
            .join("pi-oauth/oauth-launch.mjs")
            .to_string_lossy()
            .into_owned(),
        "--luuna-auth-file".to_owned(),
        auth,
        "--luuna-pi-root".to_owned(),
        tools
            .join("pi/node_modules/@earendil-works/pi-coding-agent")
            .to_string_lossy()
            .into_owned(),
    ];
    // A runtime Luuna starts gets the saved value wherever the environment's
    // is blank, so it launches Luuna's own Pi, which needs the launcher.
    for name in ["LUUNA_PI_COMMAND", "LUUNA_PI_ARGS_JSON"] {
        for blank in ["", "  "] {
            let env = |asked: &str| (asked == name).then(|| blank.to_owned());
            assert_eq!(
                luuna_tui::setup::owned_pi_launch(&env, &vars, &tools).unwrap(),
                Some(expected.clone()),
                "{name}={blank:?} skipped the OAuth launcher"
            );
        }
    }
    // A blank command beside arguments the user exported is still their Pi.
    let env = |asked: &str| match asked {
        "LUUNA_PI_COMMAND" => Some(String::new()),
        "LUUNA_PI_ARGS_JSON" => Some("[\"/opt/pi/cli.js\"]".to_owned()),
        _ => None,
    };
    assert_eq!(
        luuna_tui::setup::owned_pi_launch(&env, &vars, &tools).unwrap(),
        None
    );
}

#[tokio::test]
async fn doctor_describes_the_pi_luuna_launches_beside_a_blank_override() {
    let dir = tempfile::tempdir().unwrap();
    let tools = dir.path().join("tools");
    let url = closed_url();
    let auth = dir
        .path()
        .join("pi-auth.json")
        .to_string_lossy()
        .into_owned();
    let mut oauth = owned_pi_settings(&tools);
    oauth.insert("LUUNA_PI_AUTH_FILE".into(), auth);
    let blank = |name: &str| (name == "LUUNA_PI_ARGS_JSON").then(String::new);
    let notes = luuna_tui::setup::doctor_notes_for(&oauth, blank, &url, Some(&tools)).await;
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].contains("Luuna's own") && notes[0].contains("OpenAI OAuth"),
        "{notes:?}"
    );
    // The blank override still keeps this shell's init and launches from
    // updating it, as it always has.
    assert!(
        notes[0].contains("empty LUUNA_PI_COMMAND or LUUNA_PI_ARGS_JSON")
            && !notes[0].contains("keep it on the latest release"),
        "{notes:?}"
    );
    let keys = owned_pi_settings(&tools);
    let blank = |name: &str| (name == "LUUNA_PI_COMMAND").then(|| " ".to_owned());
    let notes = luuna_tui::setup::doctor_notes_for(&keys, blank, &url, Some(&tools)).await;
    assert!(
        notes[0].contains("Luuna's own") && notes[0].contains("provider API keys"),
        "{notes:?}"
    );
}

#[tokio::test]
async fn a_restart_keeps_waiting_while_the_runtime_lets_writers_finish() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use std::time::Duration;
    // The runtime answers for about 3 seconds, reporting a writer it waits
    // for, then stops: longer than the 1 second grace, so only the
    // reported writer keeps the restart from giving up (luuna-6adb).
    let polls = Arc::new(AtomicUsize::new(0));
    let seen = polls.clone();
    let server = support::serve(move |request| match request.path.as_str() {
        "/api/v1/health" | "/health" if seen.fetch_add(1, Ordering::SeqCst) < 30 => {
            support::json(serde_json::json!({
                "status": "shutting_down",
                "waiting_for_writers": ["run-1"]
            }))
        }
        _ => support::status(503, "{\"error\":\"stopped\"}"),
    });
    luuna_tui::setup::wait_for_stop(
        &server.url(),
        Duration::from_secs(1),
        Duration::from_secs(30),
    )
    .await
    .unwrap();
    assert!(polls.load(Ordering::SeqCst) > 10);
}

#[tokio::test]
async fn a_restart_gives_up_on_a_runtime_that_keeps_answering_without_writers() {
    use std::time::Duration;
    let server = support::serve(|request| match request.path.as_str() {
        "/api/v1/health" | "/health" => {
            support::json(serde_json::json!({"status":"shutting_down","waiting_for_writers":[]}))
        }
        other => panic!("unexpected request: {other}"),
    });
    let err = luuna_tui::setup::wait_for_stop(
        &server.url(),
        Duration::from_secs(1),
        Duration::from_secs(30),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("did not stop"));
}

/// After a rebuild, the runtime that answers is still the old build. Every
/// command keeps answering from it; only a note on stderr says so, naming
/// the runs a restart would interrupt (luuna-bd04).
#[cfg(unix)]
#[tokio::test]
async fn a_runtime_older_than_the_installed_build_is_noted_not_refused() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let installed = |identity: &str| {
        let path = dir
            .path()
            .join(format!("runtime-{}", identity.replace(':', "-")));
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n[ \"$1\" = build-identity ] && [ $# -eq 1 ] && echo {identity} && exit 0\nexit 9\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    let server = support::serve(|request| match request.path.as_str() {
        "/api/v1/health" | "/health" => support::json(serde_json::json!({
            "status": "ok",
            "build_identity": "sha256:0123456789abcdef0123",
            "active_runs": ["run-1", "run-2"]
        })),
        other => panic!("unexpected request: {other}"),
    });
    // A runtime from before this change reports no list: unknown, not none.
    let older = support::serve(|request| match request.path.as_str() {
        "/api/v1/health" | "/health" => support::json(serde_json::json!({
            "status": "ok",
            "build_identity": "sha256:0123456789abcdef0123"
        })),
        other => panic!("unexpected request: {other}"),
    });
    let client = luuna_tui::client::Client::new(&server.url(), "token").unwrap();
    let newer = installed("sha256:fedcba9876543210fedc");
    let note = luuna_tui::setup::stale_build_note(&client, &newer, "lu")
        .await
        .expect("a note for a different build");
    assert!(note.contains("sha256:012345678"), "{note}");
    assert!(note.contains("sha256:fedcba987"), "{note}");
    assert!(note.contains("still answer"), "{note}");
    assert!(note.contains("2 active runs"), "{note}");
    assert!(note.contains("lu shutdown"), "{note}");
    assert!(!note.contains('\n'), "{note}");
    let older = luuna_tui::client::Client::new(&older.url(), "token").unwrap();
    let unknown = luuna_tui::setup::stale_build_note(&older, &newer, "lu")
        .await
        .expect("a note for a different build");
    assert!(!unknown.contains("no runs are active"), "{unknown}");
    assert!(
        unknown.contains("does not report its active runs"),
        "{unknown}"
    );
    // The same build, an installed runtime that cannot say, or none at all: no note.
    let same = installed("sha256:0123456789abcdef0123");
    assert_eq!(
        luuna_tui::setup::stale_build_note(&client, &same, "lu").await,
        None
    );
    let old = dir.path().join("old-runtime");
    std::fs::write(&old, "#!/bin/sh\nexit 3\n").unwrap();
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        luuna_tui::setup::stale_build_note(&client, &old, "lu").await,
        None
    );
    assert_eq!(
        luuna_tui::setup::stale_build_note(&client, &dir.path().join("absent"), "lu").await,
        None
    );
}
