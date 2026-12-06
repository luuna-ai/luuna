//! App profiles: what one app may do through the agent host.
//!
//! A profile is a TOML file `<data>/agent/profiles/<profile>.toml`. It is **deny by default**: a
//! tool is usable only when a rule names it (or the profile's `*` rule covers it). Each rule gives
//! the tool's kind (`read`, `write` or `egress`) and whether it can return text written by third
//! parties (`untrusted`); `[[tools.overrides]]` reclassify named tools under a rule. A profile that
//! could combine a read over private data, an untrusted tool and an egress tool (the lethal
//! trifecta) fails to load. Every `read` tool is treated as reading private data.
//!
//! A request may narrow what a profile allows (fewer tools, a lower output limit) but never widen
//! it: limits from the client are clamped to the profile.

use crate::{AgentError, Code};
use serde::Deserialize;
use std::path::Path;

/// The built-in profiles, written on first run when their file is missing.
pub const BUILTIN_PROFILES: &[(&str, &str)] = &[
    ("daily-workspace", DAILY_WORKSPACE),
    ("daily-workspace-sentinel", DAILY_WORKSPACE_SENTINEL),
];

/// The built-in `daily-workspace` profile (protocol v1, amendment A8): Daily Workspace's tools
/// (`AssistantTool` in its Swift sources), each listed by name. Read tools return note text, which
/// can hold text written by others, so they are `untrusted`; so is `memory` (its `view` returns
/// stored text). There is no `*` rule and no egress tool.
pub const DAILY_WORKSPACE: &str = r#"profile = "daily-workspace"
providers = ["anthropic", "openrouter"]
# Anthropic ids, then OpenRouter slugs (A13): DeepSeek, the owner's cheap default.
models = [
  "claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5",
  "deepseek/deepseek-v4-flash", "deepseek/deepseek-v4.1-flash", "~deepseek/deepseek-flash-latest",
  "deepseek/deepseek-v4-pro", "~deepseek/deepseek-pro-latest",
]
max_tool_rounds = 20
max_output_tokens = 64000
# Every tool is client-executed. kind: read | write | egress.
# untrusted = the tool can return text written by third parties.
# Tools are listed by name: a profile may not combine name = "*" with untrusted = true.
[[tools]]
name = "get_agenda"
kind = "read"
untrusted = true
[[tools]]
name = "list_projects"
kind = "read"
untrusted = true
[[tools]]
name = "get_project"
kind = "read"
untrusted = true
[[tools]]
name = "list_open_loops"
kind = "read"
untrusted = true
[[tools]]
name = "read_note"
kind = "read"
untrusted = true
[[tools]]
name = "search_notes"
kind = "read"
untrusted = true
[[tools]]
name = "get_daily_note"
kind = "read"
untrusted = true
[[tools]]
name = "list_notes"
kind = "read"
untrusted = true
[[tools]]
name = "get_backlinks"
kind = "read"
untrusted = true
[[tools]]
name = "resurface_notes"
kind = "read"
untrusted = true
[[tools]]
name = "create_note"
kind = "write"
untrusted = false
[[tools]]
name = "edit_note"
kind = "write"
untrusted = false
[[tools]]
name = "append_to_note"
kind = "write"
untrusted = false
[[tools]]
name = "capture"
kind = "write"
untrusted = false
[[tools]]
name = "add_under_heading"
kind = "write"
untrusted = false
[[tools]]
name = "memory"
kind = "write"
untrusted = true
"#;

