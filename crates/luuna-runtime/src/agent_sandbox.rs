//! Every agent session runs inside the operating-system sandbox by default
//! (ADR 0072). A session sees its worktree and its private session folder
//! read-write, the system, its toolchain and any dependency worktrees
//! read-only, and nothing else of the host: not the developer's home, other
//! checkouts, SSH keys or the runtime's data. The only way out is a trusted
//! `.luuna/config.toml` (ADR 0071); where the host cannot sandbox, the session
//! still runs and every client is told why, never silently.
use crate::{repo_config, AppState};
use luuna_engine_pi::AgentSandbox;
use luuna_sandbox::{host_backend, launch, Backend, Network};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Whether this host's backend can start a process, probed once per runtime.
pub fn host_status() -> &'static Result<Backend, String> {
    static STATUS: OnceLock<Result<Backend, String>> = OnceLock::new();
    STATUS.get_or_init(|| {
        let backend = host_backend();
        launch::probe(backend).map(|()| backend)
    })
}

/// The doctor line: the backend that sandboxes agents, or why none can.
pub fn doctor_detail() -> Result<String, String> {
    match host_status() {
        Ok(backend) => Ok(format!(
            "agents run in the OS sandbox ({})",
            backend_name(*backend)
        )),
        Err(reason) => Err(format!("agents run WITHOUT the OS sandbox: {reason}")),
    }
}

fn backend_name(backend: Backend) -> &'static str {
    match backend {
        Backend::Bwrap => "bubblewrap",
        Backend::Seatbelt => "Seatbelt",
        Backend::AppContainer => "AppContainer",
        Backend::Unavailable => "none",
    }
}

/// The real spelling of an agent-facing folder, created if missing: every
/// path an agent is given (its working folder, configuration folder, scope
/// roots, extensions) uses it, so a link in the data folder never leaves the
/// agent a path the sandbox does not bind. Falls back to `path` as given.
pub fn real_path(path: &Path) -> PathBuf {
    canonical(path).unwrap_or_else(|_| path.to_path_buf())
}

/// [`real_path`] for a folder the session owns, creating it first.
pub fn real_dir(path: &Path) -> PathBuf {
    let _ = std::fs::create_dir_all(path);
    real_path(path)
}

fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(|p| PathBuf::from(luuna_sandbox::display(&p)))
}

/// The sandbox for one agent session of `project_id`, and what to record
/// about it: `status` is `on`, `off` (a trusted repository file turned it
/// off) or `unavailable`, with a `warning` whenever the session runs without
/// it. `read_only` are other worktrees the session may read.
pub fn for_session(
    state: &AppState,
    project_id: &str,
    worktree: &Path,
    session_dir: &Path,
    read_only: &[PathBuf],
) -> (Option<AgentSandbox>, Value) {
    if !state.agent_sandbox_enabled() {
        return (
            None,
            json!({
                "status": "off",
                "reason": "this runtime was started without agent sandboxing",
                "warning": "This agent runs without the OS sandbox because this runtime was started without it.",
            }),
        );
    }
    let reads = repo_config::read_all(state, project_id).unwrap_or_default();
    let effective = repo_config::effective(&reads);
    if effective.agents_sandbox == repo_config::Switch::Off {
        return (
            None,
            json!({
                "status": "off",
                "reason": "turned off by trusted .luuna/config.toml",
                "warning": "This agent runs without the OS sandbox because every repository's trusted .luuna/config.toml turns it off.",
            }),
        );
    }
    let unavailable = |reason: String| {
        (
            None,
            json!({
                "status": "unavailable",
                "reason": reason,
                "warning": format!("This agent runs WITHOUT the OS sandbox: {reason}."),
            }),
        )
    };
    let backend = match host_status() {
        Ok(backend) => *backend,
        Err(reason) => return unavailable(reason.clone()),
    };
    let (worktree, session_dir) = match (canonical(worktree), {
        let _ = std::fs::create_dir_all(session_dir);
        canonical(session_dir)
    }) {
        (Ok(worktree), Ok(session_dir)) => (worktree, session_dir),
        _ => return unavailable("the worktree or session folder cannot be resolved".into()),
    };
    // The plan's private home stays inside this session's own folder.
    let sandbox_dir = session_dir.join("sandbox");
    let repositories = vec![
        ("worktree".to_owned(), worktree.clone()),
        ("agent-session".to_owned(), session_dir),
    ];
    // Agents reach their model over the network, so it stays open for them;
    // `network = "none"` applies to `lu sbx` shells (ADR 0071, 0072).
    let mut plan = luuna_sandbox::plan(
        project_id,
        &repositories,
        &sandbox_dir,
        Network::Open,
        backend,
    );
    plan.workdir = luuna_sandbox::display(&worktree);
    if let Err(error) = plan.validate() {
        return unavailable(error.to_string());
    }
    let extra_read = read_only
        .iter()
        .filter_map(|path| canonical(path).ok())
        .filter(|path| *path != worktree)
        .collect();
    (
        Some(AgentSandbox { plan, extra_read }),
        json!({"status": "on", "backend": backend_name(backend)}),
    )
}
