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
    for _ in 0..200 {
        if !answers(&url).await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(io::Error::other(
        "The local runtime did not stop to pick up the new settings; stop it and run lu init again",
    ))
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
        ["--help" | "-h" | "help"] => Ok("lu auth status          where each credential comes from (never its value)\nlu auth set <NAME>      save a credential: in the keychain when there is one, else the private settings file\nlu auth remove <NAME>   forget a saved credential\nOrder used: environment, keychain, private settings file. Names: ANTHROPIC_API_KEY, OPENAI_API_KEY, GEMINI_API_KEY, GOOGLE_API_KEY, MISTRAL_API_KEY, GROQ_API_KEY, XAI_API_KEY, OPENROUTER_API_KEY, LUUNA_GITHUB_TOKEN. LUUNA_KEYCHAIN=off keeps everything in the settings file.\n".into()),
        [] | ["status"] => {
            let mut out = format!(
                "Credentials (values are never shown). Keychain: {}.\n",
                keychain.as_ref().map(|k| k.name()).unwrap_or("none")
            );
            for (name, source) in credentials::status(&env, &vars, keychain.as_deref()) {
                out.push_str(&format!("  {name:<20} {}\n", source.label()));
            }
            let pi = std::env::var_os("LUUNA_PI_AUTH_FILE").is_some();
            out.push_str(&format!(
                "  {:<20} {}\n",
                "LUUNA_PI_AUTH_FILE",
                if pi { "environment" } else { "not set" }
            ));
            Ok(out)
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
    }) && std::env::var_os("LUUNA_PI_AUTH_FILE").is_none()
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

/// The entry point of Luuna's own Pi inside its tools folder `pi`.
fn pi_entry(pi: &Path) -> PathBuf {
    pi.join("node_modules")
        .join(PI_NAME)
        .join("dist/bundle/cli.js")
}

/// Whether the saved settings run Luuna's own Pi from its private tools
/// folder, rather than a Pi the user chose. Only that one is ever updated.
fn owns_pi(vars: &BTreeMap<String, String>, entry: &Path) -> bool {
    std::env::var_os("LUUNA_PI_COMMAND").is_none()
        && std::env::var_os("LUUNA_PI_ARGS_JSON").is_none()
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

/// The service token and URL of the local runtime, starting the installed
/// runtime with the private settings when nothing answers on the URL.
pub async fn start_runtime(vars: &BTreeMap<String, String>) -> io::Result<Client> {
    start_runtime_with_path(vars, None).await
}

async fn start_runtime_with_path(
    vars: &BTreeMap<String, String>,
    path: Option<std::ffi::OsString>,
) -> io::Result<Client> {
    let value = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| vars.get(name).cloned())
    };
    let token = value("LUUNA_API_TOKEN").unwrap_or_default();
    let url = value("LUUNA_URL").unwrap_or_else(|| crate::cli::DEFAULT_URL.into());
    let client = Client::new(&url, &token)
        .map_err(|_| io::Error::other("Invalid runtime URL or service token"))?;
    let health = || async {
        tokio::time::timeout(
            Duration::from_secs(2),
            client.get("/health", &Signal::never()),
        )
        .await
        .is_ok_and(|r| r.is_ok())
    };
    if !health().await {
        // Nothing runs Pi while the runtime is stopped: bring it up to date.
        update_owned_pi(vars, path.as_deref()).await;
        let executable = std::env::current_exe()?
            .parent()
            .ok_or_else(|| io::Error::other("Missing executable directory"))?
            .join(if cfg!(windows) {
                "luuna-runtime.exe"
            } else {
                "luuna-runtime"
            });
        if !executable.is_file() {
            return Err(io::Error::other("The runtime executable is missing beside luuna; reinstall the complete Luuna release"));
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
        for (name, value) in vars {
            if unset(name) && name != crate::credentials::KEYCHAIN_NAMES {
                command.env(name, value);
            }
        }
        // Credentials kept in the keychain reach only the runtime (ADR 0070).
        let keychain = crate::credentials::system();
        let env = |name: &str| std::env::var(name).ok();
        for (name, value) in crate::credentials::from_keychain(&env, vars, keychain.as_deref()) {
            command.env(name, value);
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
        let mut ready = false;
        for _ in 0..100 {
            if child.try_wait()?.is_some() {
                // Another launch may have started the same runtime first.
                if health().await {
                    ready = true;
                    break;
                }
                return Err(io::Error::other(
                    "Runtime startup failed; inspect Luuna's private runtime.log",
                ));
            }
            if health().await {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if !ready {
            let _ = child.kill().await;
            return Err(io::Error::other("Runtime did not become ready; check the private log and whether another service owns the port"));
        }
    }
    Ok(client)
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
    let mut vars = load(&directory()?.join("environment.json"))?;
    ensure_service_token(&mut vars).await?;
    let token = std::env::var("LUUNA_API_TOKEN")
        .ok()
        .filter(|token| !token.is_empty())
        .or_else(|| vars.get("LUUNA_API_TOKEN").cloned())
        .ok_or_else(|| {
            io::Error::other(
                "A runtime someone started by hand already answers on the default port; stop it, or set LUUNA_API_TOKEN to its token",
            )
        })?;
    let url = std::env::var("LUUNA_URL").unwrap_or_else(|_| crate::cli::DEFAULT_URL.into());
    if url != crate::cli::DEFAULT_URL {
        return Err(io::Error::other(
            "The desktop starts only the default local runtime; unset LUUNA_URL",
        ));
    }
    start_runtime_with_path(&vars, Some(desktop_search_path())).await?;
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
    .map_err(|_| io::Error::other("Runtime diagnostics failed"))?;
    for item in doctor.get("items").items() {
        if item.get("status").as_str() != Some("ok") {
            eprintln!("{}: {}", item.get("name").js(), item.get("detail").js());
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
}