/// The built-in `daily-workspace-sentinel` profile (A14): Daily Workspace's Sentinel, the manager's
/// background hole-hunt (ADR 0107). Its own token and permission set: the app's read tools only, no
/// write, memory or egress tool, few rounds and short replies. It never shares a token with the
/// `daily-workspace` profile.
pub const DAILY_WORKSPACE_SENTINEL: &str = r#"profile = "daily-workspace-sentinel"
providers = ["anthropic", "openrouter"]
models = [
  "claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5",
  "deepseek/deepseek-v4-flash", "deepseek/deepseek-v4.1-flash", "~deepseek/deepseek-flash-latest",
  "deepseek/deepseek-v4-pro", "~deepseek/deepseek-pro-latest",
]
max_tool_rounds = 6
max_output_tokens = 8000
# Read tools only, each client-executed and able to return third-party text.
[[tools]]
name = "get_agenda"
kind = "read"
untrusted = true
[[tools]]
name = "list_projects"
kind = "read"
untrusted = true
[[tools]]
name = "get_project"
kind = "read"
untrusted = true
[[tools]]
name = "list_open_loops"
kind = "read"
untrusted = true
[[tools]]
name = "read_note"
kind = "read"
untrusted = true
[[tools]]
name = "search_notes"
kind = "read"
untrusted = true
[[tools]]
name = "get_daily_note"
kind = "read"
untrusted = true
[[tools]]
name = "list_notes"
kind = "read"
untrusted = true
[[tools]]
name = "get_backlinks"
kind = "read"
untrusted = true
[[tools]]
name = "resurface_notes"
kind = "read"
untrusted = true
"#;

/// The providers an engine exists for.
pub const KNOWN_PROVIDERS: &[&str] = &["anthropic", "openrouter"];

/// Upper bounds no profile can exceed.
pub const MAX_TOOL_ROUNDS_CEILING: u32 = 100;
pub const MAX_OUTPUT_TOKENS_CEILING: u64 = 128_000;

/// What a tool does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolKind {
    Read,
    Write,
    Egress,
}

/// A tool's classification under a profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolClass {
    pub kind: ToolKind,
    pub untrusted: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfile {
    profile: String,
    providers: Vec<String>,
    models: Vec<String>,
    max_tool_rounds: u32,
    max_output_tokens: u64,
    #[serde(default)]
    tools: Vec<RawRule>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    name: String,
    kind: ToolKind,
    #[serde(default)]
    untrusted: bool,
    #[serde(default)]
    overrides: Vec<RawOverride>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOverride {
    names: Vec<String>,
    kind: Option<ToolKind>,
    untrusted: Option<bool>,
}

/// One tool rule: an exact name or `*`, its class, and reclassified names under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolRule {
    pub name: String,
    pub class: ToolClass,
    pub overrides: Vec<(Vec<String>, ToolClass)>,
}

/// A loaded, validated profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub providers: Vec<String>,
    pub models: Vec<String>,
    pub max_tool_rounds: u32,
    pub max_output_tokens: u64,
    pub rules: Vec<ToolRule>,
}

fn invalid(name: &str, message: impl std::fmt::Display) -> AgentError {
    AgentError::new(Code::ProfileInvalid, format!("profile {name}: {message}"))
}

