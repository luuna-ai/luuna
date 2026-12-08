//! The host diagnostic shared by `luuna-runtime doctor` and `GET /api/v1/doctor`
//! (ADR 0018; ADR 0027 point 4 makes it the clients' "settings" surface): Git,
//! Python, Node, the Pi launcher, the data directory and database, token and
//! credential presence (names only, never values), the service port, the pinned
//! native component backend and optional JavaScript recipe runtime. The report is the same
//! JSON in both places; the route builds it from the running runtime's own
//! configuration, the command from the environment it was started in. The
//! route also names its data folder (ADR 0089).
//!
//! Every probe that runs a program is bounded: a program that does not answer
//! within [`PROBE_DEADLINE`] is killed and reported as a failure, so a hung
//! `git --version` cannot stall the request, and the route runs the whole
//! report on a blocking thread under [`ROUTE_DEADLINE`].
use crate::{ApiError, AppState};
use axum::{extract::State, Json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

/// How long one external program may take to answer `--version`.
pub const PROBE_DEADLINE: Duration = Duration::from_secs(10);
/// How long the route waits for the complete report.
pub const ROUTE_DEADLINE: Duration = Duration::from_secs(30);

/// One diagnosed item. `status` is `ok`, `missing` or `warning`; a missing
/// required item fails the report.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DoctorItem {
    pub name: &'static str,
    pub required: bool,
    pub status: &'static str,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub items: Vec<DoctorItem>,
    /// The running runtime's data folder. Only the route sets it, so a client
    /// can tell whether the runtime that answers uses the folder its saved
    /// settings name (ADR 0089); the command's report leaves it out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<String>,
}

impl DoctorReport {
    /// The table `luuna-runtime doctor` prints (the terminal client prints
    /// the same one): one line per item, then the verdict.
    pub fn table(&self) -> String {
        let mut lines: Vec<String> = self
            .items
            .iter()
            .map(|item| {
                format!(
                    "{:<8} {:<20} {}{}",
                    item.status,
                    item.name,
                    item.detail,
                    if item.required { " (required)" } else { "" }
                )
            })
            .collect();
        lines.push(format!("doctor: {}", if self.ok { "ok" } else { "FAILED" }));
        lines.join("\n")
    }
}

type Probe<T> = Box<dyn Fn() -> T + Send + Sync>;

