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
