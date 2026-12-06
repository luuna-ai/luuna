//! The app agent host (ADR 0102) beside the HTTP API: a separate listener on a Unix socket at
//! `<LUUNA_DATA_DIR>/agent/agent.sock`, implemented in `luuna-agent`.
//!
//! The two listeners never share credentials: the HTTP API accepts only the service token
//! (`LUUNA_API_TOKEN`), and the socket refuses it and accepts only app tokens minted by
//! `lu agent token <profile>`. No agent route is added to the HTTP router, so the socket's
//! messages are not capability-catalog actions.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How long one non-streaming model request may take. A long answer at a high output limit can
/// take many minutes; a timeout is final (never retried, so it is never billed twice), so the
/// limit is generous.
const MODEL_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Opens the journal, binds the socket and serves it on the current Tokio runtime. The provider
/// keys (Anthropic, OpenRouter) are read once from the runtime's environment, which the
/// credential chain (ADR 0070) fills when Luuna starts the runtime. Returns the socket path.
#[cfg(unix)]
pub fn start(data_dir: &Path, service_token: &str) -> Result<PathBuf, String> {
    use luuna_agent::engine::{AgentEngine, MessagesEngine, Provider, RetryPolicy};
    use luuna_agent::{host::Host, paths::AgentPaths, server};
    let paths = AgentPaths::new(data_dir);
    // One engine per provider (A13), each with its key from the credential chain. A missing key
    // fails only the turns that use that provider.
    let mut engines: Vec<Arc<dyn AgentEngine>> = Vec::new();
    for provider in Provider::ALL {
        let engine = MessagesEngine::for_provider(
            provider,
            provider.url(),
            MessagesEngine::provider_key_from_env(provider),
            RetryPolicy::default(),
            MODEL_TIMEOUT,
        )
        .map_err(|error| error.message)?;
        engines.push(Arc::new(engine));
    }
    let host = Host::with_engines(paths.clone(), engines, Some(service_token.to_owned()))
        .map_err(|error| error.message)?;
    if let Ok((running, parked)) = host.active_counts() {
        if running + parked > 0 {
            eprintln!(
                "luuna-agent: {running} running and {parked} parked turn(s) wait for their app to reconnect"
            );
        }
    }
    let listener = server::bind(&paths.socket)
        .map_err(|error| format!("cannot listen on {}: {error}", paths.socket.display()))?;
    tokio::spawn(server::serve(
        listener,
        host,
        Arc::new(server::SameUser::default()),
    ));
    Ok(paths.socket)
}

/// The socket is Unix only in Phase 1.
#[cfg(not(unix))]
pub fn start(_data_dir: &Path, _service_token: &str) -> Result<PathBuf, String> {
    Err("the app agent socket is not available on this platform yet".into())
}