/// The probes a report is assembled from; tests inject them, the command and
/// the route run them against the host. `Ok` carries a one-line detail.
pub struct DoctorProbes {
    pub git: Probe<Result<String, String>>,
    pub python: Probe<Result<String, String>>,
    pub node: Probe<Result<String, String>>,
    pub pi: Probe<Result<String, String>>,
    pub data_dir: Probe<Result<String, String>>,
    /// `Ok(None)` when no database exists yet (the runtime creates it).
    pub database: Probe<Result<Option<String>, String>>,
    pub api_token_configured: bool,
    pub github_token_configured: bool,
    /// Provider credential variable names that carry a value (never the values).
    pub provider_keys: Vec<String>,
    /// Provider credential variable names that are set but empty: present in
    /// the environment, yet no model run can use them.
    pub empty_provider_keys: Vec<String>,
    /// App-profile readiness in this runtime's data directory (advisory only).
    pub app_agent_host: Probe<Result<String, String>>,
    pub port: Probe<PortStatus>,
    /// Whether agents run in the OS sandbox here (ADR 0072).
    pub agent_sandbox: Probe<Result<String, String>>,
    /// The compiled-in Atlas, Beacon and Missions libraries.
    pub components: Probe<Result<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortStatus {
    Free(u16),
    /// A Luuna runtime already answers `/health` there.
    LuunaRunning(u16),
    /// Something else holds the port, or it could not be probed.
    Busy(u16, String),
    /// The reporting runtime itself is the one listening there (the route).
    Listening(u16),
    /// The reporting runtime answers without a recorded listening address
    /// (an in-process router, as the tests use).
    Unrecorded,
}

/// Says how to recover from a Pi problem, which a bare version mismatch does not.
fn pi_remedy(detail: String) -> String {
    format!(
        "{detail}. Run `lu init`: it installs the latest Pi release (at least {}) in Luuna's private \
         tools folder and leaves any Pi you installed yourself untouched. If LUUNA_PI_COMMAND or a saved Pi \
         command selects this Pi, correct or remove it first, because init keeps an explicit \
         choice",
        luuna_engine_pi::PI_MIN_VERSION
    )
}

fn item(name: &'static str, required: bool, outcome: Result<String, String>) -> DoctorItem {
    match outcome {
        Ok(detail) => DoctorItem {
            name,
            required,
            status: "ok",
            detail,
        },
        Err(detail) => DoctorItem {
            name,
            required,
            status: if required { "missing" } else { "warning" },
            detail,
        },
    }
}

fn presence(name: &'static str, configured: bool, present: &str, absent: &str) -> DoctorItem {
    DoctorItem {
        name,
        required: false,
        status: if configured { "ok" } else { "warning" },
        detail: if configured { present } else { absent }.into(),
    }
}

/// Assemble the report from probe results. Git, Pi and a writable data
/// directory are required; an existing database that is damaged or too new
/// also fails the report, because the service would refuse to start on it.
/// Everything else is advisory.
pub fn doctor_report(probes: &DoctorProbes) -> DoctorReport {
    let database = match (probes.database)() {
        Ok(Some(detail)) => item("database", false, Ok(detail)),
        Ok(None) => item(
            "database",
            false,
            Ok("not created yet; the runtime creates it at first start".into()),
        ),
        Err(detail) => DoctorItem {
            name: "database",
            required: false,
            status: "missing",
            detail,
        },
    };
    let port = match (probes.port)() {
        PortStatus::Free(port) => item("port", false, Ok(format!("127.0.0.1:{port} is free"))),
        PortStatus::LuunaRunning(port) => item(
            "port",
            false,
            Ok(format!(
                "a Luuna runtime already answers http://127.0.0.1:{port}/health"
            )),
        ),
        PortStatus::Busy(port, detail) => item(
            "port",
            false,
            Err(format!(
                "127.0.0.1:{port} is in use and does not answer as Luuna ({detail}); set LUUNA_PORT"
            )),
        ),
        PortStatus::Listening(port) => item(
            "port",
            false,
            Ok(format!(
                "this runtime is the one listening on http://127.0.0.1:{port}"
            )),
        ),
        PortStatus::Unrecorded => item(
            "port",
            false,
            Ok("this runtime is answering; it recorded no listening address".into()),
        ),
    };
    let empty = if probes.empty_provider_keys.is_empty() {
        String::new()
    } else {
        format!(
            "set but empty: {} (an empty variable configures nothing)",
            probes.empty_provider_keys.join(", ")
        )
    };
    let providers = if probes.provider_keys.is_empty() {
        Err(if empty.is_empty() {
            "no provider credential variable is set (model runs fail until one is)".to_owned()
        } else {
            format!(
                "{empty}; no provider credential carries a value (model runs fail until one does)"
            )
        })
    } else {
        Ok(format!(
            "configured: {} (values not shown){}",
            probes.provider_keys.join(", "),
            if empty.is_empty() {
                String::new()
            } else {
                format!("; {empty}")
            }
        ))
    };
    let items = vec![
        item("git", true, (probes.git)()),
        item("python", false, (probes.python)()),
        item("node", false, (probes.node)()),
        item("pi", true, (probes.pi)().map_err(pi_remedy)),
        item("data_dir", true, (probes.data_dir)()),
        item("app-agent-host", false, (probes.app_agent_host)()),
        database,
        presence(
            "api_token",
            probes.api_token_configured,
            "LUUNA_API_TOKEN is configured (value not shown)",
            "LUUNA_API_TOKEN is not set; the service refuses to start without it",
        ),
        presence(
            "github_token",
            probes.github_token_configured,
            "LUUNA_GITHUB_TOKEN is configured (value not shown)",
            "LUUNA_GITHUB_TOKEN is not set; publication to GitHub is unavailable",
        ),
        item("provider_credentials", false, providers),
        port,
        item("agent_sandbox", false, (probes.agent_sandbox)()),
        item("components", false, (probes.components)()),
    ];
    let ok = items.iter().all(|item| item.status != "missing");
    DoctorReport {
        ok,
        items,
        data_dir: None,
    }
}

/// Provider credential variable names by presence: those with a value and
/// those that are set but empty. Values are never read into the report.
pub struct ProviderKeys {
    pub configured: Vec<String>,
    pub empty: Vec<String>,
}

/// `luuna_engine_pi::configured_provider_keys` counts a variable that is set
/// but empty; the report separates the two, because an empty variable
/// configures nothing.
pub fn provider_keys() -> ProviderKeys {
    let mut keys = ProviderKeys {
        configured: Vec::new(),
        empty: Vec::new(),
    };
    for name in luuna_engine_pi::configured_provider_keys() {
        let has_value = [format!("LUUNA_PI_{name}"), name.to_owned()]
            .iter()
            .any(|variable| std::env::var_os(variable).is_some_and(|value| !value.is_empty()));
        if has_value {
            keys.configured.push(name.to_owned());
        } else {
            keys.empty.push(name.to_owned());
        }
    }
    if luuna_engine_pi::openai_oauth_configured() {
        keys.configured
            .push("OpenAI OAuth (LUUNA_PI_AUTH_FILE)".to_owned());
    }
    keys
}

/// Run `program argument` and return its first non-empty output line. The
/// child is killed and reported as a failure when it exceeds
/// [`PROBE_DEADLINE`], so a hung program cannot stall the report.
pub fn version_of(program: &str, argument: &str) -> Result<String, String> {
    version_of_within(program, argument, PROBE_DEADLINE)
}

fn version_of_within(program: &str, argument: &str, deadline: Duration) -> Result<String, String> {
    let mut child = std::process::Command::new(program)
        .arg(argument)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| format!("{program} not found on PATH ({error})"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{program} {argument} did not answer within {:?} and was stopped",
                    deadline
                ));
            }
            Err(error) => {
                let _ = child.kill();
                return Err(format!(
                    "{program} {argument} could not be awaited ({error})"
                ));
            }
        }
    }
    // A version banner is far smaller than the pipe buffer, so the child
    // never blocked on it before exiting; this only collects what it wrote.
    let output = child
        .wait_with_output()
        .map_err(|error| format!("{program} {argument} output could not be read ({error})"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let line = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_owned();
    if !output.status.success() {
        return Err(format!(
            "{program} {argument} exited with {}",
            output.status
        ));
    }
    Ok(line)
}

/// How the Pi launcher reaches a model provider (ADR 0089): through the OpenAI
/// OAuth launcher when its arguments name an auth file (ADR 0049), otherwise
/// with provider API keys. `auth_file_set` says whether `LUUNA_PI_AUTH_FILE`
/// is set, which only the OAuth launcher uses.
pub fn pi_mode(launcher_args: &[String], auth_file_set: bool) -> &'static str {
    if launcher_args.iter().any(|arg| arg == "--luuna-auth-file") {
        "OpenAI OAuth through the OAuth launcher"
    } else if auth_file_set {
        "provider API keys; LUUNA_PI_AUTH_FILE is set but this launcher does not use it"
    } else {
        "provider API keys"
    }
}

