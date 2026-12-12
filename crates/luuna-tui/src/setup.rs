//! User-owned first-run prerequisites. No secrets or tools live in the project.
use crate::client::{Client, Signal};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::Command;

const PI_PACKAGE: &[u8] = include_bytes!("../../../tools/pi/package.json");
/// The OpenAI OAuth launcher (ADR 0049). It is embedded, as the Pi manifest
/// is, so a release without a source tree can run Luuna's own Pi through it
/// (ADR 0089).
const OAUTH_LAUNCHER: &[u8] = include_bytes!("../../../tools/pi/oauth-launch.mjs");
/// The folder in Luuna's private tools folder the OAuth launcher is written
/// to. It is separate from `pi`, so it survives a Pi update.
const OAUTH_FOLDER: &str = "pi-oauth";
/// Luuna always runs the latest Pi release (ADR 0074).
const PI_NAME: &str = "@earendil-works/pi-coding-agent";
/// A launch looks for a newer Pi release at most this often.
const PI_CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// Written in Luuna's tools folder after each look for a newer release,
/// whether or not it succeeded, so an offline launch is not slowed every time.
const PI_CHECKED: &str = ".pi-latest-checked";
/// How long a launch may spend asking npm for the latest release, and then
/// installing it. Together with the runtime's own start they stay well inside
/// the desktop's two-minute connection deadline.
const PI_QUERY_LIMIT: Duration = Duration::from_secs(15);
const PI_UPDATE_LIMIT: Duration = Duration::from_secs(75);

const PROVIDER_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "MISTRAL_API_KEY",
    "GROQ_API_KEY",
    "XAI_API_KEY",
    "OPENROUTER_API_KEY",
];

pub fn directory() -> io::Result<PathBuf> {
    let config = crate::config::path().ok_or_else(|| {
        io::Error::other("Set HOME or XDG_CONFIG_HOME to a private user directory")
    })?;
    Ok(config
        .parent()
        .ok_or_else(|| io::Error::other("Configuration path has no parent"))?
        .join("private"))
}

