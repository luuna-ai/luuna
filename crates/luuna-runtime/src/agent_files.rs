//! The files that tell coding agents how to work in a checkout, read and audited (ADR 0098).
//!
//! Luuna's setup writes sections into `AGENTS.md` and `CLAUDE.md`, installs session hooks in
//! `.claude/settings.json` and `.codex/config.toml`, and reads `.luuna/config.toml` (ADR 0071).
//! This read shows each of those files as the checkout holds it now, with plain findings a
//! developer can act on: a missing file, a `CLAUDE.md` that does not point at `AGENTS.md`, a
//! missing Luuna section, an oversized instruction file. It never writes the checkout; the
//! terminal opens a file in the developer's own editor, and the window shows it to read.
use crate::{internal, repo_config, ApiError, AppState};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use luuna_domain::valid_project_id;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path as FsPath;

/// The files read, in the order they are shown: (path in the checkout, what it is for).
pub const FILES: &[(&str, &str)] = &[
    (
        "AGENTS.md",
        "Instructions every coding agent reads (Codex, Pi, opencode); Luuna's section lives here",
    ),
    (
        "CLAUDE.md",
        "Instructions Claude Code reads; best kept as a pointer to AGENTS.md",
    ),
    (
        ".claude/CLAUDE.md",
        "Claude Code's alternative instruction file",
    ),
    ("GEMINI.md", "Instructions Gemini CLI reads"),
    (
        repo_config::CONFIG_PATH,
        "Luuna's committed repository settings (sandbox and network)",
    ),
    (
        ".claude/settings.json",
        "Claude Code project settings, where Luuna's session hook is installed",
    ),
    (
        ".codex/config.toml",
        "Codex project settings, where Luuna's session hook is installed",
    ),
    (".pi/settings.json", "Pi project settings"),
];

/// Largest file whose text is returned; larger files are listed with a finding.
const MAX_BYTES: u64 = 256 * 1024;
/// An instruction file this large crowds every agent's context window.
const LARGE_INSTRUCTIONS: u64 = 40 * 1024;
/// The marker Luuna's onboarding writes around its section.
const LUUNA_SECTION: &str = "<!-- luuna:start -->";

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn finding(level: &str, text: impl Into<String>) -> Value {
    json!({"level": level, "text": text.into()})
}

/// One file as the checkout holds it now.
#[derive(Debug, Default)]
struct FileRead {
    present: bool,
    link: Option<String>,
    bytes: u64,
    hash: Option<String>,
    /// The text as written, for auditing only; never returned.
    raw: Option<String>,
    /// The text as shown, with credentials removed.
    text: Option<String>,
    problem: Option<String>,
}

fn read_file(root: &FsPath, relative: &str) -> FileRead {
    // A linked folder on the way (`.pi -> ~/.pi`) would lead outside the checkout: name it and
    // stop, as for a linked file.
    let mut folder = root.to_path_buf();
    let parents: Vec<&str> = relative.split('/').collect();
    for part in &parents[..parents.len() - 1] {
        folder.push(part);
        match std::fs::symlink_metadata(&folder) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let target = std::fs::read_link(&folder)
                    .map(|t| t.display().to_string())
                    .unwrap_or_default();
                return FileRead {
                    present: true,
                    link: Some(format!("{part}/ -> {target}")),
                    ..FileRead::default()
                };
            }
            Ok(_) => {}
            Err(_) => return FileRead::default(),
        }
    }
    let path = root.join(relative);
    let Ok(metadata) = std::fs::symlink_metadata(&path) else {
        return FileRead::default();
    };
    if metadata.file_type().is_symlink() {
        // A link is named, never followed: it may lead outside the checkout.
        let target = std::fs::read_link(&path)
            .map(|t| t.display().to_string())
            .unwrap_or_default();
        return FileRead {
            present: true,
            link: Some(target),
            ..FileRead::default()
        };
    }
    if !metadata.is_file() {
        return FileRead {
            present: true,
            problem: Some("is not a regular file".into()),
            ..FileRead::default()
        };
    }
    let bytes = metadata.len();
    if bytes > MAX_BYTES {
        return FileRead {
            present: true,
            bytes,
            problem: Some("is larger than 256 KiB, so its text is not shown".into()),
            ..FileRead::default()
        };
    }
    let Ok(raw) = std::fs::read(&path) else {
        return FileRead {
            present: true,
            bytes,
            problem: Some("cannot be read".into()),
            ..FileRead::default()
        };
    };
    let hash = Some(sha256(&raw));
    match String::from_utf8(raw) {
        Ok(text) => FileRead {
            present: true,
            bytes,
            hash,
            // Shown text never carries a credential (ADR 0009); the hash is of the file itself.
            text: Some(luuna_secrets::redact(&text, &[])),
            raw: Some(text),
            ..FileRead::default()
        },
        Err(_) => FileRead {
            present: true,
            bytes,
            hash,
            problem: Some("is not UTF-8 text".into()),
            ..FileRead::default()
        },
    }
}