/// The Pi launcher the service would start, resolved and version-probed in a
/// private temporary directory (no model call, no user Pi configuration).
/// The engine bounds the probe itself (15 seconds). The detail names the
/// launch mode in effect, whether the probe passed or not.
pub fn probe_pi(program: &Path, launcher_args: &[String]) -> Result<String, String> {
    let auth_file_set = std::env::var_os(luuna_engine_pi::OAUTH_AUTH_FILE_VARIABLE)
        .is_some_and(|value| !value.is_empty());
    let mode = pi_mode(launcher_args, auth_file_set);
    probe_pi_version(program, launcher_args)
        .map(|detail| format!("{detail}; mode: {mode}"))
        .map_err(|detail| format!("{detail}; mode: {mode}"))
}

fn probe_pi_version(program: &Path, launcher_args: &[String]) -> Result<String, String> {
    let (resolved, args) = luuna_engine_pi::resolve_launcher(program, launcher_args)
        .map_err(|error| error.to_string())?;
    let scratch = std::env::temp_dir().join(format!("luuna-doctor-{}", uuid::Uuid::new_v4()));
    let config = luuna_engine_pi::PiConfig {
        sandbox: None,
        program: program.to_path_buf(),
        launcher_args: launcher_args.to_vec(),
        cwd: scratch.join("cwd"),
        config_dir: scratch.join("config"),
        provider: None,
        model: None,
        profile: luuna_engine_pi::SessionProfile::ToolFree,
    };
    // The caller may be inside a Tokio runtime (the command's `main`, or a
    // blocking thread of the service); the probe gets its own on a plain thread.
    let probe = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())
            .and_then(|runtime| {
                runtime
                    .block_on(luuna_engine_pi::verify_version(&config))
                    .map_err(|error| error.to_string())
            })
    })
    .join()
    .map_err(|_| "the Pi probe panicked".to_owned());
    let _ = std::fs::remove_dir_all(&scratch);
    let version = probe??;
    Ok(format!(
        "pi {} at {}{}",
        version,
        resolved.display(),
        if args.is_empty() {
            String::new()
        } else {
            format!(" {}", args.join(" "))
        }
    ))
}