fn secure_dir(path: &Path) -> io::Result<()> {
    if path.ancestors().any(|parent| parent.join(".git").exists()) {
        return Err(io::Error::other("Private configuration must be outside every repository; set XDG_CONFIG_HOME to a private user folder"));
    }
    fs::create_dir_all(path)?;
    if path
        .canonicalize()?
        .ancestors()
        .any(|parent| parent.join(".git").exists())
    {
        return Err(io::Error::other(
            "Private configuration resolves inside a repository; choose a private user folder",
        ));
    }
    if fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(io::Error::other(
            "Private configuration directory must not be a symlink",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn allowed(name: &str) -> bool {
    matches!(
        name,
        "LUUNA_API_TOKEN"
            | "LUUNA_DATA_DIR"
            | "LUUNA_PI_COMMAND"
            | "LUUNA_PI_ARGS_JSON"
            | "LUUNA_PI_AUTH_FILE"
            | "LUUNA_COMPONENTS_ROOT"
            | "LUUNA_BUN"
            | "LUUNA_GITHUB_TOKEN"
            | crate::credentials::KEYCHAIN_NAMES
    ) || PROVIDER_KEYS.contains(&name)
}

pub fn load(path: &Path) -> io::Result<BTreeMap<String, String>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e),
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > 64 * 1024 {
        return Err(io::Error::other(
            "Private settings must be a regular file under 64 KiB",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other(
                "Private settings must have mode 0600; restrict permissions before continuing",
            ));
        }
    }
    let vars: BTreeMap<String, String> = serde_json::from_slice(&fs::read(path)?)
        .map_err(|_| io::Error::other("Private settings are invalid JSON (values hidden)"))?;
    if vars.keys().any(|name| !allowed(name)) {
        return Err(io::Error::other(
            "Private settings contain an unsupported variable",
        ));
    }
    Ok(vars)
}

fn save(path: &Path, vars: &BTreeMap<String, String>) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing private directory"))?;
    secure_dir(parent)?;
    let temp = parent.join(format!(".environment-{}.tmp", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    let result = (|| {
        file.write_all(&serde_json::to_vec_pretty(vars).map_err(io::Error::other)?)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

/// A command for `program` with the saved settings in its environment. With
/// `path`, the program is looked up there and the command gets it as PATH,
/// as a desktop launch does (its inherited PATH may lack Homebrew).
fn tool_command(
    program: &str,
    vars: &BTreeMap<String, String>,
    path: Option<&std::ffi::OsStr>,
) -> Command {
    let resolved = path
        .and_then(|path| {
            std::env::split_paths(path)
                .flat_map(|directory| {
                    let names: &[&str] = if cfg!(windows) {
                        &[".cmd", ".exe", ""]
                    } else {
                        &[""]
                    };
                    names
                        .iter()
                        .map(move |suffix| directory.join(format!("{program}{suffix}")))
                })
                .find(|candidate| candidate.is_file())
        })
        .unwrap_or_else(|| PathBuf::from(program));
    let mut command = Command::new(resolved);
    for (name, value) in vars {
        if std::env::var_os(name).is_none() {
            command.env(name, value);
        }
    }
    if let Some(path) = path {
        command.env("PATH", path);
    }
    command
}

async fn run(
    program: &str,
    args: &[&str],
    cwd: &Path,
    vars: &BTreeMap<String, String>,
    limit: Duration,
    path: Option<&std::ffi::OsStr>,
) -> io::Result<()> {
    let mut command = tool_command(program, vars, path);
    let mut child = command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    match tokio::time::timeout(limit, child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        _ => {
            let _ = child.kill().await;
            Err(io::Error::other(format!(
                "{program} setup failed or timed out; previous private settings were preserved"
            )))
        }
    }
}

/// A new service token: 32 random bytes from the operating system, as hex.
pub fn mint_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Whether anything answers the unauthenticated health check at `url`.
async fn answers(url: &str) -> bool {
    let Ok(client) = Client::new(url, "health-probe") else {
        return false;
    };
    tokio::time::timeout(
        Duration::from_secs(2),
        client.get("/health", &Signal::never()),
    )
    .await
    .is_ok_and(|r| r.is_ok())
}

/// Mints and saves the local service token when none is set or saved, so
/// nobody has to type one (ADR 0069). Returns whether a token was minted.
///
/// Only the default local runtime gets one, and only when nothing answers
/// there yet: a runtime someone started by hand has a token Luuna cannot
/// know, so the hidden prompt stays for that case. The token is saved in the
/// private settings (owner-only, outside every repository) beside the rest.
pub async fn ensure_service_token(vars: &mut BTreeMap<String, String>) -> io::Result<bool> {
    mint_service_token(
        vars,
        |name| std::env::var(name).ok(),
        crate::cli::DEFAULT_URL,
        directory,
    )
    .await
}

/// [`ensure_service_token`] with the environment, the default URL and the
/// private directory given, for tests.
#[doc(hidden)]
pub async fn mint_service_token(
    vars: &mut BTreeMap<String, String>,
    env: impl Fn(&str) -> Option<String>,
    default_url: &str,
    private: impl FnOnce() -> io::Result<PathBuf>,
) -> io::Result<bool> {
    let set = |name: &str| env(name).filter(|v| !v.trim().is_empty());
    if set("LUUNA_API_TOKEN").is_some()
        || vars
            .get("LUUNA_API_TOKEN")
            .is_some_and(|v| !v.trim().is_empty())
    {
        return Ok(false);
    }
    let url = set("LUUNA_URL")
        .or_else(|| vars.get("LUUNA_URL").cloned())
        .unwrap_or_else(|| default_url.into());
    if url != default_url {
        return Ok(false);
    }
    if answers(&url).await {
        // Possibly a runtime another launch just started with a token it
        // saved: adopt the saved settings. Otherwise it is somebody else's.
        if let Ok(private) = private() {
            let saved = load(&private.join("environment.json")).unwrap_or_default();
            if saved
                .get("LUUNA_API_TOKEN")
                .is_some_and(|v| !v.trim().is_empty())
            {
                for (name, value) in saved {
                    vars.insert(name, value);
                }
            }
        }
        return Ok(false);
    }
    let private = private()?;
    secure_dir(&private)?;
    // One launch mints at a time; a launch that waited adopts the token the
    // other one saved instead of replacing it.
    let _lock = MintLock::acquire(&private).await?;
    let path = private.join("environment.json");
    let saved = load(&path)?;
    if saved
        .get("LUUNA_API_TOKEN")
        .is_some_and(|v| !v.trim().is_empty())
    {
        // Adopt everything the other launch saved, the data folder included.
        for (name, value) in saved {
            vars.insert(name, value);
        }
        return Ok(false);
    }
    // Only the token (and a data folder when none is saved) is new: it is
    // merged into the file as it is now, so a `lu auth` change saved since
    // this launch read the settings is kept (ADR 0070).
    let before = vars.clone();
    vars.insert("LUUNA_API_TOKEN".into(), mint_token()?);
    if !saved.contains_key("LUUNA_DATA_DIR") {
        vars.entry("LUUNA_DATA_DIR".into())
            .or_insert_with(|| private.join("data").to_string_lossy().into_owned());
    }
    merge_changes(&path, &before, vars)?;
    Ok(true)
}

/// Whether `name` is absent or empty in this process's environment, which is
/// how every launch path decides to use a saved value instead.
pub fn unset(name: &str) -> bool {
    std::env::var_os(name).is_none_or(|v| v.to_string_lossy().trim().is_empty())
}

/// What `lu` relaunches itself with: the saved settings the environment does
/// not already set, minus every credential (ADR 0091). The runtime receives
/// provider keys and the GitHub token when it starts; nothing in the
/// relaunched `lu` reads them, and what it starts (`lu sbx`, an editor, npm,
/// hooks) would inherit them.
pub fn relaunch_environment(vars: BTreeMap<String, String>) -> Vec<(String, String)> {
    vars.into_iter()
        .filter(|(name, _)| !crate::credentials::NAMES.contains(&name.as_str()))
        .filter(|(name, _)| unset(name))
        .collect()
}

/// An exclusive lock file in the private folder, held while a token is minted.
struct MintLock(PathBuf);
impl MintLock {
    /// One attempt: `Some` when taken, `None` while another process holds it.
    fn try_take(path: &Path) -> io::Result<Option<MintLock>> {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(_) => Ok(Some(MintLock(path.to_owned()))),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                // A lock left by a launch that died is taken over.
                let stale = fs::metadata(path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age > Duration::from_secs(30));
                if stale {
                    let _ = fs::remove_file(path);
                }
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn busy() -> io::Error {
        io::Error::other("Another Luuna process is changing the private settings; try again")
    }

    async fn acquire(private: &Path) -> io::Result<MintLock> {
        let path = private.join(".mint.lock");
        for _ in 0..100 {
            if let Some(lock) = Self::try_take(&path)? {
                return Ok(lock);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err(Self::busy())
    }

    /// The same lock for `lu auth`, which runs before any async runtime:
    /// every read-modify-write of the private settings holds it.
    fn acquire_blocking(private: &Path) -> io::Result<MintLock> {
        let path = private.join(".mint.lock");
        for _ in 0..100 {
            if let Some(lock) = Self::try_take(&path)? {
                return Ok(lock);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(Self::busy())
    }
}
impl Drop for MintLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// After `lu init` changed the private settings, stops the local runtime it
/// started earlier with the saved token, so the next start applies them.
/// A runtime that rejects the saved token is somebody else's and is left alone.
pub async fn restart_owned_runtime(vars: &BTreeMap<String, String>) -> io::Result<()> {
    let url = std::env::var("LUUNA_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| vars.get("LUUNA_URL").cloned())
        .unwrap_or_else(|| crate::cli::DEFAULT_URL.into());
    if url != crate::cli::DEFAULT_URL {
        return Ok(());
    }
    stop_owned_runtime(vars, &url).await
}

/// [`restart_owned_runtime`] against `url`, for tests.
#[doc(hidden)]
pub async fn stop_owned_runtime(vars: &BTreeMap<String, String>, url: &str) -> io::Result<()> {
    let url = url.to_owned();
    let Some(token) = vars.get("LUUNA_API_TOKEN") else {
        return Ok(());
    };
    if !answers(&url).await {
        return Ok(());
    }
    let client = Client::new(&url, token)
        .map_err(|_| io::Error::other("Invalid runtime URL or service token"))?;
    // Only a runtime that accepts the saved token is Luuna's to stop.
    let owned = tokio::time::timeout(
        Duration::from_secs(5),
        client.get("/projects", &Signal::never()),
    )
    .await;
    if !matches!(owned, Ok(Ok(_))) {
        return Ok(());
    }
    eprintln!("Restarting the local runtime with the new settings…");
    // The answer may time out after the stop has begun, so the outcome is
    // decided by whether the runtime stops answering, not by the reply.
    let _ = tokio::time::timeout(
        Duration::from_secs(10),
        client.post("/shutdown", None, &Signal::never()),
    )
    .await;
    let drain = writer_drain(vars);
    wait_for_stop(
        &url,
        Duration::from_secs(20),
        drain + Duration::from_secs(30),
    )
    .await
}

/// The runtime `lu restart` is about to stop, as its newest `runtime.started`
/// record describes it (luuna-fe51): read before the stop, so the replacement
/// opens the same data folder and the wait follows the stopping runtime's own
/// writer drain rather than this shell's settings.
#[derive(Debug, Clone, Default)]
pub struct RunningRuntime {
    /// Its absolute data folder, when it names one.
    pub data_dir: Option<std::path::PathBuf>,
    /// How long it waits for implementing writers before it stops.
    pub writer_drain: Option<Duration>,
    /// How many writers with disjoint paths may share a repository
    /// (luuna-553b); `None` for a runtime that does not record it.
    pub writers_per_repository: Option<u32>,
}

/// Reads [`RunningRuntime`] from the runtime that answers now; empty when it
/// does not answer or keeps no such record.
pub async fn running_runtime(vars: &BTreeMap<String, String>) -> RunningRuntime {
    let value = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| vars.get(name).cloned())
    };
    let url = value("LUUNA_URL").unwrap_or_else(|| crate::cli::DEFAULT_URL.into());
    let Some(client) = value("LUUNA_API_TOKEN").and_then(|token| Client::new(&url, &token).ok())
    else {
        return RunningRuntime::default();
    };
    let Ok(Ok(events)) = tokio::time::timeout(
        Duration::from_secs(5),
        client.get("/runtime/events", &Signal::never()),
    )
    .await
    else {
        return RunningRuntime::default();
    };
    let Some(started) = events
        .items()
        .iter()
        .rev()
        .find(|event| event.get("type").as_str() == Some("runtime.started"))
    else {
        return RunningRuntime::default();
    };
    let payload = started.get("payload");
    RunningRuntime {
        data_dir: payload
            .get("data_dir")
            .as_str()
            .map(std::path::PathBuf::from)
            .filter(|folder| folder.is_absolute()),
        writer_drain: payload
            .get("writer_drain_seconds")
            .as_f64()
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
            .map(Duration::from_secs_f64),
        writers_per_repository: payload
            .get("writers_per_repository")
            .as_f64()
            .filter(|n| n.fract() == 0.0 && (1.0..=4.0).contains(n))
            .map(|n| n as u32),
    }
}

/// After `lu restart` recorded a restart (luuna-fe51): waits for the local
/// runtime Luuna starts to stop, up to its writer drain, then starts it again
/// on the same data folder with the saved settings and says which build it
/// runs. A runtime that is not stopping (the request was refused, or only
/// help was printed) is left alone; so is one on another URL, which its own
/// launcher starts again, and one whose data folder is unknown.
pub async fn complete_restart(
    vars: &BTreeMap<String, String>,
    running: &RunningRuntime,
) -> io::Result<()> {
    let value = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| vars.get(name).cloned())
    };
    let url = value("LUUNA_URL").unwrap_or_else(|| crate::cli::DEFAULT_URL.into());
    if value("LUUNA_API_TOKEN").is_none() {
        return Ok(());
    }
    if url != crate::cli::DEFAULT_URL {
        eprintln!("The runtime at {url} is stopping; start it again the way it was started.");
        return Ok(());
    }
    if health_of(&url)
        .await
        .is_some_and(|health| health.get("status").as_str() != Some("shutting_down"))
    {
        return Ok(());
    }
    let Some(data_dir) = running.data_dir.as_deref() else {
        eprintln!(
            "The runtime is stopping, but Luuna could not tell which data folder it uses; start it again the way it was started."
        );
        return Ok(());
    };
    let drain = running.writer_drain.unwrap_or_else(|| writer_drain(vars));
    wait_for_stop(&url, Duration::from_secs(20), drain + Duration::from_secs(30))
        .await
        .map_err(|_| {
            io::Error::other(
                "The runtime recorded the restart but has not stopped yet; it starts again on the next lu command once it has",
            )
        })?;
    eprintln!("The runtime stopped; starting it again…");
    let client = start_runtime_with_path(
        vars,
        None,
        &process_env,
        crate::cli::DEFAULT_URL,
        Some(Reopen {
            data_dir,
            writers_per_repository: running.writers_per_repository,
        }),
    )
    .await?;
    let started = tokio::time::timeout(
        Duration::from_secs(5),
        client.get("/runtime/events", &Signal::never()),
    )
    .await;
    let latest = match &started {
        Ok(Ok(events)) => events.items().last().cloned(),
        _ => None,
    };
    match latest.filter(|event| event.get("type").as_str() == Some("runtime.started")) {
        Some(event) => {
            let payload = event.get("payload");
            let after = payload.get("build_identity").js();
            if payload.get("build_changed") == &crate::js::J::Bool(true) {
                eprintln!(
                    "The runtime restarted with a new build: {} -> {after}.",
                    payload.get("build_identity_before").js()
                );
            } else {
                eprintln!("The runtime restarted with the same build: {after}.");
            }
        }
        None => eprintln!("The runtime started again."),
    }
    Ok(())
}

/// How long the runtime may wait for implementing writers before it stops
/// (luuna-6adb): `LUUNA_WRITER_DRAIN_SECONDS` from the environment or the
/// saved settings, else the runtime's default of 600 seconds.
fn writer_drain(vars: &BTreeMap<String, String>) -> Duration {
    std::env::var("LUUNA_WRITER_DRAIN_SECONDS")
        .ok()
        .or_else(|| vars.get("LUUNA_WRITER_DRAIN_SECONDS").cloned())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(Duration::from_secs(600), Duration::from_secs)
}

/// Waits until the runtime at `url` stops answering. It gets `grace` to
/// stop; while it reports writers it is waiting for, the wait goes on, up to
/// `longest` in all, because an orderly stop lets an implementing attempt
/// finish rather than end the approved plan (luuna-6adb).
#[doc(hidden)]
pub async fn wait_for_stop(url: &str, grace: Duration, longest: Duration) -> io::Result<()> {
    let start = tokio::time::Instant::now();
    let cap = start + longest.max(grace);
    let mut deadline = start + grace;
    let mut told = false;
    loop {
        let Some(health) = health_of(url).await else {
            return Ok(());
        };
        let waiting = health
            .get("waiting_for_writers")
            .as_arr()
            .map_or(0, Vec::len);
        let now = tokio::time::Instant::now();
        if waiting > 0 {
            if !told {
                eprintln!(
                    "The runtime is letting {waiting} implementing workflow(s) finish their attempt before it restarts (up to {} s more).",
                    cap.saturating_duration_since(now).as_secs()
                );
                told = true;
            }
            deadline = deadline.max((now + grace).min(cap));
        }
        if now >= deadline {
            return Err(io::Error::other(
                "The local runtime did not stop to pick up the new settings; stop it and run lu init again",
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The runtime's health answer, or `None` when nothing answers at `url`.
async fn health_of(url: &str) -> Option<crate::js::J> {
    let client = Client::new(url, "health-probe").ok()?;
    tokio::time::timeout(
        Duration::from_secs(2),
        client.get("/health", &Signal::never()),
    )
    .await
    .ok()?
    .ok()
}

/// The fix for a split identity: one local runtime, two service tokens and
/// usually two data folders (ADR 0089).
const SPLIT_IDENTITY_FIX: &str = "Fix: run lu init in a shell that exports the LUUNA_API_TOKEN and LUUNA_DATA_DIR that runtime was started with, so Luuna saves them; or stop that runtime and open Luuna again, so it starts with the saved settings";

/// What the runtime answering at a URL says about a service token.
enum TokenCheck {
    Accepted,
    /// 401 or 403: the runtime was started with another token.
    Rejected,
    /// No usable answer: "HTTP <status>" or "no answer", never the client's
    /// error text, which could repeat what the runtime sent.
    Unknown(String),
}

/// Asks the runtime at `url` for its projects with `token`, for 5 seconds.
async fn check_token(url: &str, token: &str) -> TokenCheck {
    use crate::failures::Failure;
    let Ok(client) = Client::new(url, token) else {
        return TokenCheck::Unknown("no answer".into());
    };
    match tokio::time::timeout(
        Duration::from_secs(5),
        client.get("/projects", &Signal::never()),
    )
    .await
    {
        Ok(Ok(_)) => TokenCheck::Accepted,
        Ok(Err(Failure::Api {
            status: 401 | 403, ..
        })) => TokenCheck::Rejected,
        Ok(Err(Failure::Api { status, .. })) => TokenCheck::Unknown(format!("HTTP {status}")),
        _ => TokenCheck::Unknown("no answer".into()),
    }
}

/// Before `lu init` prepares anything, saves the identity this shell supplies
/// in the private settings, so init never mints a second one beside a runtime
/// started elsewhere (ADR 0089). Returns notes for stderr, never a token.
pub async fn adopt_identity(vars: &mut BTreeMap<String, String>) -> io::Result<Vec<String>> {
    adopt_environment_identity(
        vars,
        |name| std::env::var(name).ok(),
        crate::cli::DEFAULT_URL,
        directory,
    )
    .await
}

/// [`adopt_identity`] with the environment, the default URL and the private
/// directory given, for tests.
///
/// For the default local URL, a non-empty `LUUNA_API_TOKEN` and
/// `LUUNA_DATA_DIR` (made absolute) are adopted; an absolute
/// `LUUNA_PI_AUTH_FILE` always is. When a runtime answers on the default URL,
/// the token Luuna would save (this shell's, else the saved one) is checked
/// against it first: nothing is saved unless it is accepted, and with no
/// token at all Luuna stops rather than mint one beside that runtime. The
/// data folder saved before is left in place.
#[doc(hidden)]
pub async fn adopt_environment_identity(
    vars: &mut BTreeMap<String, String>,
    env: impl Fn(&str) -> Option<String>,
    default_url: &str,
    private: impl FnOnce() -> io::Result<PathBuf>,
) -> io::Result<Vec<String>> {
    let set = |name: &str| env(name).filter(|v| !v.trim().is_empty());
    let mut changes: BTreeMap<&str, String> = BTreeMap::new();
    if let Some(auth) = set("LUUNA_PI_AUTH_FILE") {
        if !Path::new(&auth).is_absolute() {
            return Err(io::Error::other(
                "LUUNA_PI_AUTH_FILE must be the absolute path of your OpenAI OAuth login file; nothing was saved",
            ));
        }
        changes.insert("LUUNA_PI_AUTH_FILE", auth);
    }
    let url = set("LUUNA_URL")
        .or_else(|| vars.get("LUUNA_URL").cloned())
        .unwrap_or_else(|| default_url.into());
    if url == default_url {
        let shell_token = set("LUUNA_API_TOKEN");
        if let Some(token) = &shell_token {
            changes.insert("LUUNA_API_TOKEN", token.clone());
        }
        if let Some(folder) = set("LUUNA_DATA_DIR") {
            let folder = std::path::absolute(&folder)?;
            changes.insert("LUUNA_DATA_DIR", folder.to_string_lossy().into_owned());
        }
        if answers(&url).await {
            let saved_token = vars
                .get("LUUNA_API_TOKEN")
                .filter(|v| !v.trim().is_empty())
                .cloned();
            let which = if shell_token.is_some() {
                "the LUUNA_API_TOKEN from this shell"
            } else {
                "the LUUNA_API_TOKEN saved in Luuna's private settings"
            };
            let Some(token) = shell_token.or(saved_token) else {
                return Err(io::Error::other(format!(
                    "A Luuna runtime started elsewhere already answers on {url}, and no LUUNA_API_TOKEN is set or saved; Luuna does not mint a second identity beside it, and nothing was saved. Export the LUUNA_API_TOKEN and LUUNA_DATA_DIR that runtime was started with and run lu init again, or stop that runtime first"
                )));
            };
            match check_token(&url, &token).await {
                TokenCheck::Accepted => {}
                TokenCheck::Rejected => {
                    return Err(io::Error::other(format!(
                        "The runtime on {url} rejects {which}: a split identity, two service tokens (and usually two data folders) for one local runtime. Nothing was saved. {SPLIT_IDENTITY_FIX}"
                    )))
                }
                TokenCheck::Unknown(status) => {
                    return Err(io::Error::other(format!(
                        "Luuna could not confirm that the runtime on the default port accepts this token ({status}); nothing was saved. Run lu init again, or lu doctor"
                    )))
                }
            }
        }
    }
    changes.retain(|name, value| vars.get(*name) != Some(value));
    if changes.is_empty() {
        return Ok(Vec::new());
    }
    let private = private()?;
    secure_dir(&private)?;
    let _lock = MintLock::acquire(&private).await?;
    let before = vars.clone();
    let mut notes = Vec::new();
    for (name, value) in changes {
        notes.push(match (name, before.get(name)) {
            ("LUUNA_API_TOKEN", _) => "Saved this shell's LUUNA_API_TOKEN in Luuna's private settings (value not shown), so the desktop and other shells use the same token.".to_owned(),
            ("LUUNA_DATA_DIR", Some(old)) => format!(
                "Saved this shell's LUUNA_DATA_DIR ({value}) in Luuna's private settings. The data folder saved before, {old}, is left in place; Luuna does not delete or merge it."
            ),
            ("LUUNA_DATA_DIR", None) => format!(
                "Saved this shell's LUUNA_DATA_DIR ({value}) in Luuna's private settings."
            ),
            _ => format!(
                "Saved LUUNA_PI_AUTH_FILE ({value}) in Luuna's private settings: Luuna's own Pi uses OpenAI OAuth."
            ),
        });
        vars.insert(name.to_owned(), value);
    }
    merge_changes(&private.join("environment.json"), &before, vars)?;
    Ok(notes)
}

/// Whether two data folder paths name the same folder: compared by their
/// real paths when both exist, otherwise as written.
fn same_folder(a: &str, b: &str) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => Path::new(a) == Path::new(b),
    }
}

/// Which Pi the runtime Luuna starts launches, and how it reaches a model.
fn pi_note(
    env: &dyn Fn(&str) -> Option<String>,
    vars: &BTreeMap<String, String>,
    tools: Option<&Path>,
) -> String {
    let oauth_elsewhere = if auth_file(env, vars).is_some() {
        " LUUNA_PI_AUTH_FILE is set, but Luuna adds the OAuth launcher only to its own Pi; your command has to use it itself."
    } else {
        ""
    };
    // The Pi the runtime launches, decided as the runtime's environment is: a
    // blank override gives way to the saved value (see [`owned_pi_launch`]).
    let overrides = |name: &str| overriding(env, name);
    if overrides("LUUNA_PI_COMMAND").is_some() || overrides("LUUNA_PI_ARGS_JSON").is_some() {
        return format!("Pi: your own (LUUNA_PI_COMMAND or LUUNA_PI_ARGS_JSON in this shell's environment). Luuna launches it as given and never updates it.{oauth_elsewhere}");
    }
    if tools.is_some_and(|tools| owns_pi_with(&overrides, vars, &pi_entry(&tools.join("pi")))) {
        // Updates follow [`owns_pi`], where any exported override, even a
        // blank one, has always meant the user's own Pi.
        let updates = if env("LUUNA_PI_COMMAND").is_some() || env("LUUNA_PI_ARGS_JSON").is_some() {
            "This shell exports an empty LUUNA_PI_COMMAND or LUUNA_PI_ARGS_JSON, so lu init and launches from this shell do not update it; unset it to keep Pi on the latest release."
        } else {
            "lu init and launches keep it on the latest release."
        };
        return match auth_file(env, vars) {
            Some((path, source)) if Path::new(&path).is_absolute() => format!(
                "Pi: Luuna's own, using OpenAI OAuth through the OAuth launcher (LUUNA_PI_AUTH_FILE from the {}). {updates}",
                source.label()
            ),
            Some(_) => "Pi: Luuna's own, set to use OpenAI OAuth, but LUUNA_PI_AUTH_FILE is not an absolute path, so Luuna does not start the runtime; correct it with lu auth set LUUNA_PI_AUTH_FILE.".into(),
            None => format!("Pi: Luuna's own, using provider API keys. {updates}"),
        };
    }
    if vars.contains_key("LUUNA_PI_COMMAND") || vars.contains_key("LUUNA_PI_ARGS_JSON") {
        return format!("Pi: your own (saved in Luuna's private settings). Luuna launches it as given and never updates it.{oauth_elsewhere}");
    }
    "Pi: not set up. Run lu init to install Luuna's own Pi.".into()
}

/// Notes `lu doctor` prints before the runtime's report (ADR 0089): which Pi
/// Luuna launches and in which mode and, when a runtime answers on the
/// default URL, whether it is the one the saved settings name. Token values
/// are never printed.
pub async fn doctor_notes(vars: &BTreeMap<String, String>) -> Vec<String> {
    let tools = directory().ok().map(|private| private.join("tools"));
    doctor_notes_for(vars, process_env, crate::cli::DEFAULT_URL, tools.as_deref()).await
}

/// [`doctor_notes`] with the environment, the default URL and Luuna's tools
/// folder given, for tests.
///
/// The saved token is checked when one is saved, because the desktop and
/// other shells use it; otherwise this shell's, with a note that only this
/// shell has it.
#[doc(hidden)]
pub async fn doctor_notes_for(
    vars: &BTreeMap<String, String>,
    env: impl Fn(&str) -> Option<String>,
    default_url: &str,
    tools: Option<&Path>,
) -> Vec<String> {
    use crate::failures::Failure;
    let mut notes = vec![pi_note(&env, vars, tools)];
    let set = |name: &str| env(name).filter(|v| !v.trim().is_empty());
    let saved = |name: &str| vars.get(name).filter(|v| !v.trim().is_empty()).cloned();
    let url = set("LUUNA_URL")
        .or_else(|| vars.get("LUUNA_URL").cloned())
        .unwrap_or_else(|| default_url.into());
    if url != default_url || !answers(&url).await {
        return notes;
    }
    for name in ["LUUNA_API_TOKEN", "LUUNA_DATA_DIR"] {
        if let (Some(shell), Some(kept)) = (set(name), saved(name)) {
            if shell != kept {
                notes.push(format!(
                    "This shell's {name} differs from the one saved in Luuna's private settings: this shell uses its own, the desktop and other shells the saved one."
                ));
            }
        }
    }
    let (token, from_shell) = match (saved("LUUNA_API_TOKEN"), set("LUUNA_API_TOKEN")) {
        (Some(token), _) => (token, false),
        (None, Some(token)) => {
            notes.push("LUUNA_API_TOKEN is only in this shell's environment; the desktop and other shells do not have it. Run lu init in this shell to save it, with LUUNA_DATA_DIR, in Luuna's private settings.".into());
            (token, true)
        }
        (None, None) => {
            notes.push(format!(
                "A Luuna runtime started elsewhere answers on {url}, and no LUUNA_API_TOKEN is set or saved. Export the LUUNA_API_TOKEN and LUUNA_DATA_DIR it was started with and run lu init to adopt it."
            ));
            return notes;
        }
    };
    let Ok(client) = Client::new(&url, &token) else {
        return notes;
    };
    let report = match tokio::time::timeout(
        Duration::from_secs(35),
        client.get("/doctor", &Signal::never()),
    )
    .await
    {
        Ok(Ok(report)) => report,
        Ok(Err(Failure::Api { status: 401, .. })) => {
            notes.push(if from_shell {
                format!(
                    "The runtime on {url} rejects this shell's LUUNA_API_TOKEN: it was started with another token. {SPLIT_IDENTITY_FIX}."
                )
            } else {
                format!(
                    "Split identity: the runtime on {url} rejects the LUUNA_API_TOKEN saved in Luuna's private settings, so the desktop and other shells cannot use it; it was started with another token and usually another data folder. {SPLIT_IDENTITY_FIX}."
                )
            });
            return notes;
        }
        Ok(Err(Failure::Api { status, .. })) => {
            notes.push(format!(
                "Luuna could not read the diagnostics of the runtime on {url} (HTTP {status}), so its identity was not checked."
            ));
            return notes;
        }
        _ => {
            notes.push(format!(
                "Luuna could not read the diagnostics of the runtime on {url} (no answer), so its identity was not checked."
            ));
            return notes;
        }
    };
    match (report.get("data_dir").as_str(), saved("LUUNA_DATA_DIR")) {
        (None, _) => notes.push(format!(
            "The runtime on {url} does not report its data folder (an older runtime), so Luuna cannot compare it with the saved LUUNA_DATA_DIR."
        )),
        (Some(running), Some(kept)) if !same_folder(running, &kept) => notes.push(format!(
            "Split identity: the runtime on {url} uses the data folder {running}, but Luuna's private settings name {kept} as LUUNA_DATA_DIR; projects registered in one are not in the other. {SPLIT_IDENTITY_FIX}."
        )),
        _ => {}
    }
    notes
}

/// `lu auth status | set <NAME> | remove <NAME>` (ADR 0070). Status shows
/// where each credential comes from and never a value; `set` reads the value
/// hidden (or from stdin when it is not a terminal) and keeps it in the
/// keychain when there is one, otherwise in the private settings file.
pub fn auth(args: &[String]) -> io::Result<String> {
    use crate::credentials::{self, Source};
    let private = directory()?;
    let path = private.join("environment.json");
    let vars = load(&path)?;
    let keychain = credentials::system();
    let env = |name: &str| std::env::var(name).ok();
    let usage =
        || io::Error::other("Usage: lu auth status | lu auth set <NAME> | lu auth remove <NAME>");
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["--help" | "-h" | "help"] => Ok("lu auth status          where each credential comes from (never its value)\nlu auth set <NAME>      save a credential: in the keychain when there is one, else the private settings file\nlu auth remove <NAME>   forget a saved credential\nOrder used: environment, keychain, private settings file. Names: ANTHROPIC_API_KEY, OPENAI_API_KEY, GEMINI_API_KEY, GOOGLE_API_KEY, MISTRAL_API_KEY, GROQ_API_KEY, XAI_API_KEY, OPENROUTER_API_KEY, LUUNA_GITHUB_TOKEN. LUUNA_KEYCHAIN=off keeps everything in the settings file.\nLUUNA_PI_AUTH_FILE (the absolute path of an OpenAI OAuth login file, kept in the settings file, never the keychain) makes Luuna's own Pi use OpenAI OAuth; lu auth remove LUUNA_PI_AUTH_FILE goes back to provider keys.\n".into()),
        [] | ["status"] => {
            let mut out = format!(
                "Credentials (values are never shown). Keychain: {}.\n",
                keychain.as_ref().map(|k| k.name()).unwrap_or("none")
            );
            for (name, source) in credentials::status(&env, &vars, keychain.as_deref()) {
                out.push_str(&format!("  {name:<20} {}\n", source.label()));
            }
            out.push_str(&format!(
                "  {:<20} {}\n",
                "LUUNA_PI_AUTH_FILE",
                auth_file(&env, &vars).map_or("not set", |(_, source)| source.label())
            ));
            Ok(out)
        }
        // The OAuth login file is a path, not a secret: it is kept in the
        // settings file, never the keychain (ADR 0089).
        ["set", "LUUNA_PI_AUTH_FILE"] => {
            let mut process = crate::cli::Process::real();
            let value = crate::cli::read_secret(
                "LUUNA_PI_AUTH_FILE (absolute path of the OpenAI OAuth login file)",
                &mut process,
            )
            .map_err(|_| io::Error::other("Cancelled; nothing was saved"))?;
            let value = value.trim();
            if value.is_empty() || !Path::new(value).is_absolute() {
                return Err(io::Error::other(
                    "LUUNA_PI_AUTH_FILE must be an absolute path; nothing was saved",
                ));
            }
            secure_dir(&private)?;
            let _lock = MintLock::acquire_blocking(&private)?;
            let mut vars = load(&path)?;
            vars.insert("LUUNA_PI_AUTH_FILE".into(), value.to_owned());
            save(&path, &vars)?;
            Ok("\nLUUNA_PI_AUTH_FILE saved in Luuna's private settings file. Luuna's own Pi uses OpenAI OAuth from the next runtime start (lu shutdown, then open Luuna); a Pi you chose yourself is not changed.\n".into())
        }
        ["remove", "LUUNA_PI_AUTH_FILE"] => {
            let _lock = if private.is_dir() {
                Some(MintLock::acquire_blocking(&private)?)
            } else {
                None
            };
            let mut vars = load(&path)?;
            if vars.remove("LUUNA_PI_AUTH_FILE").is_some() {
                save(&path, &vars)?;
            }
            Ok(if auth_file(&env, &BTreeMap::new()).is_some() {
                "LUUNA_PI_AUTH_FILE removed from Luuna's storage; it is still set in this shell's environment.\n".into()
            } else {
                "LUUNA_PI_AUTH_FILE removed. Luuna's own Pi uses provider keys from the next runtime start.\n".into()
            })
        }
        ["set", name] => {
            let mut process = crate::cli::Process::real();
            let value = crate::cli::read_secret(&format!("{name} (hidden)"), &mut process)
                .map_err(|_| io::Error::other("Cancelled; nothing was saved"))?;
            secure_dir(&private)?;
            // Read the settings again under the lock, so a concurrent `set`
            // or `remove` is never overwritten.
            let _lock = MintLock::acquire_blocking(&private)?;
            let mut vars = load(&path)?;
            let at = credentials::store(name, &value, &mut vars, keychain.as_deref())?;
            save(&path, &vars)?;
            let place = match at {
                Source::Keychain => keychain.as_ref().map(|k| k.name()).unwrap_or("keychain"),
                _ => "Luuna's private settings file",
            };
            Ok(format!(
                "\n{name} saved in {place}. A runtime that is already running keeps its old value until it restarts (lu shutdown, then open Luuna).\n"
            ))
        }
        ["remove", name] => {
            let _lock = if private.is_dir() {
                Some(MintLock::acquire_blocking(&private)?)
            } else {
                None
            };
            let mut vars = load(&path)?;
            credentials::forget(name, &mut vars, keychain.as_deref())?;
            if path.exists() {
                save(&path, &vars)?;
            }
            let still = credentials::source(name, &env, &vars, keychain.as_deref());
            Ok(if still == Source::Environment {
                format!("{name} removed from Luuna's storage; it is still set in this shell's environment.\n")
            } else {
                format!("{name} removed.\n")
            })
        }
        _ => Err(usage()),
    }
}

/// Prepares interactive init; callers relaunch with the returned environment rather
/// than mutating process environment after Tokio has started worker threads.
pub async fn prepare(root: &Path, vars: &mut BTreeMap<String, String>) -> io::Result<()> {
    prepare_with(root, vars, true).await
}

/// [`prepare`], asking for a missing provider key only when `ask_key`: `lu init --yes`
/// asks nothing and says how to set one (ADR 0085).
pub async fn prepare_with(
    _root: &Path,
    vars: &mut BTreeMap<String, String>,
    ask_key: bool,
) -> io::Result<()> {
    let private = directory()?;
    secure_dir(&private)?;
    let mut before = vars.clone();
    let tools = private.join("tools");
    secure_dir(&tools)?;
    let current = |name: &str, vars: &BTreeMap<String, String>| {
        std::env::var(name)
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| vars.get(name).cloned())
    };
    if current("LUUNA_API_TOKEN", vars).is_none() {
        vars.insert("LUUNA_API_TOKEN".into(), mint_token()?);
    }
    vars.entry("LUUNA_DATA_DIR".into())
        .or_insert_with(|| private.join("data").to_string_lossy().into_owned());
    let pi = tools.join("pi");
    let entry = pi_entry(&pi);
    // Never replace a user's Pi installation or its OAuth/configuration stores.
    let owned = owns_pi(vars, &entry);
    if current("LUUNA_PI_COMMAND", vars).is_none() || owned {
        // Init installs Luuna's own Pi, or brings it up to the latest release.
        let installed = if owned {
            installed_pi_version(&pi)
        } else {
            None
        };
        let latest = match &installed {
            Some(_) => match latest_pi_version(vars, &tools, None).await {
                Ok(latest) => Some(latest),
                Err(error) => {
                    eprintln!("Luuna could not check for a newer Pi ({error}); keeping the installed one.");
                    installed.clone()
                }
            },
            None => None,
        };
        // A damaged install (no entry point) is reinstalled even when its
        // manifest names the latest release.
        if installed.is_some() && installed == latest && entry.is_file() {
            let _ = fs::write(tools.join(PI_CHECKED), "");
        } else {
            // Held first, so a launch in another terminal waits for the
            // install instead of starting a runtime against the old Pi.
            let lock = PiInstallLock::acquire(&tools, Duration::from_secs(330))
                .await?
                .ok_or_else(|| {
                    io::Error::other("Another Luuna process is installing Pi; try again")
                })?;
            // A running runtime launches Pi from this folder: stop it so no
            // session starts during the swap. Init starts it again, and the
            // new runtime records the new version.
            let stopped = installed.is_some();
            if stopped {
                restart_owned_runtime(vars).await?;
            }
            eprintln!("Installing the latest Pi in Luuna's private tools folder…");
            if let Err(error) =
                install_latest_pi(&tools, vars, Duration::from_secs(300), None).await
            {
                // The previous Pi is intact: bring back the runtime init
                // stopped, without another attempt at the update today.
                let _ = fs::write(tools.join(PI_CHECKED), "");
                drop(lock);
                if stopped {
                    let _ = start_runtime(vars).await;
                }
                return Err(error);
            }
        }
        // An absolute path, so a runtime started from the desktop (whose
        // PATH may lack Homebrew or a version manager) still finds Node.
        let node = find_program("node").unwrap_or_else(|| PathBuf::from("node"));
        vars.insert(
            "LUUNA_PI_COMMAND".into(),
            node.to_string_lossy().into_owned(),
        );
        vars.insert(
            "LUUNA_PI_ARGS_JSON".into(),
            serde_json::to_string(&[entry]).map_err(io::Error::other)?,
        );
    }
    // Keep the generated token and the Pi binding even if the provider key is
    // skipped below, so a rerun neither regenerates nor reinstalls them.
    save_changes(&private, &before, vars).await?;
    before = vars.clone();
    // The credential chain (ADR 0070): environment, keychain, settings file;
    // the prompt comes last, only when none of them has a provider key.
    let keychain = crate::credentials::system();
    let env = |name: &str| std::env::var(name).ok();
    if !PROVIDER_KEYS.iter().any(|k| {
        crate::credentials::source(k, &env, vars, keychain.as_deref())
            != crate::credentials::Source::Missing
            || std::env::var(format!("LUUNA_PI_{k}")).is_ok_and(|v| !v.is_empty())
    }) && auth_file(&env, vars).is_none()
    {
        if !ask_key {
            eprintln!("No provider key is set in the environment, the keychain or Luuna's settings, and lu init --yes asks nothing, so none was requested. Model runs fail until one is set: lu auth set OPENROUTER_API_KEY (or another provider's key name).");
            return save_changes(&private, &before, vars).await;
        }
        let place = keychain
            .as_ref()
            .map(|k| k.name())
            .unwrap_or("Luuna's private configuration");
        eprintln!("Enter an OpenRouter provider key. It is hidden and saved only in {place}.");
        let mut process = crate::cli::Process::real();
        let key = crate::cli::read_secret("Provider key (hidden)", &mut process)
            .map_err(|_| io::Error::other("Provider setup cancelled"))?;
        if key.trim().is_empty() {
            return Err(io::Error::other(
                "A provider key is required; rerun lu init when one is available",
            ));
        }
        crate::credentials::store("OPENROUTER_API_KEY", &key, vars, keychain.as_deref())?;
    }
    save_changes(&private, &before, vars).await
}

/// The package folder of Luuna's own Pi inside its tools folder `pi`.
fn pi_package(pi: &Path) -> PathBuf {
    pi.join("node_modules").join(PI_NAME)
}

/// The entry point of Luuna's own Pi inside its tools folder `pi`.
fn pi_entry(pi: &Path) -> PathBuf {
    pi_package(pi).join("dist/bundle/cli.js")
}

/// A variable of this process's environment, set even when empty, which is
/// how [`owns_pi`] has always decided that a Pi is the user's own.
fn process_env(name: &str) -> Option<String> {
    std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
}

/// A non-blank environment value of `name`: what a runtime Luuna starts
/// actually gets, since a blank one is replaced by the saved value there
/// (see [`unset`]).
fn overriding(env: &dyn Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    env(name).filter(|value| !value.trim().is_empty())
}

/// Whether the saved settings run Luuna's own Pi from its private tools
/// folder, rather than a Pi the user chose. Only that one is ever updated.
fn owns_pi(vars: &BTreeMap<String, String>, entry: &Path) -> bool {
    owns_pi_with(&process_env, vars, entry)
}

/// [`owns_pi`] with the environment given. A `LUUNA_PI_COMMAND` or
/// `LUUNA_PI_ARGS_JSON` in the environment always means the user's own Pi.
fn owns_pi_with(
    env: &dyn Fn(&str) -> Option<String>,
    vars: &BTreeMap<String, String>,
    entry: &Path,
) -> bool {
    env("LUUNA_PI_COMMAND").is_none()
        && env("LUUNA_PI_ARGS_JSON").is_none()
        && vars.get("LUUNA_PI_COMMAND").is_some_and(|program| {
            Path::new(program)
                .file_stem()
                .is_some_and(|stem| stem == "node")
        })
        && vars.get("LUUNA_PI_ARGS_JSON").is_some_and(|args| {
            serde_json::from_str::<Vec<PathBuf>>(args)
                .is_ok_and(|args| args.len() == 1 && args[0] == entry)
        })
}

/// The OpenAI OAuth login file Luuna's own Pi uses (ADR 0089), and where it
/// is configured: a non-empty environment value first, then the private
/// settings file. `None` means Luuna's own Pi uses provider API keys.
fn auth_file(
    env: &dyn Fn(&str) -> Option<String>,
    vars: &BTreeMap<String, String>,
) -> Option<(String, crate::credentials::Source)> {
    use crate::credentials::Source;
    let set = |value: Option<String>| value.filter(|v| !v.trim().is_empty());
    set(env("LUUNA_PI_AUTH_FILE"))
        .map(|path| (path, Source::Environment))
        .or_else(|| {
            set(vars.get("LUUNA_PI_AUTH_FILE").cloned()).map(|path| (path, Source::Settings))
        })
}

/// The launcher arguments that run Luuna's own Pi with OpenAI OAuth (ADR
/// 0049, 0089): `None` unless the settings run Luuna's own Pi and an auth
/// file is configured. Writes the embedded OAuth launcher to its own private
/// tools folder, only when its bytes differ, and returns the OAuth form with
/// absolute paths. The saved settings keep the plain form, so `lu init` and
/// launches still recognise and update this Pi; `vars` is never changed. A
/// relative auth file is an error: Luuna never falls back to an API key.
#[doc(hidden)]
pub fn owned_pi_launch(
    env: &dyn Fn(&str) -> Option<String>,
    vars: &BTreeMap<String, String>,
    tools: &Path,
) -> io::Result<Option<Vec<String>>> {
    // Ownership is decided on the folder as `lu init` saved it, and on the
    // overrides the runtime gets: a blank LUUNA_PI_COMMAND or
    // LUUNA_PI_ARGS_JSON gives way to the saved value, so the runtime still
    // launches Luuna's own Pi and needs the launcher.
    let overrides = |name: &str| overriding(env, name);
    if !owns_pi_with(&overrides, vars, &pi_entry(&tools.join("pi"))) {
        return Ok(None);
    }
    let Some((auth, _)) = auth_file(env, vars) else {
        return Ok(None);
    };
    if !Path::new(&auth).is_absolute() {
        return Err(io::Error::other(
            "LUUNA_PI_AUTH_FILE must be the absolute path of your OpenAI OAuth login file; Luuna does not fall back to an API key. Correct it with lu auth set LUUNA_PI_AUTH_FILE, or remove it",
        ));
    }
    let tools = std::path::absolute(tools)?;
    let folder = tools.join(OAUTH_FOLDER);
    secure_dir(&folder)?;
    let launcher = folder.join("oauth-launch.mjs");
    write_if_different(&launcher, OAUTH_LAUNCHER)?;
    Ok(Some(vec![
        launcher.to_string_lossy().into_owned(),
        "--luuna-auth-file".into(),
        auth,
        "--luuna-pi-root".into(),
        pi_package(&tools.join("pi")).to_string_lossy().into_owned(),
    ]))
}

/// Replaces `path` with `bytes` through a temporary file and a rename, so a
/// runtime starting at the same time never reads half a file. Nothing is
/// written when the file already holds exactly these bytes.
fn write_if_different(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(path).is_ok_and(|current| current == bytes) {
        return Ok(());
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing private tools folder"))?;
    let temp = parent.join(format!(".write-{}.tmp", std::process::id()));
    let _ = fs::remove_file(&temp);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Held while Luuna's own Pi is installed or replaced, so two processes never
/// share the staging folders and no runtime starts against a Pi being
/// replaced. An operating-system file lock: it ends with its process, so a
/// crashed installer never leaves it held.
struct PiInstallLock(#[allow(dead_code)] fs::File);
impl PiInstallLock {
    /// Waits up to `wait` for the lock; `None` when another process still
    /// holds it.
    async fn acquire(tools: &Path, wait: Duration) -> io::Result<Option<PiInstallLock>> {
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(tools.join(".pi-install.lock"))?;
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Some(PiInstallLock(file))),
                Err(fs::TryLockError::WouldBlock) => {}
                Err(fs::TryLockError::Error(error)) => return Err(error),
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(None);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

/// Installs the latest Pi release as `tools/pi`, replacing an older one.
/// The caller holds [`PiInstallLock`].
/// Install scripts never run. The release is installed into a staging folder
/// first and swapped in only once complete, so a failed or timed-out install
/// leaves the previous Pi as it was.
async fn install_latest_pi(
    tools: &Path,
    vars: &BTreeMap<String, String>,
    limit: Duration,
    path: Option<&std::ffi::OsStr>,
) -> io::Result<()> {
    let pi = tools.join("pi");
    let next = tools.join("pi.next");
    let old = tools.join("pi.old");
    remove_tree(&next)?;
    remove_tree(&old)?;
    secure_dir(&next)?;
    // The release contains binaries only, so the manifest is embedded and
    // setup works without a source checkout.
    fs::write(next.join("package.json"), PI_PACKAGE)?;
    let latest = format!("{PI_NAME}@latest");
    let installed = run(
        "npm",
        &[
            "install",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
            "--no-save",
            &latest,
        ],
        &next,
        vars,
        limit,
        path,
    )
    .await
    .and_then(|()| {
        if pi_entry(&next).is_file() {
            Ok(())
        } else {
            Err(io::Error::other("npm finished without installing Pi"))
        }
    });
    if let Err(error) = installed {
        let _ = remove_tree(&next);
        return Err(error);
    }
    if pi.exists() {
        fs::rename(&pi, &old)?;
    }
    if let Err(error) = fs::rename(&next, &pi) {
        if old.exists() {
            let _ = fs::rename(&old, &pi);
        }
        let _ = remove_tree(&next);
        return Err(error);
    }
    let _ = remove_tree(&old);
    let _ = fs::write(tools.join(PI_CHECKED), "");
    Ok(())
}

fn remove_tree(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The version of the Pi installed in Luuna's tools folder `pi`.
fn installed_pi_version(pi: &Path) -> Option<String> {
    let manifest = fs::read(pi.join("node_modules").join(PI_NAME).join("package.json")).ok()?;
    let manifest: serde_json::Value = serde_json::from_slice(&manifest).ok()?;
    manifest["version"].as_str().map(str::to_owned)
}

/// The latest Pi release on the npm registry.
async fn latest_pi_version(
    vars: &BTreeMap<String, String>,
    cwd: &Path,
    path: Option<&std::ffi::OsStr>,
) -> io::Result<String> {
    let mut command = tool_command("npm", vars, path);
    command
        .args(["view", PI_NAME, "version"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(PI_QUERY_LIMIT, command.output())
        .await
        .map_err(|_| io::Error::other("npm did not answer in time"))??;
    let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() || version.is_empty() {
        return Err(io::Error::other(
            "npm could not report the latest Pi release",
        ));
    }
    Ok(version)
}

/// Keeps Luuna's own Pi on the latest release between inits. Called only
/// before the local runtime starts, so no session is using the files being
/// replaced. Looks at the registry at most once a day, counting failed
/// looks too; a failure keeps the installed Pi and is reported, never fatal.
/// `path` is the search path a desktop launch uses.
pub async fn update_owned_pi(vars: &BTreeMap<String, String>, path: Option<&std::ffi::OsStr>) {
    let Ok(private) = directory() else { return };
    let tools = private.join("tools");
    let pi = tools.join("pi");
    if !owns_pi(vars, &pi_entry(&pi)) || !tools.is_dir() {
        return;
    }
    // Wait for an install another process (such as `lu init`) is running, so
    // the runtime never starts against a Pi being replaced.
    let _lock = match PiInstallLock::acquire(&tools, PI_UPDATE_LIMIT).await {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            eprintln!(
                "Another Luuna process is still installing Pi; starting with the installed one."
            );
            return;
        }
        Err(error) => {
            eprintln!("Luuna could not check its Pi ({error}); using the installed one.");
            return;
        }
    };
    let damaged = !pi_entry(&pi).is_file();
    let checked = tools.join(PI_CHECKED);
    let recent = fs::metadata(&checked)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.elapsed().ok())
        .is_some_and(|age| age < PI_CHECK_INTERVAL);
    if recent && !damaged {
        return;
    }
    let _ = fs::write(&checked, "");
    let latest = match latest_pi_version(vars, &tools, path).await {
        Ok(latest) => latest,
        Err(error) => {
            eprintln!("Luuna could not check for a newer Pi ({error}); using the installed one.");
            return;
        }
    };
    if !damaged && installed_pi_version(&pi).as_deref() == Some(latest.as_str()) {
        return;
    }
    eprintln!("Updating Luuna's Pi to {latest}…");
    if let Err(error) = install_latest_pi(&tools, vars, PI_UPDATE_LIMIT, path).await {
        eprintln!("Luuna could not update Pi ({error}); using the installed one.");
    }
}

/// Saves only what `vars` changed since `before`, merged under the settings
/// lock into the file as it is now. Init can wait minutes (installing Pi, the
/// key prompt); a `lu auth set` or `remove` in that time is kept (ADR 0070).
/// `vars` becomes the merged settings.
async fn save_changes(
    private: &Path,
    before: &BTreeMap<String, String>,
    vars: &mut BTreeMap<String, String>,
) -> io::Result<()> {
    let _lock = MintLock::acquire(private).await?;
    merge_changes(&private.join("environment.json"), before, vars)
}

fn merge_changes(
    path: &Path,
    before: &BTreeMap<String, String>,
    vars: &mut BTreeMap<String, String>,
) -> io::Result<()> {
    use crate::credentials::{keychain_names, set_keychain_names, KEYCHAIN_NAMES};
    let mut fresh = load(path)?;
    for (name, value) in vars.iter() {
        if name != KEYCHAIN_NAMES && before.get(name) != Some(value) {
            fresh.insert(name.clone(), value.clone());
        }
    }
    for name in before.keys() {
        if name != KEYCHAIN_NAMES && !vars.contains_key(name) {
            fresh.remove(name);
        }
    }
    // The keychain marker is a list: apply the names added or removed.
    let (was, now) = (keychain_names(before), keychain_names(vars));
    let mut names = keychain_names(&fresh);
    names.retain(|name| now.contains(name) || !was.contains(name));
    names.extend(now.into_iter().filter(|name| !was.contains(name)));
    set_keychain_names(&mut fresh, names);
    save(path, &fresh)?;
    *vars = fresh;
    Ok(())
}

/// What Luuna adds to the environment of the runtime it starts or restarts,
/// beyond what the runtime inherits: every saved setting the shell does not
/// set (provider keys in the settings file included), then every credential
/// `lu auth set` kept in the keychain (ADR 0070, luuna-e088). Keychain values
/// go to the runtime alone; the list of their names stays bookkeeping. A
/// value the shell exports, unless blank, wins over both.
pub fn runtime_environment(
    vars: &BTreeMap<String, String>,
    env: &dyn Fn(&str) -> Option<String>,
    keychain: Option<&dyn crate::credentials::Keychain>,
) -> Vec<(String, String)> {
    let unset = |name: &str| env(name).is_none_or(|v| v.trim().is_empty());
    let mut runtime: Vec<(String, String)> = vars
        .iter()
        .filter(|(name, _)| unset(name) && *name != crate::credentials::KEYCHAIN_NAMES)
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    // Later entries win, as they did when each was set on the command.
    runtime.extend(crate::credentials::from_keychain(env, vars, keychain));
    runtime
}

/// The service token and URL of the local runtime, starting the installed
/// runtime with the private settings when nothing answers on the URL.
pub async fn start_runtime(vars: &BTreeMap<String, String>) -> io::Result<Client> {
    start_runtime_with_path(vars, None, &process_env, crate::cli::DEFAULT_URL, None).await
}

/// What a restart carries over from the runtime it replaces (luuna-fe51,
/// luuna-553b): its data folder and its writer limit, whatever the shell says.
struct Reopen<'a> {
    data_dir: &'a std::path::Path,
    writers_per_repository: Option<u32>,
}

async fn start_runtime_with_path(
    vars: &BTreeMap<String, String>,
    path: Option<std::ffi::OsString>,
    env: &dyn Fn(&str) -> Option<String>,
    default_url: &str,
    reopen: Option<Reopen<'_>>,
) -> io::Result<Client> {
    let value = |name: &str| {
        env(name)
            .filter(|v| !v.trim().is_empty())
            .or_else(|| vars.get(name).cloned())
    };
    let token = value("LUUNA_API_TOKEN").unwrap_or_default();
    let url = value("LUUNA_URL").unwrap_or_else(|| default_url.into());
    let client = Client::new(&url, &token)
        .map_err(|_| io::Error::other("Invalid runtime URL or service token"))?;
    // A runtime that answers, even one still starting, is never joined by a
    // second one: Luuna waits for it to become ready (luuna-2a39).
    match wait_while_starting(&client).await {
        Liveness::Ready => return Ok(client),
        Liveness::Starting => return Err(still_starting()),
        Liveness::Absent => {}
    }
    // Nothing runs Pi while the runtime is stopped: bring it up to date.
    update_owned_pi(vars, path.as_deref()).await;
    let executable = installed_runtime()?;
    if !executable.is_file() {
        return Err(io::Error::other(
            "The runtime executable is missing beside luuna; reinstall the complete Luuna release",
        ));
    }
    let private = directory()?;
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(private.join("runtime.log"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            private.join("runtime.log"),
            fs::Permissions::from_mode(0o600),
        )?;
    }
    let mut command = Command::new(executable);
    let keychain = crate::credentials::system();
    command.envs(runtime_environment(vars, &process_env, keychain.as_deref()));
    // A restart reopens the folder the stopped runtime used (luuna-fe51),
    // with the writer limit it ran with (luuna-553b).
    if let Some(reopen) = &reopen {
        command.env("LUUNA_DATA_DIR", reopen.data_dir);
        if let Some(limit) = reopen.writers_per_repository {
            command.env("LUUNA_WRITERS_PER_REPOSITORY", limit.to_string());
        }
    }
    // Luuna's own Pi with an OpenAI OAuth login runs through the OAuth
    // launcher (ADR 0089); the saved settings keep the plain form.
    if let Some(args) = owned_pi_launch(&process_env, vars, &private.join("tools"))? {
        command.env(
            "LUUNA_PI_ARGS_JSON",
            serde_json::to_string(&args).map_err(io::Error::other)?,
        );
    }
    if let Some(path) = &path {
        command.env("PATH", path);
    }
    command
        .current_dir(&private)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn()?;
    let spawned = tokio::time::Instant::now();
    let mut answered = false;
    loop {
        if child.try_wait()?.is_some() {
            // Another launch may have started the same runtime first.
            return match wait_while_starting(&client).await {
                Liveness::Ready => Ok(client),
                Liveness::Starting => Err(still_starting()),
                Liveness::Absent => Err(io::Error::other(
                    "Runtime startup failed; inspect Luuna's private runtime.log",
                )),
            };
        }
        match liveness(&client).await {
            Liveness::Ready => break,
            // Alive and opening its data directory: follow its own
            // readiness rather than a fixed limit. A runtime that answers
            // is never stopped here, so a slow start never leads to a
            // second one; past the limit it keeps running and the next
            // command waits for it again.
            Liveness::Starting => answered = true,
            Liveness::Absent if !answered && spawned.elapsed() > NO_ANSWER_LIMIT => {
                let _ = child.kill().await;
                return Err(io::Error::other("Runtime did not become ready; check the private log and whether another service owns the port"));
            }
            Liveness::Absent => {}
        }
        if answered && spawned.elapsed() > STARTING_LIMIT {
            return Err(still_starting());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(client)
}

/// How long a runtime Luuna started may go without answering at all (not even
/// `starting`) before Luuna stops it.
const NO_ANSWER_LIMIT: Duration = Duration::from_secs(20);

/// The `luuna-runtime` installed beside this client: the one Luuna starts.
pub fn installed_runtime() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?
        .parent()
        .ok_or_else(|| io::Error::other("Missing executable directory"))?
        .join(if cfg!(windows) {
            "luuna-runtime.exe"
        } else {
            "luuna-runtime"
        }))
}

/// One line for stderr when the runtime that answers was built from other
/// sources than `installed`, the runtime beside this client: after a
/// rebuild the old runtime keeps running until it is restarted. Commands
/// still answer from it, so nothing is refused and stdout (JSON included)
/// is untouched (luuna-bd04). `None` when the builds match or either
/// identity cannot be read; `program` is the command's name (`lu`).
pub async fn stale_build_note(client: &Client, installed: &Path, program: &str) -> Option<String> {
    let health = tokio::time::timeout(
        Duration::from_secs(2),
        client.get("/health", &Signal::never()),
    )
    .await
    .ok()?
    .ok()?;
    let running = health.get("build_identity").as_str()?.trim().to_owned();
    // The installed runtime prints its identity and exits; it reads no
    // settings and no data directory. With no environment, a runtime too old
    // to know the command refuses to start for want of a token.
    let mut command = Command::new(installed);
    command
        .arg("build-identity")
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(5), command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let installed = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    let bound = |identity: &str| identity.starts_with("sha256:");
    if !bound(&running) || !bound(&installed) || running == installed {
        return None;
    }
    let short = |identity: &str| identity.chars().take(19).collect::<String>();
    // A runtime from before luuna-bd04, or one busy admitting a run, does
    // not say which runs are active: say so rather than imply none are.
    let runs = match health.get("active_runs").as_arr().map(Vec::len) {
        None => "it does not report its active runs, so check them with run list first".to_owned(),
        Some(0) => "no runs are active".to_owned(),
        Some(1) => "1 active run would be stopped (an implementing writer may finish its attempt first)".to_owned(),
        Some(n) => format!("{n} active runs would be stopped (implementing writers may finish their attempt first)"),
    };
    Some(format!(
        "Luuna: the running runtime is build {}, not the installed {}; commands still answer from the running one. To load the new build, run {program} shutdown and then any {program} command ({runs}).",
        short(&running),
        short(&installed),
    ))
}

/// How long Luuna waits for a runtime that answers `starting` (it is opening
/// its data directory) to become ready. It is never stopped for being slow.
const STARTING_LIMIT: Duration = Duration::from_secs(600);

/// What the runtime on a URL says about itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Liveness {
    /// Health answers: the API is served.
    Ready,
    /// Health answers 503: a runtime is there and still starting.
    Starting,
    /// No answer: nothing listens, or something that is not a runtime.
    Absent,
}

async fn liveness(client: &Client) -> Liveness {
    match tokio::time::timeout(
        Duration::from_secs(2),
        client.get("/health", &Signal::never()),
    )
    .await
    {
        Ok(Ok(_)) => Liveness::Ready,
        Ok(Err(crate::failures::Failure::Api { status: 503, .. })) => Liveness::Starting,
        _ => Liveness::Absent,
    }
}

/// [`liveness`], waiting up to [`STARTING_LIMIT`] while the runtime is
/// starting; `Starting` means it still was at the limit.
async fn wait_while_starting(client: &Client) -> Liveness {
    let since = tokio::time::Instant::now();
    loop {
        let now = liveness(client).await;
        if now != Liveness::Starting || since.elapsed() > STARTING_LIMIT {
            return now;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn still_starting() -> io::Error {
    io::Error::other(format!(
        "The Luuna runtime is still starting after {} minutes; it keeps running. Try again shortly, or inspect Luuna's private runtime.log",
        STARTING_LIMIT.as_secs() / 60
    ))
}

/// The first executable named `name` on PATH.
fn find_program(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
}

/// PATH for a runtime the desktop starts. An app opened from Finder gets a
/// minimal PATH, so the usual Homebrew and system tool folders are appended
/// (never prepended) for Git, Python and Node.
fn desktop_search_path() -> std::ffi::OsString {
    let mut directories: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    for extra in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        let extra = PathBuf::from(extra);
        if !directories.contains(&extra) {
            directories.push(extra);
        }
    }
    std::env::join_paths(directories).unwrap_or_default()
}

/// `luuna-tui desktop-connection`: the desktop app's local start on macOS and
/// Linux (ADR 0065). Starts the runtime from the private settings `lu init`
/// saved and prints one JSON line with the URL and service token on stdout,
/// which the desktop reads over an anonymous pipe. Nothing else is printed there.
pub async fn desktop_connection() -> io::Result<String> {
    desktop_connection_with(&process_env, crate::cli::DEFAULT_URL, directory()?).await
}

/// [`desktop_connection`] with the environment, the default URL and the
/// private directory given, for tests.
#[doc(hidden)]
pub async fn desktop_connection_with(
    env: &dyn Fn(&str) -> Option<String>,
    default_url: &str,
    private: PathBuf,
) -> io::Result<String> {
    let mut vars = load(&private.join("environment.json"))?;
    mint_service_token(&mut vars, env, default_url, || Ok(private.clone())).await?;
    let token = env("LUUNA_API_TOKEN")
        .filter(|token| !token.is_empty())
        .or_else(|| vars.get("LUUNA_API_TOKEN").cloned())
        .ok_or_else(|| {
            io::Error::other(
                "A runtime someone started by hand already answers on the default port; stop it, or set LUUNA_API_TOKEN to its token",
            )
        })?;
    let url = env("LUUNA_URL").unwrap_or_else(|| default_url.into());
    if url != default_url {
        return Err(io::Error::other(
            "The desktop starts only the default local runtime; unset LUUNA_URL",
        ));
    }
    start_runtime_with_path(&vars, Some(desktop_search_path()), env, default_url, None).await?;
    // A token the running runtime rejects is never handed to the desktop
    // (ADR 0089); an unconfirmed check keeps the connection as before.
    if matches!(check_token(&url, &token).await, TokenCheck::Rejected) {
        return Err(io::Error::other(
            "the runtime on the default port rejects the service token Luuna saved (a split identity), so the desktop cannot use it; run lu doctor in a terminal for the fix",
        ));
    }
    serde_json::to_string(&serde_json::json!({"url": url, "token": token}))
        .map_err(io::Error::other)
}

pub async fn ensure_runtime(vars: &BTreeMap<String, String>) -> io::Result<()> {
    let client = start_runtime(vars).await?;
    let doctor = tokio::time::timeout(
        Duration::from_secs(35),
        client.get("/doctor", &Signal::never()),
    )
    .await
    .map_err(|_| io::Error::other("Runtime diagnostics timed out"))?
    .map_err(|failure| match failure {
        crate::failures::Failure::Api { status: 401, .. } => io::Error::other(format!(
            "The runtime that answers rejects the service token Luuna uses: a split identity. {SPLIT_IDENTITY_FIX}. lu doctor explains more"
        )),
        _ => io::Error::other("Runtime diagnostics failed"),
    })?;
    for item in doctor.get("items").items() {
        if item.get("status").as_str() != Some("ok") {
            eprintln!("{}: {}", item.get("name").js(), item.get("detail").js());
        }
    }
    // The data folder Luuna would start the runtime with: this shell's, else
    // the saved one.
    let folder = std::env::var("LUUNA_DATA_DIR")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| vars.get("LUUNA_DATA_DIR").cloned());
    if let (Some(running), Some(folder)) = (doctor.get("data_dir").as_str(), folder) {
        if !same_folder(running, &folder) {
            eprintln!(
                "Split identity: the runtime that answers uses the data folder {running}, but Luuna's settings name {folder} as LUUNA_DATA_DIR. {SPLIT_IDENTITY_FIX}."
            );
        }
    }
    if doctor.get("ok") != &crate::js::J::Bool(true) {
        return Err(io::Error::other("Runtime diagnostics require attention; run lu doctor for the named missing prerequisites"));
    }
    eprintln!("Luuna runtime diagnostics passed. GitHub publication is optional; configure its token when you want to publish.");
    Ok(())
}

/// Local recovery is explicit and never changes the baseline policy.
pub async fn git(root: &Path, args: &[&str]) -> io::Result<String> {
    use tokio::io::AsyncReadExt;
    let mut child = Command::new("git")
        .arg("--no-optional-locks")
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Git output unavailable"))?;
    let result = tokio::time::timeout(Duration::from_secs(30), async {
        let mut bytes = Vec::new();
        (&mut stdout)
            .take(256 * 1024 + 1)
            .read_to_end(&mut bytes)
            .await?;
        if bytes.len() > 256 * 1024 {
            return Err(io::Error::other(
                "Too many changed paths to display; use your Git client before continuing",
            ));
        }
        if !child.wait().await?.success() {
            return Err(io::Error::other(
                "Git recovery failed; use your Git client before continuing",
            ));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    })
    .await;
    match result {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => {
            let _ = child.kill().await;
            Err(error)
        }
        Err(_) => {
            let _ = child.kill().await;
            Err(io::Error::other("Git recovery timed out"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_relaunch_carries_settings_but_no_credential() {
        let mut vars: BTreeMap<String, String> = crate::credentials::NAMES
            .iter()
            .map(|name| ((*name).to_owned(), "synthetic".to_owned()))
            .collect();
        vars.insert("LUUNA_API_TOKEN".into(), "service".into());
        vars.insert("LUUNA_DATA_DIR".into(), "/data".into());
        vars.insert("LUUNA_PI_AUTH_FILE".into(), "/auth.json".into());
        let names: Vec<String> = relaunch_environment(vars)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        for name in crate::credentials::NAMES {
            assert!(!names.contains(&(*name).to_owned()), "{name} reached lu");
        }
        // Set in the test's environment or not, the others pass unless set.
        for name in ["LUUNA_API_TOKEN", "LUUNA_DATA_DIR", "LUUNA_PI_AUTH_FILE"] {
            assert_eq!(names.contains(&name.to_owned()), unset(name), "{name}");
        }
    }

    /// A keychain that keeps secrets in memory, standing in for the macOS
    /// Keychain or the Secret Service.
    #[derive(Default)]
    struct MemoryKeychain(std::cell::RefCell<BTreeMap<String, String>>);
    impl crate::credentials::Keychain for MemoryKeychain {
        fn name(&self) -> &'static str {
            "memory"
        }
        fn get(&self, account: &str) -> Option<String> {
            self.0.borrow().get(account).cloned()
        }
        fn set(&self, account: &str, value: &str) -> io::Result<()> {
            self.0.borrow_mut().insert(account.into(), value.into());
            Ok(())
        }
        fn remove(&self, account: &str) -> io::Result<()> {
            self.0.borrow_mut().remove(account);
            Ok(())
        }
    }

    /// luuna-e088: on a fresh install, `lu auth set OPENROUTER_API_KEY`
    /// keeps the key in the keychain, and the runtime Luuna starts (or
    /// restarts) next gets it, without the settings file ever holding it.
    #[test]
    fn a_key_set_in_the_keychain_reaches_the_runtime_luuna_starts() {
        let keychain = MemoryKeychain::default();
        let mut vars = BTreeMap::from([
            ("LUUNA_API_TOKEN".to_owned(), "service".to_owned()),
            ("LUUNA_DATA_DIR".to_owned(), "/data".to_owned()),
        ]);
        // What `lu auth set OPENROUTER_API_KEY` does with a keychain.
        let at = crate::credentials::store(
            "OPENROUTER_API_KEY",
            "synthetic-openrouter",
            &mut vars,
            Some(&keychain),
        )
        .unwrap();
        assert_eq!(at, crate::credentials::Source::Keychain);
        assert!(!vars.contains_key("OPENROUTER_API_KEY"));
        // A key kept in the settings file (no keychain when it was set).
        vars.insert("OPENAI_API_KEY".into(), "synthetic-openai".into());
        let nothing = |_: &str| None;
        let runtime: BTreeMap<String, String> =
            runtime_environment(&vars, &nothing, Some(&keychain))
                .into_iter()
                .collect();
        assert_eq!(runtime["OPENROUTER_API_KEY"], "synthetic-openrouter");
        assert_eq!(runtime["OPENAI_API_KEY"], "synthetic-openai");
        assert_eq!(runtime["LUUNA_API_TOKEN"], "service");
        assert_eq!(runtime["LUUNA_DATA_DIR"], "/data");
        // The list of keychain names is bookkeeping, never runtime settings.
        assert!(!runtime.contains_key(crate::credentials::KEYCHAIN_NAMES));
        // Without a usable keychain, the keychain key stays out; nothing else
        // stands in for it.
        let without: BTreeMap<String, String> = runtime_environment(&vars, &nothing, None)
            .into_iter()
            .collect();
        assert!(!without.contains_key("OPENROUTER_API_KEY"));
        assert_eq!(without["OPENAI_API_KEY"], "synthetic-openai");
    }

    #[test]
    fn the_shells_values_win_over_the_keychain_and_the_settings_file() {
        let keychain = MemoryKeychain::default();
        let mut vars = BTreeMap::from([("OPENAI_API_KEY".to_owned(), "from-file".to_owned())]);
        crate::credentials::store(
            "OPENROUTER_API_KEY",
            "from-keychain",
            &mut vars,
            Some(&keychain),
        )
        .unwrap();
        // Exported in the shell that starts the runtime: the child inherits
        // them, so Luuna sets neither.
        let shell = |name: &str| {
            matches!(name, "OPENAI_API_KEY" | "OPENROUTER_API_KEY").then(|| "exported".to_owned())
        };
        let runtime = runtime_environment(&vars, &shell, Some(&keychain));
        assert!(
            runtime.is_empty(),
            "{:?}",
            runtime.iter().map(|(n, _)| n).collect::<Vec<_>>()
        );
        // A blank export does not count as set.
        let blank = |name: &str| (name == "OPENROUTER_API_KEY").then(|| "  ".to_owned());
        let runtime: BTreeMap<String, String> = runtime_environment(&vars, &blank, Some(&keychain))
            .into_iter()
            .collect();
        assert_eq!(runtime["OPENROUTER_API_KEY"], "from-keychain");
        assert_eq!(runtime["OPENAI_API_KEY"], "from-file");
    }

    #[test]
    fn init_keeps_credentials_saved_while_it_waited() {
        let dir = std::env::temp_dir().join(format!("luuna-merge-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("environment.json");
        let before = BTreeMap::from([("LUUNA_DATA_DIR".to_owned(), "/data".to_owned())]);
        save(&path, &before).unwrap();
        // While init waited, `lu auth set` saved one key in the file and
        // another in the keychain.
        let mut meanwhile = before.clone();
        meanwhile.insert("OPENAI_API_KEY".into(), "file-key".into());
        meanwhile.insert("LUUNA_KEYCHAIN_NAMES".into(), "LUUNA_GITHUB_TOKEN".into());
        save(&path, &meanwhile).unwrap();
        // Init minted a token and put the provider key in the keychain.
        let mut vars = before.clone();
        vars.insert("LUUNA_API_TOKEN".into(), "minted".into());
        vars.insert("LUUNA_KEYCHAIN_NAMES".into(), "OPENROUTER_API_KEY".into());
        merge_changes(&path, &before, &mut vars).unwrap();
        let saved = load(&path).unwrap();
        assert_eq!(saved, vars);
        assert_eq!(saved["OPENAI_API_KEY"], "file-key");
        assert_eq!(saved["LUUNA_API_TOKEN"], "minted");
        assert_eq!(
            saved["LUUNA_KEYCHAIN_NAMES"],
            "LUUNA_GITHUB_TOKEN,OPENROUTER_API_KEY"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_desktop_runtime_path_appends_the_usual_tool_folders_once() {
        let path = desktop_search_path();
        let directories: Vec<PathBuf> = std::env::split_paths(&path).collect();
        for extra in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
            let count = directories
                .iter()
                .filter(|d| *d == Path::new(extra))
                .count();
            assert_eq!(count, 1, "{extra}");
        }
    }
    #[test]
    fn private_settings_roundtrip_and_refuse_unsafe_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private/environment.json");
        let vars = BTreeMap::from([("OPENROUTER_API_KEY".into(), "synthetic-key".into())]);
        save(&path, &vars).unwrap();
        assert_eq!(load(&path).unwrap(), vars);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(load(&path).is_err());
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        fs::write(&path, r#"{"UNRELATED":"synthetic"}"#).unwrap();
        assert!(load(&path).is_err());
        assert!(!load(&dir.path().join("missing"))
            .unwrap()
            .contains_key("OPENROUTER_API_KEY"));
    }
    #[cfg(unix)]
    #[test]
    fn a_symlinked_parent_cannot_redirect_new_secrets_into_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        let repository = dir.path().join("repository");
        fs::create_dir_all(repository.join(".git")).unwrap();
        std::os::unix::fs::symlink(&repository, dir.path().join("config-link")).unwrap();
        let target = dir.path().join("config-link/private/environment.json");
        assert!(save(&target, &BTreeMap::new()).is_err());
        assert!(!target.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_cannot_supply_private_settings() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("real"), "{}").unwrap();
        std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join("link")).unwrap();
        assert!(load(&dir.path().join("link")).is_err());
    }

    /// Settings that run Luuna's own Pi from `tools`, as `lu init` saves them.
    fn owned_settings(tools: &Path, auth: &Path) -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                "LUUNA_PI_COMMAND".to_owned(),
                "/usr/local/bin/node".to_owned(),
            ),
            (
                "LUUNA_PI_ARGS_JSON".to_owned(),
                serde_json::to_string(&[pi_entry(&tools.join("pi"))]).unwrap(),
            ),
            (
                "LUUNA_PI_AUTH_FILE".to_owned(),
                auth.to_string_lossy().into_owned(),
            ),
        ])
    }

    #[test]
    fn luunas_own_pi_with_oauth_configured_is_still_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let tools = dir.path().join("tools");
        let vars = owned_settings(&tools, &dir.path().join("pi-auth.json"));
        let none = |_: &str| None;
        let entry = pi_entry(&tools.join("pi"));
        assert!(owns_pi_with(&none, &vars, &entry));
        // The OAuth form is applied to the runtime only: the saved settings
        // keep the plain form, so init and launches still update this Pi.
        let args = owned_pi_launch(&none, &vars, &tools).unwrap().unwrap();
        assert_eq!(args[1], "--luuna-auth-file");
        assert!(owns_pi_with(&none, &vars, &entry));
        // The auth file is a setting the private settings file may hold.
        let path = dir.path().join("private/environment.json");
        save(&path, &vars).unwrap();
        assert_eq!(load(&path).unwrap(), vars);
        // A Pi named in the environment is the user's own, as before.
        let chosen = |name: &str| (name == "LUUNA_PI_COMMAND").then(|| "/opt/pi/bin/pi".to_owned());
        assert!(!owns_pi_with(&chosen, &vars, &entry));
    }

    #[cfg(unix)]
    #[test]
    fn the_oauth_launcher_is_rewritten_only_when_it_differs() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let tools = dir.path().join("tools");
        let vars = owned_settings(&tools, &dir.path().join("pi-auth.json"));
        let none = |_: &str| None;
        owned_pi_launch(&none, &vars, &tools).unwrap().unwrap();
        let folder = tools.join(OAUTH_FOLDER);
        let launcher = folder.join("oauth-launch.mjs");
        assert_eq!(fs::read(&launcher).unwrap(), OAUTH_LAUNCHER);
        assert_eq!(
            fs::metadata(&folder).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let first = fs::metadata(&launcher).unwrap().ino();
        owned_pi_launch(&none, &vars, &tools).unwrap().unwrap();
        assert_eq!(
            fs::metadata(&launcher).unwrap().ino(),
            first,
            "an identical launcher was written again"
        );
        fs::write(&launcher, "stale launcher").unwrap();
        owned_pi_launch(&none, &vars, &tools).unwrap().unwrap();
        assert_eq!(fs::read(&launcher).unwrap(), OAUTH_LAUNCHER);
        // Only the launcher is left: no temporary file.
        let names: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["oauth-launch.mjs"]);
    }
}
