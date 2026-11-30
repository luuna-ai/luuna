//! A repository's committed Luuna settings, `.luuna/config.toml`, and the
//! developer's trust in them (ADR 0071).
//!
//! The file is shared through git, so anyone who can push to the repository
//! writes it. A setting that makes Luuna safer (keeping agents in the sandbox,
//! cutting their network) applies as soon as it is read. A setting that
//! loosens a protection applies only after this developer trusts that exact
//! file, by its SHA-256. Any edit needs trust again. The file holds names and
//! choices only, never secrets. Trust is kept per user in the data directory
//! (`projects/<id>/trust.json`), never in the repository.
use crate::{internal, ApiError, AppState};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use chrono::{SecondsFormat, Utc};
use luuna_domain::valid_project_id;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path as FsPath, PathBuf},
};

/// Where the settings live in a checkout.
pub const CONFIG_PATH: &str = ".luuna/config.toml";
/// Largest settings file read.
const MAX_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Switch {
    #[default]
    On,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Network {
    #[default]
    Open,
    None,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SandboxSettings {
    /// Whether agents and checks run inside the OS sandbox.
    #[serde(default)]
    pub agents: Switch,
    /// Whether sandboxed processes may reach the network.
    #[serde(default)]
    pub network: Network,
}

/// `.luuna/config.toml`, version 1.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RepoConfig {
    pub version: u32,
    #[serde(default)]
    pub sandbox: SandboxSettings,
}

/// One repository's file as read now.
#[derive(Debug, Clone)]
pub struct Read {
    pub repository: String,
    pub present: bool,
    pub hash: Option<String>,
    /// Why the file is ignored, when it is.
    pub problem: Option<String>,
    pub config: Option<RepoConfig>,
    pub trusted: bool,
}

/// What applies to the project's agents now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Effective {
    pub agents_sandbox: Switch,
    pub network: Network,
}