fn probe_data_dir(data_dir: &Path) -> Result<String, String> {
    if !data_dir.is_dir() {
        return Err(format!(
            "{} does not exist; the runtime creates it at first start if its parent is writable",
            data_dir.display()
        ));
    }
    let probe = data_dir.join(format!(".doctor-{}", uuid::Uuid::new_v4()));
    std::fs::write(&probe, b"doctor")
        .map_err(|error| format!("{} is not writable: {error}", data_dir.display()))?;
    let _ = std::fs::remove_file(&probe);
    Ok(format!("{} exists and is writable", data_dir.display()))
}

fn probe_database(path: &Path) -> Result<Option<String>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let status = luuna_storage::inspect_database(path).map_err(|error| error.to_string())?;
    status.require_usable().map_err(|error| error.to_string())?;
    Ok(Some(format!(
        "{} schema version {} (this build supports up to {}), integrity ok",
        status.path.display(),
        status.schema_version,
        status.supported_version
    )))
}

/// Bind the port; when it is taken, ask whoever holds it for `/health` with a
/// plain HTTP/1.0 request under a short deadline.
pub fn probe_port(port: u16) -> PortStatus {
    use std::io::{Read, Write};
    let address = std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port);
    if std::net::TcpListener::bind(address).is_ok() {
        return PortStatus::Free(port);
    }
    let answer = (|| -> Result<String, String> {
        let deadline = Duration::from_secs(2);
        let mut stream = std::net::TcpStream::connect_timeout(&address.into(), deadline)
            .map_err(|error| error.to_string())?;
        let _ = stream.set_read_timeout(Some(deadline));
        let _ = stream.set_write_timeout(Some(deadline));
        stream
            .write_all(b"GET /health HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n")
            .map_err(|error| error.to_string())?;
        let mut buffer = Vec::new();
        let _ = stream.take(64 * 1024).read_to_end(&mut buffer);
        Ok(String::from_utf8_lossy(&buffer).into_owned())
    })();
    match answer {
        Ok(text) if text.starts_with("HTTP/1.") && text.contains("\"pi_version\"") => {
            PortStatus::LuunaRunning(port)
        }
        Ok(text) => PortStatus::Busy(
            port,
            text.lines()
                .next()
                .filter(|line| !line.is_empty())
                .unwrap_or("no HTTP answer")
                .chars()
                .take(80)
                .collect(),
        ),
        Err(detail) => PortStatus::Busy(port, detail),
    }
}

/// How the `port` item is established.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Port {
    /// The command: bind the configured port, or ask whoever holds it.
    Probe(u16),
    /// The route: this runtime is the one listening there.
    Listening(u16),
    /// The route without a recorded listening address (an in-process router).
    Unrecorded,
}