/// Whether `name` is a valid profile name: 1-64 of `a-z`, `0-9` and `-`, not starting with `-`.
pub fn valid_profile_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whether `name` is a valid tool name (the Messages API's rule): 1-128 of `A-Za-z0-9_-`.
pub fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

impl Profile {
    /// Parses and validates a profile. `expected` is the name its file is stored under.
    pub fn parse(text: &str, expected: &str) -> Result<Profile, AgentError> {
        let raw: RawProfile = toml::from_str(text).map_err(|error| {
            // toml's message quotes the offending line; profiles hold no secrets or content.
            invalid(expected, error.message())
        })?;
        let name = raw.profile;
        if name != expected {
            return Err(invalid(
                expected,
                format!("the file names profile {name:?}; it must match its file name"),
            ));
        }
        if !valid_profile_name(&name) {
            return Err(invalid(
                &name,
                "the name must be lowercase letters, digits and -",
            ));
        }
        if raw.providers.is_empty() {
            return Err(invalid(&name, "providers is empty"));
        }
        if let Some(unknown) = raw
            .providers
            .iter()
            .find(|p| !KNOWN_PROVIDERS.contains(&p.as_str()))
        {
            return Err(invalid(
                &name,
                format!(
                    "provider {unknown:?} has no engine (known: {})",
                    KNOWN_PROVIDERS.join(", ")
                ),
            ));
        }
        if raw.models.is_empty() || raw.models.iter().any(|m| m.trim().is_empty()) {
            return Err(invalid(&name, "models must list at least one model id"));
        }
        if !(1..=MAX_TOOL_ROUNDS_CEILING).contains(&raw.max_tool_rounds) {
            return Err(invalid(
                &name,
                format!("max_tool_rounds must be 1 to {MAX_TOOL_ROUNDS_CEILING}"),
            ));
        }
        if !(1..=MAX_OUTPUT_TOKENS_CEILING).contains(&raw.max_output_tokens) {
            return Err(invalid(
                &name,
                format!("max_output_tokens must be 1 to {MAX_OUTPUT_TOKENS_CEILING}"),
            ));
        }
        let mut rules = Vec::new();
        let mut named = std::collections::BTreeSet::new();
        for rule in raw.tools {
            if rule.name == "*" && rule.untrusted {
                return Err(invalid(
                    &name,
                    "a name = \"*\" rule may not be untrusted; list untrusted tools by name",
                ));
            }
            if rule.name != "*" && !valid_tool_name(&rule.name) {
                return Err(invalid(
                    &name,
                    format!("tool rule name {:?} is not valid", rule.name),
                ));
            }
            if !named.insert(rule.name.clone()) {
                return Err(invalid(
                    &name,
                    format!("tool {:?} has two rules", rule.name),
                ));
            }
            let class = ToolClass {
                kind: rule.kind,
                untrusted: rule.untrusted,
            };
            let mut overrides = Vec::new();
            for o in rule.overrides {
                if o.names.is_empty() {
                    return Err(invalid(&name, "an override names no tools"));
                }
                for tool in &o.names {
                    if !valid_tool_name(tool) {
                        return Err(invalid(
                            &name,
                            format!("override tool {tool:?} is not valid"),
                        ));
                    }
                    if !named.insert(tool.clone()) {
                        return Err(invalid(&name, format!("tool {tool:?} has two rules")));
                    }
                }
                overrides.push((
                    o.names,
                    ToolClass {
                        kind: o.kind.unwrap_or(class.kind),
                        untrusted: o.untrusted.unwrap_or(class.untrusted),
                    },
                ));
            }
            rules.push(ToolRule {
                name: rule.name,
                class,
                overrides,
            });
        }
        let profile = Profile {
            name,
            providers: raw.providers,
            models: raw.models,
            max_tool_rounds: raw.max_tool_rounds,
            max_output_tokens: raw.max_output_tokens,
            rules,
        };
        profile.check_trifecta()?;
        Ok(profile)
    }

    /// Every class a tool can have under this profile.
    fn classes(&self) -> impl Iterator<Item = ToolClass> + '_ {
        self.rules.iter().flat_map(|rule| {
            std::iter::once(rule.class).chain(rule.overrides.iter().map(|(_, class)| *class))
        })
    }

    /// Refuses a profile whose tools could combine private data (any `read`), untrusted content
    /// and egress.
    fn check_trifecta(&self) -> Result<(), AgentError> {
        let private = self.classes().any(|c| c.kind == ToolKind::Read);
        let untrusted = self.classes().any(|c| c.untrusted);
        let egress = self.classes().any(|c| c.kind == ToolKind::Egress);
        if private && untrusted && egress {
            return Err(invalid(
                &self.name,
                "its tools combine private data (read), untrusted content and egress (the lethal trifecta); remove one",
            ));
        }
        Ok(())
    }

    /// The class of tool `name`, or None when the profile does not allow it. An override wins over
    /// an exact rule, which wins over `*`.
    pub fn classify(&self, name: &str) -> Option<ToolClass> {
        if !valid_tool_name(name) {
            return None;
        }
        let overridden = self.rules.iter().find_map(|rule| {
            rule.overrides
                .iter()
                .find(|(names, _)| names.iter().any(|n| n == name))
                .map(|(_, class)| *class)
        });
        overridden
            .or_else(|| self.rules.iter().find(|r| r.name == name).map(|r| r.class))
            .or_else(|| self.rules.iter().find(|r| r.name == "*").map(|r| r.class))
    }

    /// The output limit for a request: the client's value clamped to the profile's.
    pub fn clamp_output_tokens(&self, requested: Option<u64>) -> Result<u64, AgentError> {
        match requested {
            Some(0) => Err(AgentError::bad_request(
                "max_output_tokens must be at least 1",
            )),
            Some(value) => Ok(value.min(self.max_output_tokens)),
            None => Ok(self.max_output_tokens),
        }
    }

    /// Refuses a model the profile does not list.
    pub fn check_model(&self, model: &str) -> Result<(), AgentError> {
        if self.models.iter().any(|m| m == model) {
            Ok(())
        } else {
            Err(AgentError::bad_request(format!(
                "model {model:?} is not allowed by profile {}",
                self.name
            )))
        }
    }

    /// Reads `<dir>/<name>.toml`.
    pub fn load(dir: &Path, name: &str) -> Result<Profile, AgentError> {
        if !valid_profile_name(name) {
            return Err(invalid(name, "not a valid profile name"));
        }
        let path = dir.join(format!("{name}.toml"));
        let text = std::fs::read_to_string(&path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                AgentError::not_found(format!("profile {name} does not exist"))
            } else {
                invalid(name, format!("cannot read {}: {error}", path.display()))
            }
        })?;
        Profile::parse(&text, name)
    }
}

