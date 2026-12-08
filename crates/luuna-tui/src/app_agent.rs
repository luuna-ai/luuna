//! `lu agent` (ADR 0102): the app agent host's local commands. They read and write only the
//! runtime data folder's `agent/` files (the folder the saved settings name in `LUUNA_DATA_DIR`),
//! need no running runtime, and are not capability-catalog actions: the agent socket is not part
//! of the HTTP API.
//!
//! - `lu agent socket [--json]`: the socket path an app connects to.
//! - `lu agent token <profile> [--json]`: mints the profile's app token (only its SHA-256 is kept;
//!   minting again replaces it).
//! - `lu agent profiles [--json]`: every profile, whether it loads, and its tools and limits.

use luuna_agent::paths::AgentPaths;
use luuna_agent::profile::{self, Profile, ToolKind};
use serde_json::{json, Value};
use std::path::PathBuf;

/// What one `lu agent` command printed and its exit code (0 done, 1 refused or failed, 2 usage).
pub struct Report {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

/// The verbs, their arguments and one line each, in help order.
pub const VERBS: &[(&str, &str, &str)] = &[
    ("socket", "", "Print the app agent socket's path"),
    (
        "token",
        " <profile>",
        "Mint an app's token for a profile (only its hash is kept; minting again replaces it)",
    ),
    (
        "profiles",
        "",
        "List the app profiles: whether each loads, its models, limits and tool rules",
    ),
];

/// `lu agent`'s help page.
pub fn page(program: &str) -> String {
    let mut out = format!(
        "{program} agent <verb> [--json]\n\n  The app agent host (ADR 0102): one durable conversational agent that local apps\n  reach over a Unix socket, each through its own profile chosen by its app token.\n  The protocol is docs/APP-AGENT-PROTOCOL.md.\n\nVERBS\n"
    );
    for (verb, args, summary) in VERBS {
        let left = format!("agent {verb}{args}");
        out.push_str(&format!("  {left:<26}  {summary}\n"));
    }
    out.push_str(&format!(
        "\n  These read and write only <LUUNA_DATA_DIR>/agent/ and need no running runtime.\n  Profiles are <LUUNA_DATA_DIR>/agent/profiles/<profile>.toml; the runtime writes the\n  built-in daily-workspace profile when it is missing. Example: {program} agent token daily-workspace --json\n"
    ));
    out
}

fn report(json_out: bool, code: i32, value: Value, text: String) -> Report {
    if json_out {
        Report {
            stdout: format!(
                "{}\n",
                serde_json::to_string_pretty(&value).unwrap_or_default()
            ),
            stderr: String::new(),
            code,
        }
    } else if code == 0 {
        Report {
            stdout: text,
            stderr: String::new(),
            code,
        }
    } else {
        Report {
            stdout: String::new(),
            stderr: text,
            code,
        }
    }
}

fn failure(json_out: bool, code: i32, message: String) -> Report {
    report(
        json_out,
        code,
        json!({"error": message}),
        format!("{message}\n"),
    )
}

fn kind(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "read",
        ToolKind::Write => "write",
        ToolKind::Egress => "egress",
    }
}

/// Chain-only evidence: this never claims a running host has reloaded a saved key.
fn provider_presence() -> std::collections::BTreeMap<String, bool> {
    use crate::credentials;
    use luuna_agent::engine::Provider;
    let vars = crate::setup::directory()
        .and_then(|dir| crate::setup::load(&dir.join("environment.json")))
        .unwrap_or_default();
    let keychain = credentials::system();
    let env = |name: &str| std::env::var(name).ok();
    let stored = credentials::from_keychain(&env, &vars, keychain.as_deref());
    Provider::ALL
        .into_iter()
        .map(|provider| {
            let present = provider.key_variables().iter().any(|name| {
                env(name)
                    .filter(|v| !v.trim().is_empty())
                    .or_else(|| stored.get(*name).cloned())
                    .or_else(|| vars.get(*name).cloned())
                    .is_some_and(|v| !v.trim().is_empty())
            });
            (provider.name().to_owned(), present)
        })
        .collect()
}