/// What the host probes are built from: the command passes what it read from
/// the environment, the route what the running runtime was started with.
pub struct Host {
    pub data_dir: PathBuf,
    pub git_program: PathBuf,
    pub pi_program: PathBuf,
    pub pi_launcher_args: Vec<String>,
    pub port: Port,
    /// The native components the running runtime discovered at start; `None`
    /// discovers now.
    pub components: Option<Arc<luuna_components::Components>>,
    pub api_token_configured: bool,
    pub github_token_configured: bool,
}

/// Inspect only successfully loaded profiles; invalid files are not permissions.
/// The route uses the runtime environment, not credentials subsequently saved by a CLI.
fn app_agent_host_detail(data_dir: &Path, anthropic_present: bool) -> Result<String, String> {
    let paths = luuna_agent::paths::AgentPaths::new(data_dir);
    let listed = luuna_agent::profile::list(&paths.profiles)
        .map_err(|_| "could not inspect app agent profiles".to_owned())?;
    let affected: Vec<String> = listed
        .into_iter()
        .filter_map(|(name, loaded)| {
            loaded
                .ok()
                .filter(|profile| profile.providers.iter().any(|p| p == "anthropic"))
                .map(|_| name)
        })
        .collect();
    if affected.is_empty() {
        Ok("no loaded profiles allow Anthropic".into())
    } else if anthropic_present {
        Ok(format!(
            "Anthropic key present in runtime environment; profiles: {} (value not shown)",
            affected.join(", ")
        ))
    } else {
        Err(format!("profiles {} allow Anthropic but this runtime has no usable Anthropic key; run `lu auth set ANTHROPIC_API_KEY` and restart the runtime", affected.join(", ")))
    }
}

/// The probes of a real host. Only presence is read from credentials.
pub fn host_probes(host: Host) -> DoctorProbes {
    let Host {
        data_dir,
        git_program,
        pi_program,
        pi_launcher_args,
        port,
        components,
        api_token_configured,
        github_token_configured,
    } = host;
    let database_path = data_dir.join("luuna.sqlite3");
    let python = if cfg!(windows) { "python" } else { "python3" };
    let components = match components {
        Some(components) => Ok(components),
        None => luuna_components::Components::discover()
            .map(Arc::new)
            .map_err(|error| error.to_string()),
    };
    let keys = provider_keys();
    let agent_data_dir = data_dir.clone();
    let anthropic_present = luuna_agent::engine::MessagesEngine::key_from_env().is_some();
    DoctorProbes {
        app_agent_host: Box::new(move || app_agent_host_detail(&agent_data_dir, anthropic_present)),
        git: Box::new(move || version_of(&git_program.to_string_lossy(), "--version")),
        python: Box::new(move || version_of(python, "--version")),
        node: Box::new(|| version_of("node", "--version")),
        pi: Box::new(move || probe_pi(&pi_program, &pi_launcher_args)),
        data_dir: Box::new(move || probe_data_dir(&data_dir)),
        database: Box::new(move || probe_database(&database_path)),
        api_token_configured,
        github_token_configured,
        provider_keys: keys.configured,
        empty_provider_keys: keys.empty,
        port: Box::new(move || match port {
            Port::Probe(port) => probe_port(port),
            Port::Listening(port) => PortStatus::Listening(port),
            Port::Unrecorded => PortStatus::Unrecorded,
        }),
        agent_sandbox: Box::new(crate::agent_sandbox::doctor_detail),
        components: Box::new(move || {
            components
                .as_ref()
                .map(|components| components.describe())
                .map_err(|error| format!("native components unavailable: {error}"))
        }),
    }
}

