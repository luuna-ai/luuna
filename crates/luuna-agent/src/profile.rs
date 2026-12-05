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
pub const BUILTIN_PROFILES: &[(&str, &str)] = &[("daily-workspace", DAILY_WORKSPACE)];

/// The built-in `daily-workspace` profile (protocol v1).
pub const DAILY_WORKSPACE: &str = r#"profile = "daily-workspace"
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

/// The providers an engine exists for.
pub const KNOWN_PROVIDERS: &[&str] = &["anthropic"];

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
                format!("provider {unknown:?} has no engine (known: anthropic)"),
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

/// Writes each built-in profile whose file is missing (mode 0600). Never overwrites.
pub fn write_builtin_profiles(dir: &Path) -> std::io::Result<()> {
    for (name, text) in BUILTIN_PROFILES {
        let path = dir.join(format!("{name}.toml"));
        if !path.exists() {
            crate::paths::write_private_file(&path, text.as_bytes())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_profile_loads_and_classifies() {
        let p = Profile::parse(DAILY_WORKSPACE, "daily-workspace").unwrap();
        assert_eq!(p.max_tool_rounds, 20);
        let read = p.classify("search_notes").unwrap();
        assert_eq!(read.kind, ToolKind::Read);
        assert!(read.untrusted);
        let write = p.classify("edit_note").unwrap();
        assert_eq!(write.kind, ToolKind::Write);
        assert!(
            write.untrusted,
            "an override keeps the rule's untrusted flag"
        );
        assert!(p.classify("bad name").is_none());
        assert!(p.classify("*").is_none());
    }
}