/// One entry of [`list`]: a profile name and the profile, or why it does not load.
pub type Listed = (String, Result<Profile, AgentError>);

/// Every `*.toml` in `dir`, sorted by name, loaded.
pub fn list(dir: &Path) -> std::io::Result<Vec<Listed>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) == Some("toml") {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                names.push(stem.to_string());
            }
        }
    }
    names.sort();
    Ok(names
        .into_iter()
        .map(|name| {
            let loaded = Profile::load(dir, &name);
            (name, loaded)
        })
        .collect())
}

/// Earlier built-in profile texts that a build replaces when it finds them unchanged: the first
/// `daily-workspace` profile used `name = "*"` with `untrusted = true`, which no longer loads (A8);
/// the second allowed Anthropic models only (A13). When the built-in text changes, its previous
/// text goes here, or installed copies keep the old one.
const SUPERSEDED_BUILTINS: &[(&str, &str)] = &[
    ("daily-workspace", DAILY_WORKSPACE_V0),
    ("daily-workspace", DAILY_WORKSPACE_V1),
];

const DAILY_WORKSPACE_V0: &str = r#"profile = "daily-workspace"
providers = ["anthropic"]
models = ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"]
max_tool_rounds = 20
max_output_tokens = 64000
# Every tool is client-executed. kind: read | write | egress.
# untrusted = the tool can return text written by third parties.
[[tools]]
name = "*"          # Phase 1: any tool name the client offers, classified below
kind = "read"
untrusted = true
[[tools.overrides]]
names = ["create_note", "edit_note", "append_to_note", "capture", "add_under_heading", "memory"]
kind = "write"
"#;

/// The built-in `daily-workspace` profile before OpenRouter (A13): Anthropic models only.
const DAILY_WORKSPACE_V1: &str = r#"profile = "daily-workspace"
providers = ["anthropic"]
models = ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"]
max_tool_rounds = 20
max_output_tokens = 64000
# Every tool is client-executed. kind: read | write | egress.
# untrusted = the tool can return text written by third parties.
# Tools are listed by name: a profile may not combine name = "*" with untrusted = true.
[[tools]]
name = "get_agenda"
kind = "read"
untrusted = true
[[tools]]
name = "list_projects"
kind = "read"
untrusted = true
[[tools]]
name = "get_project"
kind = "read"
untrusted = true
[[tools]]
name = "list_open_loops"
kind = "read"
untrusted = true
[[tools]]
name = "read_note"
kind = "read"
untrusted = true
[[tools]]
name = "search_notes"
kind = "read"
untrusted = true
[[tools]]
name = "get_daily_note"
kind = "read"
untrusted = true
[[tools]]
name = "list_notes"
kind = "read"
untrusted = true
[[tools]]
name = "get_backlinks"
kind = "read"
untrusted = true
[[tools]]
name = "resurface_notes"
kind = "read"
untrusted = true
[[tools]]
name = "create_note"
kind = "write"
untrusted = false
[[tools]]
name = "edit_note"
kind = "write"
untrusted = false
[[tools]]
name = "append_to_note"
kind = "write"
untrusted = false
[[tools]]
name = "capture"
kind = "write"
untrusted = false
[[tools]]
name = "add_under_heading"
kind = "write"
untrusted = false
[[tools]]
name = "memory"
kind = "write"
untrusted = true
"#;