/// `GET /api/v1/doctor`: the report for the running runtime, from its own
/// configuration (ADR 0027 point 4: the clients' settings surface). Values
/// of the token and credentials never appear; the probes run on a blocking
/// thread and the request fails with 503 at [`ROUTE_DEADLINE`].
pub async fn doctor(State(state): State<AppState>) -> Result<Json<DoctorReport>, ApiError> {
    let config = state.config.clone();
    let data_dir = config.data_dir.to_string_lossy().into_owned();
    let host = Host {
        data_dir: config.data_dir.clone(),
        git_program: config.git_program.clone(),
        pi_program: config.pi_program.clone(),
        pi_launcher_args: config.pi_launcher_args.clone(),
        port: match state.listen_port {
            Some(port) => Port::Listening(port),
            None => Port::Unrecorded,
        },
        components: state.components.clone(),
        api_token_configured: !config.token.is_empty(),
        github_token_configured: state.publication.github_token_configured(),
    };
    let probing = tokio::task::spawn_blocking(move || doctor_report(&host_probes(host)));
    match tokio::time::timeout(ROUTE_DEADLINE, probing).await {
        Ok(Ok(mut report)) => {
            report.data_dir = Some(data_dir);
            Ok(Json(report))
        }
        Ok(Err(_)) => Err(ApiError(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "the doctor probes panicked".into(),
        )),
        Err(_) => Err(ApiError(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "the doctor probes did not finish within {}s; run luuna-runtime doctor on the host to see which program hangs",
                ROUTE_DEADLINE.as_secs()
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_agent_readiness_is_provider_specific_and_advisory() {
        let root =
            std::env::temp_dir().join(format!("luuna-agent-doctor-{}", uuid::Uuid::new_v4()));
        let paths = luuna_agent::paths::AgentPaths::new(&root);
        std::fs::create_dir_all(&paths.profiles).unwrap();
        std::fs::write(
            paths.profiles.join("daily-workspace.toml"),
            luuna_agent::profile::DAILY_WORKSPACE,
        )
        .unwrap();
        std::fs::write(paths.profiles.join("broken.toml"), "broken").unwrap();
        let detail = app_agent_host_detail(&root, false).unwrap_err();
        assert_eq!(detail, "profiles daily-workspace allow Anthropic but this runtime has no usable Anthropic key; run `lu auth set ANTHROPIC_API_KEY` and restart the runtime");
        assert!(!detail.contains("broken"));
        assert!(app_agent_host_detail(&root, true).is_ok());
        let mut probes = probes(Ok("pi".into()), Ok("data".into()));
        // This fixture already has an OpenRouter credential; it cannot satisfy Anthropic.
        probes.app_agent_host = Box::new(move || Err(detail.clone()));
        let report = doctor_report(&probes);
        assert!(report.ok);
        let agent = report
            .items
            .iter()
            .find(|item| item.name == "app-agent-host")
            .unwrap();
        assert_eq!(agent.status, "warning");
        assert!(!agent.required);
        let diagnostic = DoctorReport {
            ok: true,
            items: vec![agent.clone()],
            data_dir: None,
        };
        assert_eq!(
            diagnostic.table(),
            "warning  app-agent-host       profiles daily-workspace allow Anthropic but this runtime has no usable Anthropic key; run `lu auth set ANTHROPIC_API_KEY` and restart the runtime\ndoctor: ok"
        );
        let only_openrouter = luuna_agent::profile::DAILY_WORKSPACE.replace(
            "providers = [\"anthropic\", \"openrouter\"]",
            "providers = [\"openrouter\"]",
        );
        std::fs::write(paths.profiles.join("daily-workspace.toml"), only_openrouter).unwrap();
        assert_eq!(
            app_agent_host_detail(&root, false).unwrap(),
            "no loaded profiles allow Anthropic"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn probes(pi: Result<String, String>, data_dir: Result<String, String>) -> DoctorProbes {
        DoctorProbes {
            git: Box::new(|| Ok("git version 2.55.0".into())),
            python: Box::new(|| Err("python not found".into())),
            node: Box::new(|| Ok("v26.0.0".into())),
            pi: Box::new(move || pi.clone()),
            data_dir: Box::new(move || data_dir.clone()),
            database: Box::new(|| Ok(None)),
            api_token_configured: true,
            github_token_configured: false,
            provider_keys: vec!["OPENROUTER_API_KEY".into()],
            empty_provider_keys: vec![],
            app_agent_host: Box::new(|| Ok("no loaded profiles allow Anthropic".into())),
            port: Box::new(|| PortStatus::LuunaRunning(4242)),
            agent_sandbox: Box::new(|| Ok("agents run in the OS sandbox (bubblewrap)".into())),
            components: Box::new(|| Err("native components unavailable".into())),
        }
    }

    #[test]
    fn doctor_report_fails_only_on_missing_required_items() {
        let report = doctor_report(&probes(
            Ok("pi 1.3.0 at C:/pi".into()),
            Ok("C:/data exists and is writable".into()),
        ));
        assert!(report.ok, "{report:?}");
        let by_name = |name: &str| report.items.iter().find(|i| i.name == name).unwrap();
        assert_eq!(by_name("python").status, "warning");
        assert_eq!(by_name("github_token").status, "warning");
        assert!(by_name("github_token").detail.contains("not set"));
        assert_eq!(by_name("provider_credentials").status, "ok");
        assert!(by_name("provider_credentials")
            .detail
            .contains("OPENROUTER_API_KEY"));
        assert!(by_name("port").detail.contains("already answers"));
        assert_eq!(by_name("components").status, "warning");
        assert!(report.items.iter().all(|item| item.name != "bun"));
        assert_eq!(
            by_name("database").detail,
            "not created yet; the runtime creates it at first start"
        );
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["ok"], true);
        assert_eq!(json["items"][0]["name"], "git");

        let failed = doctor_report(&probes(
            Err("unsupported Pi version".into()),
            Ok("ok".into()),
        ));
        assert!(!failed.ok);
        assert_eq!(
            failed.items.iter().find(|i| i.name == "pi").unwrap().status,
            "missing"
        );
        let pi = failed.items.iter().find(|i| i.name == "pi").unwrap();
        assert!(pi
            .detail
            .starts_with("unsupported Pi version. Run `lu init`"));
        assert!(pi.detail.contains(luuna_engine_pi::PI_MIN_VERSION));
        let unwritable = doctor_report(&probes(Ok("pi".into()), Err("read-only".into())));
        assert!(!unwritable.ok);
    }

    #[test]
    fn doctor_reports_the_native_components_last_and_no_bun() {
        let mut probes = probes(Ok("pi".into()), Ok("ok".into()));
        probes.components = Box::new(|| Ok("native Atlas, Beacon and Missions libraries".into()));
        let report = doctor_report(&probes);
        assert!(report.ok);
        let last = report.items.last().unwrap();
        assert_eq!((last.name, last.status), ("components", "ok"));
        assert!(last.detail.contains("native"));
    }

    #[test]
    fn a_damaged_existing_database_fails_the_report() {
        let mut probes = probes(Ok("pi".into()), Ok("ok".into()));
        probes.database = Box::new(|| Err("database failed its integrity check".into()));
        let report = doctor_report(&probes);
        assert!(!report.ok);
        let database = report.items.iter().find(|i| i.name == "database").unwrap();
        assert_eq!(database.status, "missing");
        assert!(!database.required);
    }

    #[test]
    fn an_empty_provider_variable_is_reported_as_set_but_empty_not_configured() {
        let mut probes = probes(Ok("pi".into()), Ok("ok".into()));
        probes.empty_provider_keys = vec!["ANTHROPIC_API_KEY".into()];
        let report = doctor_report(&probes);
        let providers = |report: &DoctorReport| {
            report
                .items
                .iter()
                .find(|i| i.name == "provider_credentials")
                .unwrap()
                .clone()
        };
        let both = providers(&report);
        assert_eq!(both.status, "ok");
        assert_eq!(
            both.detail,
            "configured: OPENROUTER_API_KEY (values not shown); set but empty: ANTHROPIC_API_KEY (an empty variable configures nothing)"
        );
        probes.provider_keys = vec![];
        let only_empty = providers(&doctor_report(&probes));
        assert_eq!(only_empty.status, "warning");
        assert!(only_empty
            .detail
            .starts_with("set but empty: ANTHROPIC_API_KEY"));
        assert!(only_empty
            .detail
            .contains("no provider credential carries a value"));
    }

    #[test]
    fn the_runtime_reports_its_own_port_and_the_table_matches_the_command() {
        let mut probes = probes(Ok("pi".into()), Ok("ok".into()));
        probes.port = Box::new(|| PortStatus::Listening(4242));
        let report = doctor_report(&probes);
        let port = report.items.iter().find(|i| i.name == "port").unwrap();
        assert_eq!(
            port.detail,
            "this runtime is the one listening on http://127.0.0.1:4242"
        );
        let table = report.table();
        assert!(table.starts_with("ok       git                  git version 2.55.0 (required)\n"));
        assert!(table.ends_with("\ndoctor: ok"));
        assert_eq!(table.lines().count(), report.items.len() + 1);
    }

    #[test]
    fn a_program_answers_with_its_first_line_or_is_named_as_missing() {
        let answered = version_of("git", "--version").unwrap();
        assert!(answered.starts_with("git version"), "{answered}");
        let missing = version_of("luuna-no-such-program-for-doctor", "--version").unwrap_err();
        assert!(missing.contains("not found on PATH"), "{missing}");
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_program_is_stopped_at_the_probe_deadline() {
        let started = Instant::now();
        let hung = version_of_within("sleep", "30", Duration::from_millis(200)).unwrap_err();
        assert!(hung.contains("did not answer within"), "{hung}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn the_pi_item_names_the_launch_mode() {
        let oauth: Vec<String> = [
            "/luuna-synthetic/tools/pi-oauth/oauth-launch.mjs",
            "--luuna-auth-file",
            "/luuna-synthetic/auth.json",
            "--luuna-pi-root",
            "/luuna-synthetic/tools/pi/node_modules/@earendil-works/pi-coding-agent",
        ]
        .map(String::from)
        .to_vec();
        let plain = vec![
            "/luuna-synthetic/tools/pi/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js"
                .to_owned(),
        ];
        assert_eq!(
            pi_mode(&oauth, true),
            "OpenAI OAuth through the OAuth launcher"
        );
        assert_eq!(
            pi_mode(&oauth, false),
            "OpenAI OAuth through the OAuth launcher"
        );
        assert_eq!(pi_mode(&plain, false), "provider API keys");
        assert_eq!(
            pi_mode(&plain, true),
            "provider API keys; LUUNA_PI_AUTH_FILE is set but this launcher does not use it"
        );
        // A failed probe names the mode as well, and the remedy follows it.
        let failed = probe_pi(Path::new("luuna-no-such-pi-for-doctor"), &oauth).unwrap_err();
        assert!(
            failed.ends_with("; mode: OpenAI OAuth through the OAuth launcher"),
            "{failed}"
        );
        let report = doctor_report(&probes(Err(failed), Ok("ok".into())));
        let pi = report.items.iter().find(|i| i.name == "pi").unwrap();
        assert_eq!(pi.status, "missing");
        assert!(
            pi.detail
                .contains("; mode: OpenAI OAuth through the OAuth launcher. Run `lu init`"),
            "{}",
            pi.detail
        );
    }

    #[test]
    fn the_report_carries_a_data_folder_only_when_set() {
        let mut report = doctor_report(&probes(Ok("pi".into()), Ok("ok".into())));
        assert_eq!(report.data_dir, None);
        let json = serde_json::to_value(&report).unwrap();
        assert!(json.get("data_dir").is_none(), "{json}");
        report.data_dir = Some("/luuna-synthetic/data".into());
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["data_dir"], "/luuna-synthetic/data");
        // The command's table is unchanged by it.
        assert!(!report.table().contains("/luuna-synthetic/data"));
    }

    #[tokio::test]
    async fn the_route_reports_its_own_data_folder() {
        let root =
            std::env::temp_dir().join(format!("luuna-doctor-route-{}", uuid::Uuid::new_v4()));
        let state = AppState::open(crate::RuntimeConfig {
            data_dir: root.clone(),
            pi_program: "luuna-no-such-pi-for-doctor".into(),
            pi_launcher_args: vec![],
            git_program: "git".into(),
            provider: None,
            model: None,
            token: "synthetic-doctor-route-token-with-at-least-32-bytes".into(),
            max_run_seconds: 10,
        })
        .unwrap();
        let Json(report) = doctor(State(state.clone())).await.unwrap();
        assert_eq!(
            report.data_dir.as_deref(),
            Some(root.to_string_lossy().as_ref())
        );
        let pi = report.items.iter().find(|i| i.name == "pi").unwrap();
        assert!(
            pi.detail.contains("; mode: provider API keys"),
            "{}",
            pi.detail
        );
        state.cancel_active();
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }
}