/// Parses a settings file; errors name the problem without echoing content.
pub fn parse(text: &str) -> Result<RepoConfig, String> {
    // The parser's own message can quote a value (an unknown variant, a
    // misplaced key), so only the line number is reported.
    let config: RepoConfig = toml::from_str(text).map_err(|error| {
        let line = error
            .span()
            .map(|span| format!(" at line {}", text[..span.start.min(text.len())].matches('\n').count() + 1))
            .unwrap_or_default();
        format!(
            "{CONFIG_PATH} is not valid{line}; it holds only `version = 1` and a [sandbox] table with agents = \"on\" or \"off\" and network = \"open\" or \"none\""
        )
    })?;
    if config.version != 1 {
        return Err(format!(
            "{CONFIG_PATH} has version {}; this Luuna reads version 1",
            config.version
        ));
    }
    Ok(config)
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Reads the settings of the checkout at `root`, refusing links and
/// oversized files. Returns (present, hash, problem, config).
fn read_checkout(root: &FsPath) -> (bool, Option<String>, Option<String>, Option<RepoConfig>) {
    let path = root.join(CONFIG_PATH);
    let folder = root.join(".luuna");
    let linked =
        |p: &FsPath| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(_) => return (false, None, None, None),
    };
    if linked(&folder) || metadata.file_type().is_symlink() || !metadata.is_file() {
        return (
            true,
            None,
            Some(format!("{CONFIG_PATH} must be a regular file, not a link")),
            None,
        );
    }
    if metadata.len() > MAX_BYTES {
        return (
            true,
            None,
            Some(format!("{CONFIG_PATH} is larger than 64 KiB")),
            None,
        );
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return (
            true,
            None,
            Some(format!("{CONFIG_PATH} cannot be read")),
            None,
        );
    };
    let hash = sha256(&bytes);
    let Ok(text) = String::from_utf8(bytes) else {
        return (
            true,
            Some(hash),
            Some(format!("{CONFIG_PATH} is not UTF-8")),
            None,
        );
    };
    match parse(&text) {
        Ok(config) => (true, Some(hash), None, Some(config)),
        Err(problem) => (true, Some(hash), Some(problem), None),
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct TrustFile {
    #[serde(default)]
    repositories: BTreeMap<String, TrustRecord>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct TrustRecord {
    hash: String,
    trusted_at: String,
}

fn trust_path(data_dir: &FsPath, id: &str) -> PathBuf {
    data_dir.join("projects").join(id).join("trust.json")
}

fn read_trust(data_dir: &FsPath, id: &str) -> TrustFile {
    std::fs::read(trust_path(data_dir, id))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_trust(data_dir: &FsPath, id: &str, trust: &TrustFile) -> std::io::Result<()> {
    let path = trust_path(data_dir, id);
    let parent = path.parent().expect("trust file has a folder");
    std::fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".trust-{}.tmp", std::process::id()));
    std::fs::write(&temp, serde_json::to_vec_pretty(trust)?)?;
    std::fs::rename(&temp, &path)
}

/// Every registered repository's settings, with trust.
pub fn read_all(state: &AppState, id: &str) -> Result<Vec<Read>, ApiError> {
    let repositories = state
        .store
        .lock()
        .map_err(internal)?
        .repositories(id)
        .map_err(internal)?;
    let trust = read_trust(&state.config.data_dir, id);
    Ok(repositories
        .into_iter()
        .map(|registration| {
            let (present, hash, problem, config) =
                read_checkout(&PathBuf::from(&registration.local_path));
            let trusted = hash.as_ref().is_some_and(|hash| {
                trust
                    .repositories
                    .get(&registration.repository_id)
                    .is_some_and(|record| &record.hash == hash)
            });
            Read {
                repository: registration.repository_id,
                present,
                hash,
                problem,
                config,
                trusted,
            }
        })
        .collect())
}

/// What applies: the sandbox stays on unless every repository with settings
/// asks for it off in a trusted file and at least one does; the network is
/// cut when any usable file asks, trusted or not.
pub fn effective(reads: &[Read]) -> Effective {
    let usable: Vec<&Read> = reads.iter().filter(|r| r.config.is_some()).collect();
    let off = |r: &&Read| {
        r.trusted
            && r.config
                .as_ref()
                .is_some_and(|c| c.sandbox.agents == Switch::Off)
    };
    let agents_sandbox = if !usable.is_empty() && usable.iter().all(off) {
        Switch::Off
    } else {
        Switch::On
    };
    let network = if usable.iter().any(|r| {
        r.config
            .as_ref()
            .is_some_and(|c| c.sandbox.network == Network::None)
    }) {
        Network::None
    } else {
        Network::Open
    };
    Effective {
        agents_sandbox,
        network,
    }
}

/// Settings that wait for trust before they apply.
fn waiting(read: &Read) -> Vec<&'static str> {
    match &read.config {
        Some(config) if !read.trusted && config.sandbox.agents == Switch::Off => {
            vec!["sandbox.agents = \"off\""]
        }
        _ => Vec::new(),
    }
}

fn describe(state: &AppState, id: &str) -> Result<Value, ApiError> {
    let reads = read_all(state, id)?;
    let effective = effective(&reads);
    Ok(json!({
        "project_id": id,
        "path": CONFIG_PATH,
        "repositories": reads.iter().map(|read| json!({
            "repository": read.repository,
            "present": read.present,
            "hash": read.hash,
            "problem": read.problem,
            "settings": read.config,
            "trusted": read.trusted,
            "waiting_for_trust": waiting(read),
        })).collect::<Vec<_>>(),
        "effective": effective,
    }))
}

fn project_not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "project not found".into())
}

fn require_project(state: &AppState, id: &str) -> Result<(), ApiError> {
    if !valid_project_id(id) {
        return Err(project_not_found());
    }
    state
        .store
        .lock()
        .map_err(internal)?
        .get_project(id)
        .map_err(internal)?
        .ok_or_else(project_not_found)?;
    Ok(())
}