/// Writes each built-in profile whose file is missing (mode 0600). A file is overwritten only
/// when it is byte for byte a superseded built-in text; an edited profile is never touched.
pub fn write_builtin_profiles(dir: &Path) -> std::io::Result<()> {
    for (name, text) in BUILTIN_PROFILES {
        let path = dir.join(format!("{name}.toml"));
        let superseded = std::fs::read(&path).ok().is_some_and(|current| {
            SUPERSEDED_BUILTINS
                .iter()
                .any(|(old, old_text)| old == name && current == old_text.as_bytes())
        });
        if !path.exists() || superseded {
            crate::paths::write_private_file(&path, text.as_bytes())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_builtin_text_is_replaced_but_an_edited_profile_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daily-workspace.toml");
        std::fs::write(&path, DAILY_WORKSPACE_V0).unwrap();
        assert_eq!(
            Profile::load(dir.path(), "daily-workspace")
                .unwrap_err()
                .code,
            Code::ProfileInvalid,
            "a * rule with untrusted = true no longer loads"
        );
        write_builtin_profiles(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DAILY_WORKSPACE);
        std::fs::write(&path, DAILY_WORKSPACE_V1).unwrap();
        write_builtin_profiles(dir.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            DAILY_WORKSPACE,
            "the Anthropic-only text is replaced too (A13)"
        );
        let edited = format!("{DAILY_WORKSPACE}# mine\n");
        std::fs::write(&path, &edited).unwrap();
        write_builtin_profiles(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
    }

    #[test]
    fn builtin_profile_loads_and_classifies() {
        let p = Profile::parse(DAILY_WORKSPACE, "daily-workspace").unwrap();
        assert_eq!(p.max_tool_rounds, 20);
        assert_eq!(p.providers, ["anthropic", "openrouter"]);
        p.check_model("deepseek/deepseek-v4-flash").unwrap();
        p.check_model("claude-opus-5-5").unwrap();
        assert!(p.rules.iter().all(|r| r.name != "*"), "no wildcard (A8)");
        let read = p.classify("search_notes").unwrap();
        assert_eq!(read.kind, ToolKind::Read);
        assert!(read.untrusted);
        for name in [
            "create_note",
            "edit_note",
            "append_to_note",
            "capture",
            "add_under_heading",
            "memory",
        ] {
            assert_eq!(p.classify(name).unwrap().kind, ToolKind::Write, "{name}");
        }
        assert_eq!(p.rules.len(), 16);
        assert!(
            p.classify("web_search").is_none(),
            "an unlisted name is denied"
        );
        assert!(p.classify("bad name").is_none());
        assert!(p.classify("*").is_none());
    }

    #[test]
    fn sentinel_profile_is_read_only() {
        let p = Profile::parse(DAILY_WORKSPACE_SENTINEL, "daily-workspace-sentinel").unwrap();
        p.check_model("deepseek/deepseek-v4-flash").unwrap();
        assert_eq!(p.rules.len(), 10);
        assert!(p.rules.iter().all(|r| r.name != "*"));
        for rule in &p.rules {
            assert_eq!(
                p.classify(&rule.name).unwrap().kind,
                ToolKind::Read,
                "{}",
                rule.name
            );
        }
        for name in ["create_note", "edit_note", "capture", "memory"] {
            assert!(p.classify(name).is_none(), "{name} is denied");
        }
        let full = Profile::parse(DAILY_WORKSPACE, "daily-workspace").unwrap();
        for rule in &p.rules {
            assert_eq!(
                full.classify(&rule.name).unwrap().kind,
                ToolKind::Read,
                "same read tools"
            );
        }
    }
}