/// What a developer should know about one file, judged against the others in the checkout.
fn audit(relative: &str, read: &FileRead, agents_present: bool) -> Vec<Value> {
    let mut findings = Vec::new();
    if let Some(problem) = &read.problem {
        findings.push(finding("warning", format!("{relative} {problem}.")));
    }
    if !read.present {
        match relative {
            "AGENTS.md" => findings.push(finding(
                "warning",
                "No AGENTS.md: Codex, Pi and opencode get no project instructions. Run lu setup (Set up a project) to write one.",
            )),
            "CLAUDE.md" if agents_present => findings.push(finding(
                "info",
                "No CLAUDE.md: Claude Code does not read AGENTS.md on its own. A one-line CLAUDE.md containing @AGENTS.md points it there.",
            )),
            _ => {}
        }
        return findings;
    }
    if let Some(target) = &read.link {
        let to_agents = target.trim_start_matches("./") == "AGENTS.md"
            || target.ends_with("/AGENTS.md") && relative == ".claude/CLAUDE.md";
        findings.push(if relative.ends_with("CLAUDE.md") && to_agents {
            finding(
                "ok",
                format!(
                    "{relative} links to AGENTS.md, so every agent reads the same instructions."
                ),
            )
        } else {
            finding(
                "info",
                format!("{relative} is a link to {target}; open the target to read it."),
            )
        });
        return findings;
    }
    // Judged on the file as written: redaction can turn valid JSON into invalid JSON.
    let Some(text) = &read.raw else {
        return findings;
    };
    let instructions = relative.ends_with(".md");
    if instructions && text.trim().is_empty() {
        findings.push(finding("warning", format!("{relative} is empty.")));
    }
    if instructions && read.bytes > LARGE_INSTRUCTIONS {
        findings.push(finding(
            "warning",
            format!(
                "{relative} is {} KiB; agents read it whole at every session start. Move detail into Luuna memory or linked docs.",
                read.bytes / 1024
            ),
        ));
    }
    match relative {
        "AGENTS.md" => findings.push(if text.contains(LUUNA_SECTION) {
            finding("ok", "Has Luuna's section, so agents run lu prime at session start.")
        } else {
            finding(
                "warning",
                "Has no Luuna section: agents will not prime tickets, memory, prompts or intent. Run Set up a project to add it.",
            )
        }),
        "CLAUDE.md" | ".claude/CLAUDE.md" => {
            if text.contains("@AGENTS.md") || text.contains("AGENTS.md") {
                findings.push(finding("ok", "Points Claude Code at AGENTS.md."));
            } else if agents_present && !text.contains(LUUNA_SECTION) {
                findings.push(finding(
                    "warning",
                    "Neither points at AGENTS.md nor has Luuna's section, so Claude Code works without Luuna's context. Add a line containing @AGENTS.md.",
                ));
            } else if text.contains(LUUNA_SECTION) {
                findings.push(finding(
                    "info",
                    "Keeps its own copy of Luuna's section. Pointing it at AGENTS.md (@AGENTS.md) keeps one source for every agent.",
                ));
            }
        }
        repo_config::CONFIG_PATH => match repo_config::parse(text) {
            Ok(_) => findings.push(finding(
                "ok",
                "Valid. Trust it under Repository settings before a setting that loosens a protection applies.",
            )),
            Err(problem) => findings.push(finding("warning", problem)),
        },
        ".claude/settings.json" | ".pi/settings.json" => {
            if serde_json::from_str::<Value>(text).is_err() {
                findings.push(finding("warning", format!("{relative} is not valid JSON.")));
            }
            if relative == ".claude/settings.json" && !text.contains("lu ") && !text.contains("prime") {
                findings.push(finding(
                    "info",
                    "Has no Luuna session hook; lu tickets setup claude installs one.",
                ));
            }
        }
        _ => {}
    }
    findings
}