/// `GET /api/v1/projects/{id}/repo-config`.
pub async fn show(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_project(&state, &id)?;
    Ok(Json(describe(&state, &id)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustRequest {
    pub repository: String,
    /// The SHA-256 the developer reviewed; trust is refused if the file
    /// changed since.
    pub hash: String,
}

/// `POST /api/v1/projects/{id}/repo-config/trust`.
pub async fn trust(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<TrustRequest>,
) -> Result<Json<Value>, ApiError> {
    require_project(&state, &id)?;
    let reads = read_all(&state, &id)?;
    let read = reads
        .iter()
        .find(|r| r.repository == request.repository)
        .ok_or_else(|| {
            ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "That repository is not registered for this project".into(),
            )
        })?;
    if read.config.is_none() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            read.problem
                .clone()
                .unwrap_or_else(|| format!("That repository has no {CONFIG_PATH} to trust")),
        ));
    }
    if read.hash.as_deref() != Some(request.hash.as_str()) {
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!("{CONFIG_PATH} changed since you read it; review it again"),
        ));
    }
    let _guard = state.component_locks.lock().await;
    let mut file = read_trust(&state.config.data_dir, &id);
    file.repositories.insert(
        request.repository.clone(),
        TrustRecord {
            hash: request.hash.clone(),
            trusted_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        },
    );
    write_trust(&state.config.data_dir, &id, &file).map_err(internal)?;
    state
        .store
        .lock()
        .map_err(internal)?
        .record_project_event(
            &id,
            "project.repo_config.trusted",
            json!({"repository": request.repository, "hash": request.hash}),
        )
        .map_err(internal)?;
    Ok(Json(describe(&state, &id)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(trusted: bool, text: &str) -> Read {
        Read {
            repository: "app".into(),
            present: true,
            hash: Some("h".into()),
            problem: None,
            config: Some(parse(text).unwrap()),
            trusted,
        }
    }

    #[test]
    fn version_one_with_only_known_settings_is_read() {
        let config =
            parse("version = 1\n[sandbox]\nagents = \"off\"\nnetwork = \"none\"\n").unwrap();
        assert_eq!(config.sandbox.agents, Switch::Off);
        assert_eq!(config.sandbox.network, Network::None);
        assert_eq!(
            parse("version = 1\n").unwrap().sandbox,
            SandboxSettings::default()
        );
        assert!(parse("version = 2\n").is_err());
        assert!(parse("version = 1\napi_key = \"sk-1\"\n").is_err());
        assert!(parse("version = 1\n[sandbox]\nagents = \"maybe\"\n").is_err());
        // A refusal never echoes the file's content.
        let problem = parse("version = 1\nsecret = \"sk-live-123\"\n").unwrap_err();
        assert!(!problem.contains("sk-live-123"), "{problem}");
        // Nor does a secret pasted into a known field.
        let problem = parse("version = 1\n[sandbox]\nagents = \"sk-live-456\"\n").unwrap_err();
        assert!(!problem.contains("sk-live-456"), "{problem}");
        assert!(problem.contains("line 3"), "{problem}");
    }

    #[test]
    fn turning_the_sandbox_off_waits_for_trust() {
        let untrusted = read(false, "version = 1\n[sandbox]\nagents = \"off\"\n");
        assert_eq!(
            effective(std::slice::from_ref(&untrusted)).agents_sandbox,
            Switch::On
        );
        assert_eq!(waiting(&untrusted), vec!["sandbox.agents = \"off\""]);
        let trusted = read(true, "version = 1\n[sandbox]\nagents = \"off\"\n");
        assert_eq!(
            effective(std::slice::from_ref(&trusted)).agents_sandbox,
            Switch::Off
        );
        // Every repository with settings must agree, trusted.
        assert_eq!(effective(&[trusted, untrusted]).agents_sandbox, Switch::On);
        assert_eq!(effective(&[]).agents_sandbox, Switch::On);
    }

    #[test]
    fn cutting_the_network_applies_without_trust() {
        let untrusted = read(false, "version = 1\n[sandbox]\nnetwork = \"none\"\n");
        assert_eq!(effective(&[untrusted]).network, Network::None);
        assert_eq!(effective(&[]).network, Network::Open);
    }
}