fn describe(profile: &Profile, presence: &std::collections::BTreeMap<String, bool>) -> Value {
    json!({
        "profile": profile.name,
        "valid": true,
        "providers": profile.providers,
        "credentials": profile.providers.iter().map(|provider| json!({
            "provider": provider,
            "present": presence.get(provider).copied().unwrap_or(false),
            "source": "credential_chain",
        })).collect::<Vec<_>>(),
        "credential_note": "Running runtime readiness is unknown; after saving a key, restart the runtime. For Anthropic run `lu auth set ANTHROPIC_API_KEY`.",
        "models": profile.models,
        "max_tool_rounds": profile.max_tool_rounds,
        "max_output_tokens": profile.max_output_tokens,
        "tools": profile.rules.iter().map(|rule| json!({
            "name": rule.name,
            "kind": kind(rule.class.kind),
            "untrusted": rule.class.untrusted,
            "overrides": rule.overrides.iter().map(|(names, class)| json!({
                "names": names,
                "kind": kind(class.kind),
                "untrusted": class.untrusted,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

/// The runtime data folder: `LUUNA_DATA_DIR`, a relative value joined onto `cwd` as the runtime
/// does.
pub fn data_dir(variable: Option<&str>, cwd: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
    let value = PathBuf::from(variable.map(str::trim).filter(|v| !v.is_empty())?);
    if value.is_absolute() {
        Some(value)
    } else {
        cwd().map(|base| base.join(value))
    }
}

/// Runs `lu agent <args…>`. `data_dir` is the runtime data folder, if known.
pub fn main(args: &[String], data_dir: Option<PathBuf>, program: &str) -> Report {
    let json_out = args.iter().any(|a| a == "--json");
    let words: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| *a != "--json")
        .collect();
    let verb = match words.first() {
        None | Some(&"--help") | Some(&"-h") | Some(&"help") => {
            return Report {
                stdout: page(program),
                stderr: String::new(),
                code: 0,
            }
        }
        Some(verb) => *verb,
    };
    if words[1..].iter().any(|w| *w == "--help" || *w == "-h") {
        return Report {
            stdout: page(program),
            stderr: String::new(),
            code: 0,
        };
    }
    let expected = match verb {
        "socket" | "profiles" => 0,
        "token" => 1,
        other => {
            return failure(
                json_out,
                2,
                format!("Unknown command agent {other}. Run {program} agent --help for its verbs."),
            )
        }
    };
    if let Some(flag) = words[1..].iter().find(|w| w.starts_with("--")) {
        return failure(
            json_out,
            2,
            format!("Unknown option {flag} for agent {verb}."),
        );
    }
    if words.len() - 1 != expected {
        let usage = VERBS
            .iter()
            .find(|(v, _, _)| *v == verb)
            .map(|(v, a, _)| format!("{program} agent {v}{a} [--json]"))
            .unwrap_or_default();
        return failure(json_out, 2, format!("Usage: {usage}"));
    }
    let Some(data_dir) = data_dir else {
        return failure(
            json_out,
            1,
            format!("LUUNA_DATA_DIR is not set, so the runtime's data folder is unknown. Run {program} init (it saves the folder), or export LUUNA_DATA_DIR as the runtime has it."),
        );
    };
    let paths = AgentPaths::new(&data_dir);
    match verb {
        "socket" => {
            let socket = paths.socket.to_string_lossy().into_owned();
            report(
                json_out,
                0,
                json!({"socket": socket}),
                format!("{socket}\n"),
            )
        }
        "token" => {
            let name = words[1];
            if let Err(error) = paths.prepare() {
                return failure(
                    json_out,
                    1,
                    format!("Cannot prepare {}: {error}", paths.dir.display()),
                );
            }
            if let Err(error) = Profile::load(&paths.profiles, name) {
                return failure(
                    json_out,
                    1,
                    format!(
                        "No token minted: {}. Profiles live in {}.",
                        error.message,
                        paths.profiles.display()
                    ),
                );
            }
            match luuna_agent::tokens::mint(&paths.tokens, name) {
                Ok(token) => report(
                    json_out,
                    0,
                    json!({"profile": name, "token": token}),
                    format!("App token for profile {name} (shown once; only its hash is kept, and minting again replaces it):\n{token}\n"),
                ),
                Err(error) => failure(json_out, 1, format!("No token minted: {}", error.message)),
            }
        }
        _ => {
            if let Err(error) = paths.prepare() {
                return failure(
                    json_out,
                    1,
                    format!("Cannot prepare {}: {error}", paths.dir.display()),
                );
            }
            let listed = match profile::list(&paths.profiles) {
                Ok(listed) => listed,
                Err(error) => {
                    return failure(
                        json_out,
                        1,
                        format!("Cannot read {}: {error}", paths.profiles.display()),
                    )
                }
            };
            let presence = provider_presence();
            let mut text = String::new();
            let mut values = Vec::new();
            for (name, loaded) in listed {
                match loaded {
                    Ok(profile) => {
                        text.push_str(&format!(
                            "{name}  {} tool rule(s); providers {}; models {}; {} tool rounds, {} output tokens\n",
                            profile.rules.len(),
                            profile.providers.join(", "),
                            profile.models.join(", "),
                            profile.max_tool_rounds,
                            profile.max_output_tokens
                        ));
                        for provider in &profile.providers {
                            text.push_str(&format!(
                                "  {provider}: key {} (credential chain; running runtime readiness unknown)\n",
                                if presence.get(provider).copied().unwrap_or(false) { "present" } else { "missing" }
                            ));
                        }
                        text.push_str("  After saving a key, restart the runtime. For Anthropic run `lu auth set ANTHROPIC_API_KEY`.\n");
                        values.push(describe(&profile, &presence));
                    }
                    Err(error) => {
                        text.push_str(&format!("{name}  does not load: {}\n", error.message));
                        values.push(json!({"profile": name, "valid": false, "error": {"code": error.code.as_str(), "message": error.message}}));
                    }
                }
            }
            if values.is_empty() {
                text.push_str("No profiles.\n");
            }
            report(json_out, 0, json!({"profiles": values}), text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &str, data: Option<&std::path::Path>) -> Report {
        let args: Vec<String> = args.split_whitespace().map(String::from).collect();
        main(&args, data.map(|d| d.to_path_buf()), "lu")
    }

    #[test]
    fn socket_token_and_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let socket = run("socket --json", Some(dir.path()));
        assert_eq!(socket.code, 0);
        let value: Value = serde_json::from_str(&socket.stdout).unwrap();
        assert_eq!(
            value["socket"],
            dir.path().join("agent/agent.sock").to_str().unwrap()
        );

        let minted = run("token daily-workspace --json", Some(dir.path()));
        assert_eq!(minted.code, 0, "{}", minted.stderr);
        let value: Value = serde_json::from_str(&minted.stdout).unwrap();
        assert_eq!(value["profile"], "daily-workspace");
        let token = value["token"].as_str().unwrap();
        assert_eq!(token.len(), 64);
        let tokens = std::fs::read_to_string(dir.path().join("agent/tokens.json")).unwrap();
        assert!(!tokens.contains(token));

        let missing = run("token nobody --json", Some(dir.path()));
        assert_eq!(missing.code, 1);
        assert!(missing.stdout.contains("does not exist"));

        std::fs::write(dir.path().join("agent/profiles/broken.toml"), "profile = 1").unwrap();
        let listed = run("profiles --json", Some(dir.path()));
        assert_eq!(listed.code, 0);
        let value: Value = serde_json::from_str(&listed.stdout).unwrap();
        let profiles = value["profiles"].as_array().unwrap();
        assert_eq!(profiles[0]["profile"], "broken");
        assert_eq!(profiles[0]["valid"], false);
        assert_eq!(profiles[0]["error"]["code"], "profile_invalid");
        assert_eq!(profiles[1]["profile"], "daily-workspace");
        assert_eq!(profiles[1]["providers"], json!(["anthropic", "openrouter"]));
        assert!(profiles[1]["models"]
            .as_array()
            .unwrap()
            .contains(&json!("deepseek/deepseek-v4-flash")));
        let plain = run("profiles", Some(dir.path()));
        assert!(plain.stdout.contains("providers anthropic, openrouter"));
        assert!(plain.stdout.contains("deepseek/deepseek-v4-flash"));
        // The built-in profile lists its tools by name (protocol amendment A8).
        let tools = profiles[1]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 16);
        assert_eq!(tools[0]["name"], "get_agenda");
        assert!(tools
            .iter()
            .any(|t| t["name"] == "create_note" && t["kind"] == "write"));
        assert!(tools.iter().all(|t| t["name"] != "*"));
    }

    #[test]
    fn usage_and_missing_data_folder() {
        assert_eq!(run("", None).code, 0);
        assert!(run("--help", None).stdout.contains("agent token <profile>"));
        assert_eq!(run("frob", None).code, 2);
        assert_eq!(run("token", None).code, 2);
        assert_eq!(run("socket extra", None).code, 2);
        assert_eq!(run("socket --wat", None).code, 2);
        let missing = run("socket --json", None);
        assert_eq!(missing.code, 1);
        assert!(missing.stdout.contains("LUUNA_DATA_DIR"));
    }

    #[test]
    fn a_relative_data_folder_is_joined_onto_the_current_folder() {
        let cwd = || Some(PathBuf::from("/work"));
        assert_eq!(data_dir(Some("rel"), cwd), Some(PathBuf::from("/work/rel")));
        assert_eq!(data_dir(Some("/abs"), cwd), Some(PathBuf::from("/abs")));
        assert_eq!(data_dir(Some(" "), cwd), None);
        assert_eq!(data_dir(None, cwd), None);
    }
}