fn describe_checkout(root: &FsPath) -> Vec<Value> {
    let reads: Vec<(&str, &str, FileRead)> = FILES
        .iter()
        .map(|(relative, purpose)| (*relative, *purpose, read_file(root, relative)))
        .collect();
    let agents_present = reads
        .iter()
        .any(|(relative, _, read)| *relative == "AGENTS.md" && read.present);
    reads
        .into_iter()
        // Optional files that are absent say nothing worth a row.
        .filter(|(relative, _, read)| {
            read.present || matches!(*relative, "AGENTS.md" | "CLAUDE.md")
        })
        .map(|(relative, purpose, read)| {
            let findings = audit(relative, &read, agents_present);
            json!({
                "path": relative,
                "purpose": purpose,
                "present": read.present,
                "link": read.link,
                "bytes": read.bytes,
                "hash": read.hash,
                "content": read.text,
                "findings": findings,
            })
        })
        .collect()
}

fn describe(state: &AppState, id: &str) -> Result<Value, ApiError> {
    let repositories = state
        .store
        .lock()
        .map_err(internal)?
        .repositories(id)
        .map_err(internal)?;
    let mut warnings = 0usize;
    let repositories: Vec<Value> = repositories
        .into_iter()
        .map(|registration| {
            let root = std::path::PathBuf::from(&registration.local_path);
            let files = if root.is_dir() {
                describe_checkout(&root)
            } else {
                Vec::new()
            };
            warnings += files
                .iter()
                .flat_map(|file| file["findings"].as_array().cloned().unwrap_or_default())
                .filter(|f| f["level"] == "warning")
                .count();
            json!({
                "repository": registration.repository_id,
                "local_path": registration.local_path,
                "checkout_found": root.is_dir(),
                "files": files,
            })
        })
        .collect();
    Ok(json!({
        "project_id": id,
        "repositories": repositories,
        "warnings": warnings,
    }))
}

fn project_not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "project not found".into())
}

/// `GET /api/v1/projects/{id}/agent-files`.
pub async fn show(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !valid_project_id(&id) {
        return Err(project_not_found());
    }
    state
        .store
        .lock()
        .map_err(internal)?
        .get_project(&id)
        .map_err(internal)?
        .ok_or_else(project_not_found)?;
    Ok(Json(describe(&state, &id)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn levels(findings: &[Value]) -> Vec<String> {
        findings
            .iter()
            .map(|f| f["level"].as_str().unwrap_or("").to_owned())
            .collect()
    }

    #[test]
    fn a_checkout_with_luuna_and_a_pointer_reads_clean() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("AGENTS.md"),
            "# Repo\n<!-- luuna:start -->\nRun lu prime\n<!-- luuna:end -->\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("CLAUDE.md"), "@AGENTS.md\n").unwrap();
        let files = describe_checkout(dir.path());
        assert_eq!(files.len(), 2);
        for file in &files {
            let findings = file["findings"].as_array().unwrap();
            assert_eq!(levels(findings), vec!["ok"], "{file}");
        }
    }

    #[test]
    fn missing_section_and_unlinked_claude_are_warned() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "# Repo\n").unwrap();
        std::fs::write(dir.path().join("CLAUDE.md"), "# Claude only\n").unwrap();
        let files = describe_checkout(dir.path());
        let all: Vec<String> = files
            .iter()
            .flat_map(|f| levels(f["findings"].as_array().unwrap()))
            .collect();
        assert_eq!(all, vec!["warning", "warning"]);
    }

    #[test]
    fn missing_agents_is_warned_and_optional_files_are_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let files = describe_checkout(dir.path());
        let paths: Vec<&str> = files.iter().map(|f| f["path"].as_str().unwrap()).collect();
        assert_eq!(paths, vec!["AGENTS.md", "CLAUDE.md"]);
        assert_eq!(
            levels(files[0]["findings"].as_array().unwrap()),
            vec!["warning"]
        );
        // Without AGENTS.md there is nothing for CLAUDE.md to point at.
        assert!(files[1]["findings"].as_array().unwrap().is_empty());
    }

    #[test]
    fn shown_text_is_redacted_but_hashed_as_written() {
        let dir = tempfile::tempdir().unwrap();
        let body = "# Repo\nOPENAI_API_KEY=sk-live-1234567890abcdef\n";
        std::fs::write(dir.path().join("AGENTS.md"), body).unwrap();
        let files = describe_checkout(dir.path());
        let content = files[0]["content"].as_str().unwrap();
        assert!(!content.contains("sk-live-1234567890abcdef"), "{content}");
        assert_eq!(files[0]["hash"].as_str().unwrap(), sha256(body.as_bytes()));
    }

    #[cfg(unix)]
    #[test]
    fn a_claude_link_to_agents_is_named_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "<!-- luuna:start -->\n").unwrap();
        std::os::unix::fs::symlink("AGENTS.md", dir.path().join("CLAUDE.md")).unwrap();
        let files = describe_checkout(dir.path());
        assert_eq!(files[1]["link"], "AGENTS.md");
        assert!(files[1]["content"].is_null());
        assert_eq!(levels(files[1]["findings"].as_array().unwrap()), vec!["ok"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_settings_folder_is_named_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("settings.json"), "{\"secret\": 1}").unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "<!-- luuna:start -->\n").unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join(".pi")).unwrap();
        let files = describe_checkout(dir.path());
        let pi = files
            .iter()
            .find(|f| f["path"] == ".pi/settings.json")
            .unwrap();
        assert!(pi["content"].is_null());
        assert!(pi["link"].as_str().unwrap().starts_with(".pi/ -> "));
    }

    #[test]
    fn valid_settings_with_a_credential_are_not_called_invalid() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "<!-- luuna:start -->\n").unwrap();
        std::fs::create_dir(dir.path().join(".claude")).unwrap();
        std::fs::write(
            dir.path().join(".claude/settings.json"),
            "{\"env\": {\"OPENAI_API_KEY\": \"sk-live-1234567890abcdef\"}, \"hooks\": \"lu prime\"}",
        )
        .unwrap();
        let files = describe_checkout(dir.path());
        let settings = files
            .iter()
            .find(|f| f["path"] == ".claude/settings.json")
            .unwrap();
        assert!(
            settings["findings"].as_array().unwrap().is_empty(),
            "{settings}"
        );
        assert!(!settings["content"]
            .as_str()
            .unwrap()
            .contains("sk-live-1234567890abcdef"));
    }

    #[test]
    fn invalid_repository_settings_are_warned_without_echoing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "<!-- luuna:start -->\n").unwrap();
        std::fs::create_dir(dir.path().join(".luuna")).unwrap();
        std::fs::write(
            dir.path().join(".luuna/config.toml"),
            "version = 1\nsecret = \"abc\"\n",
        )
        .unwrap();
        let files = describe_checkout(dir.path());
        let config = files
            .iter()
            .find(|f| f["path"] == ".luuna/config.toml")
            .unwrap();
        assert_eq!(
            levels(config["findings"].as_array().unwrap()),
            vec!["warning"]
        );
    }
}
