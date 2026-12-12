//! A project's standing approval policy (ADR 0103): a hashed, versioned
//! record only a person writes, and the pure rules the runtime judges a plan
//! revision against. Writer scopes follow [`crate::scope_is_directory`]:
//! exact-file entries reach only themselves; directory entries may hold any
//! descendant. Directory coverage remains conservative: a rule that cannot be
//! shown to hold fails and a person approves instead.
use crate::{hash_value, scope_is_directory, DomainError};
use serde::{Deserialize, Serialize};

pub const APPROVAL_POLICY_SCHEMA: &str = "luuna-approval-policy/1";
/// The `approved_by` prefix of an approval a policy recorded; a person's
/// approval and a policy acknowledgement may not use it.
pub const POLICY_APPROVER_PREFIX: &str = "policy:";
/// The prefix of an agent identity, which may never acknowledge a policy.
pub const AGENT_PREFIX: &str = "agent:";

/// Kinds of change a policy may forbid, judged from the plan's writer paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Dependencies,
    Lockfiles,
    Migrations,
    Ci,
    Secrets,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dependencies => "dependencies",
            Self::Lockfiles => "lockfiles",
            Self::Migrations => "migrations",
            Self::Ci => "ci",
            Self::Secrets => "secrets",
        }
    }
    /// Repository-relative globs of the files this kind of change edits.
    pub fn patterns(self) -> &'static [&'static str] {
        match self {
            Self::Dependencies => &[
                "**/Cargo.toml",
                "**/package.json",
                "**/pyproject.toml",
                "**/requirements*.txt",
                "**/setup.py",
                "**/setup.cfg",
                "**/Pipfile",
                "**/go.mod",
                "**/Gemfile",
                "**/pom.xml",
                "**/build.gradle",
                "**/build.gradle.kts",
                "**/composer.json",
                "**/*.csproj",
                "**/deno.json",
            ],
            Self::Lockfiles => &[
                "**/Cargo.lock",
                "**/package-lock.json",
                "**/npm-shrinkwrap.json",
                "**/yarn.lock",
                "**/pnpm-lock.yaml",
                "**/bun.lockb",
                "**/poetry.lock",
                "**/uv.lock",
                "**/Pipfile.lock",
                "**/go.sum",
                "**/Gemfile.lock",
                "**/composer.lock",
                "**/flake.lock",
                "**/*.lock",
            ],
            Self::Migrations => &[
                "**/migrations/**",
                "**/migration/**",
                "**/migrate/**",
                "**/alembic/**",
                "**/*.sql",
            ],
            Self::Ci => &[
                ".github/**",
                ".gitlab-ci.yml",
                ".gitlab/**",
                ".circleci/**",
                ".buildkite/**",
                ".travis.yml",
                "azure-pipelines.yml",
                "**/Jenkinsfile",
            ],
            // Credential stores by name (luuna-15d2), the pre-push check's
            // list and more: never every file whose name starts with
            // `credentials`, which also names source such as
            // `credentials.rs`.
            Self::Secrets => &[
                "**/.env",
                "**/.env.*",
                "**/*.pem",
                "**/*.key",
                "**/*.p12",
                "**/*.pfx",
                "**/*.jks",
                "**/*.keystore",
                "**/*.ppk",
                "**/*.kdbx",
                "**/id_rsa*",
                "**/id_dsa*",
                "**/id_ecdsa*",
                "**/id_ed25519*",
                "**/credentials",
                "**/credentials.json",
                "**/credentials.toml",
                "**/credentials.yaml",
                "**/credentials.yml",
                "**/credentials.xml",
                "**/credentials.ini",
                "**/credentials.env",
                "**/.credentials*",
                "**/.git-credentials",
                "**/auth.json",
                "**/secrets.json",
                "**/secrets.toml",
                "**/secrets.yaml",
                "**/secrets.yml",
                "**/secrets/**",
                "**/.aws/**",
                "**/.ssh/**",
                "**/.npmrc",
                "**/.netrc",
                "**/_netrc",
                "**/.pypirc",
                "**/.htpasswd",
                "**/.pgpass",
            ],
        }
    }
}

/// The policy body a person writes (`schemas/approval-policy.schema.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalPolicy {
    pub schema: String,
    pub repositories: Vec<String>,
    pub allowed_paths: Vec<String>,
    pub forbidden_paths: Vec<String>,
    pub max_cost_usd: f64,
    pub max_attempts: u32,
    pub max_workers: u32,
    pub max_repairs: u32,
    pub forbid: Vec<ChangeKind>,
    pub require_passing_baseline: bool,
    /// RFC 3339; the runtime parses and compares it.
    pub expires_at: String,
}

impl ApprovalPolicy {
    /// Shape checks; the expiry's format is checked by the runtime's clock.
    pub fn validate(&self) -> Result<(), DomainError> {
        let invalid = |m: &str| Err(DomainError::Invalid(format!("approval policy: {m}")));
        if self.schema != APPROVAL_POLICY_SCHEMA {
            return invalid("schema must be luuna-approval-policy/1");
        }
        if self.repositories.is_empty() || self.repositories.len() > 64 {
            return invalid("repositories must list 1 to 64 repository ids");
        }
        if self.repositories.iter().any(|r| {
            r.is_empty()
                || r.len() > 128
                || !r
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        }) {
            return invalid("a repository id is not valid");
        }
        if self.allowed_paths.is_empty() {
            return invalid("allowed_paths must list at least one glob");
        }
        for glob in self.allowed_paths.iter().chain(&self.forbidden_paths) {
            if !valid_glob(glob) {
                return invalid(&format!(
                    "path glob {glob:?} is not a repository-relative glob"
                ));
            }
        }
        if self.allowed_paths.len() + self.forbidden_paths.len() > 512 {
            return invalid("too many path globs");
        }
        if !self.max_cost_usd.is_finite() || self.max_cost_usd <= 0.0 {
            return invalid("max_cost_usd must be a positive number");
        }
        if self.max_attempts == 0 || self.max_workers == 0 {
            return invalid("max_attempts and max_workers must be at least 1");
        }
        let unique = |items: &[String]| {
            items
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == items.len()
        };
        if !unique(&self.repositories)
            || !unique(&self.allowed_paths)
            || !unique(&self.forbidden_paths)
        {
            return invalid("repositories and path globs must not repeat");
        }
        if self.expires_at.is_empty() || self.expires_at.len() > 64 {
            return invalid("expires_at must be an RFC 3339 time");
        }
        Ok(())
    }

    /// Why the policy forbids a change to the repository file `path`: each
    /// forbidden glob it matches, and each forbidden kind with the first of
    /// its patterns it matches. Empty when the policy allows the change.
    pub fn forbids(&self, path: &str) -> Vec<String> {
        let mut reasons: Vec<String> = self
            .forbidden_paths
            .iter()
            .filter(|glob| glob_matches(glob, path))
            .map(|glob| format!("forbidden_paths {glob}"))
            .collect();
        for kind in &self.forbid {
            if let Some(glob) = kind.patterns().iter().find(|g| glob_matches(g, path)) {
                reasons.push(format!("forbid {} ({glob})", kind.as_str()));
            }
        }
        reasons
    }

    /// The policy's content identity (`sha256:`), over its canonical JSON.
    pub fn hash(&self) -> Result<String, DomainError> {
        hash_value(&serde_json::to_value(self)?)
    }
}

/// One stored revision of a project's policy. `policy: None` records that a
/// person cleared it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalPolicyRecord {
    pub project_id: String,
    pub revision: u64,
    pub hash: Option<String>,
    pub policy: Option<ApprovalPolicy>,
    pub acknowledged_by: String,
    pub updated_at: String,
}

/// A name that may acknowledge a policy: a person's, never an agent's or a
/// policy's identity.
pub fn valid_policy_acknowledgement(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && name.len() <= 200
        && !name.chars().any(char::is_control)
        && !trimmed.to_ascii_lowercase().starts_with(AGENT_PREFIX)
        && !trimmed
            .to_ascii_lowercase()
            .starts_with(POLICY_APPROVER_PREFIX)
}

/// The result of one rule for one plan revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyRuleResult {
    pub rule: String,
    pub passed: bool,
    pub detail: String,
}

/// Who recorded an approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApproverKind {
    Human,
    Policy,
}

fn valid_glob(glob: &str) -> bool {
    !glob.is_empty()
        && glob.len() <= 512
        && !glob.starts_with('/')
        && !glob.contains('\\')
        && !glob.contains('\0')
        && glob
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "..")
}

fn segments(path: &str) -> Vec<&str> {
    if path == "." {
        Vec::new()
    } else {
        path.split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .collect()
    }
}

/// `*` and `?` within one path segment.
fn segment_matches(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern.first(), name.first()) {
        (None, None) => true,
        (Some(b'*'), _) => {
            segment_matches(&pattern[1..], name)
                || (!name.is_empty() && segment_matches(pattern, &name[1..]))
        }
        (Some(b'?'), Some(_)) => segment_matches(&pattern[1..], &name[1..]),
        (Some(p), Some(n)) if p == n => segment_matches(&pattern[1..], &name[1..]),
        _ => false,
    }
}

fn full(glob: &[&str], path: &[&str]) -> bool {
    match glob.first() {
        None => path.is_empty(),
        Some(&"**") => full(&glob[1..], path) || (!path.is_empty() && full(glob, &path[1..])),
        Some(segment) => {
            !path.is_empty()
                && segment_matches(segment.as_bytes(), path[0].as_bytes())
                && full(&glob[1..], &path[1..])
        }
    }
}

/// Whether `glob` matches the repository-relative `path` exactly. `**` is any
/// number of segments, `*` and `?` stay within one segment.
pub fn glob_matches(glob: &str, path: &str) -> bool {
    full(&segments(glob), &segments(path))
}

/// Whether `glob` matches everything a writer may touch in a scope entry.
/// Exact-file entries need only an exact glob match; directories need coverage
/// of the entry itself and every descendant (conservatively probed below).
pub fn glob_covers(glob: &str, prefix: &str) -> bool {
    if !scope_is_directory(prefix) {
        return glob_matches(glob, prefix);
    }
    let probe = |extra: &[&str]| {
        let mut path = segments(prefix);
        path.extend_from_slice(extra);
        full(&segments(glob), &path)
    };
    probe(&[]) && probe(&["\u{1}"]) && probe(&["\u{1}", "\u{1}", "\u{1}"])
}

/// Whether a writer limited to a scope entry could touch a file `glob`
/// matches. Exact-file entries test only the entry and its ancestors (retaining
/// forbidden-ancestor protections). Directory entries also test `existing`
/// paths under the entry and fixed glob locations inside it. The whole
/// repository (`.`) touches every glob. Entry types never depend on existence.
pub fn glob_touches(glob: &str, prefix: &str, existing: &[String]) -> bool {
    let pattern = segments(glob);
    let path = segments(prefix);
    if path.is_empty() {
        return true;
    }
    if (1..=path.len()).any(|n| full(&pattern, &path[..n])) {
        return true;
    }
    // An exact-file scope cannot reach descendants, even if the filesystem
    // happens to contain a directory with that name. Keep ancestor protections.
    if !scope_is_directory(prefix) {
        return false;
    }
    if existing.iter().any(|file| glob_matches(glob, file)) {
        return true;
    }
    // The literal leading segments of the glob lie at or under the prefix.
    let literal: Vec<&str> = pattern
        .iter()
        .take_while(|s| !s.contains(['*', '?']))
        .copied()
        .collect();
    literal.len() > path.len() && literal[..path.len()] == path[..]
}

/// Whether `text` names the repository file `path` (luuna-15d2): its file
/// name appears as a word of its own, ASCII case ignored, alone or at the end
/// of any path. "Add the dependency to Cargo.toml" names `crates/x/Cargo.toml`;
/// "update the cargo docs" and "Cargo.tomlx" do not. Erring toward a match
/// leaves the plan for a person, never approves more.
pub fn text_names_file(text: &str, path: &str) -> bool {
    let text = text.to_ascii_lowercase();
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    if name.is_empty() {
        return false;
    }
    let part_of_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
    text.match_indices(&name).any(|(start, _)| {
        let before_ends = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !part_of_name(c));
        let rest = &text[start + name.len()..];
        // A full stop after the name still ends the word: "edit Cargo.toml."
        let rest = rest.strip_prefix('.').unwrap_or(rest);
        before_ends && rest.chars().next().is_none_or(|c| !part_of_name(c))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_segments() {
        assert!(glob_matches("src/**", "src"));
        assert!(glob_matches("src/**", "src/a/b.rs"));
        assert!(glob_matches("**/Cargo.toml", "Cargo.toml"));
        assert!(glob_matches("**/Cargo.toml", "crates/x/Cargo.toml"));
        assert!(!glob_matches("src/*.rs", "src/a/b.rs"));
        assert!(glob_matches("src/*.rs", "src/b.rs"));
        assert!(glob_matches("**/.env.*", "app/.env.local"));
    }

    #[test]
    fn file_coverage_matches_writer_authority() {
        assert!(glob_covers("README.md", "README.md"));
        for outside in ["README.md/anything", "README.md.backup", "other.md", "."] {
            assert!(!glob_covers("README.md", outside), "{outside}");
        }
        assert!(glob_covers("src/*.rs", "src/new.rs"));
        assert!(!glob_covers("src/*.rs", "src"));
        assert!(!glob_touches("README.md/**/secret", "README.md", &[]));
        assert!(!glob_touches(
            "**/secret",
            "README.md",
            &["README.md/secret".into()]
        ));
        assert!(glob_touches("README.md", "README.md", &[]));
        assert!(glob_touches("src", "src/main.rs", &[]));
    }

    #[test]
    fn covers_needs_every_descendant() {
        assert!(glob_covers("src/**", "src"));
        assert!(glob_covers("**", "."));
        assert!(glob_covers("src/**", "src/main.py"));
        assert!(!glob_covers("src/*", "src"));
        assert!(!glob_covers("src/**", "."));
        assert!(!glob_covers("lib/**", "src"));
    }

    #[test]
    fn touches_is_conservative() {
        assert!(glob_touches("**/Cargo.toml", ".", &[]));
        assert!(!glob_touches("**/Cargo.toml", "src", &[]));
        assert!(glob_touches(
            "**/Cargo.toml",
            "crates",
            &["crates/x/Cargo.toml".into()]
        ));
        assert!(glob_touches(".github/**", ".github/workflows", &[]));
        assert!(glob_touches("src/secret/**", "src", &[]));
        assert!(glob_touches("**/migrations/**", "db/migrations/x", &[]));
        assert!(!glob_touches("docs/**", "src", &[]));
    }

    fn secrets(path: &str) -> bool {
        ChangeKind::Secrets
            .patterns()
            .iter()
            .any(|glob| glob_matches(glob, path))
    }

    #[test]
    fn secrets_are_credential_stores_not_source_named_credentials() {
        // luuna-15d2: a Rust module is not a credential store.
        for source in [
            "crates/luuna-tui/src/credentials.rs",
            "src/credentials_test.go",
            "lib/credentials.py",
            "docs/credentials.md",
            "src/secrets.rs",
        ] {
            assert!(!secrets(source), "{source}");
        }
        for store in [
            ".env",
            "app/.env.local",
            "config/credentials",
            "config/credentials.json",
            "config/credentials.toml",
            "deploy/credentials.yaml",
            ".claude/.credentials.json",
            "home/.git-credentials",
            "auth.json",
            "codex/auth.json",
            "config/secrets.yml",
            "secrets/token.txt",
            "tls/server.pem",
            "keys/id_ed25519",
            "keys/id_ecdsa.pub",
            "home/.aws/config",
            "home/.ssh/known_hosts",
            ".npmrc",
            ".pypirc",
            "store/app.keystore",
        ] {
            assert!(secrets(store), "{store}");
        }
    }

    #[test]
    fn a_file_is_named_by_its_name_as_a_word() {
        let path = "crates/luuna-tui/Cargo.toml";
        for text in [
            "Add the dependency to Cargo.toml",
            "add `cargo.toml` entry",
            "crates/luuna-tui/Cargo.toml gains a feature",
            "edit Cargo.toml.",
            "(Cargo.toml)",
            "Cargo.toml",
        ] {
            assert!(text_names_file(text, path), "{text}");
        }
        for text in [
            "update the cargo docs",
            "Cargo.tomlx stays",
            "MyCargo.toml",
            "Cargo.toml.bak is a backup",
            "",
        ] {
            assert!(!text_names_file(text, path), "{text}");
        }
        assert!(!text_names_file("anything", ""));
    }

    #[test]
    fn forbids_names_each_glob_and_kind() {
        let policy = ApprovalPolicy {
            schema: APPROVAL_POLICY_SCHEMA.into(),
            repositories: vec!["app".into()],
            allowed_paths: vec!["**".into()],
            forbidden_paths: vec!["vendor/**".into()],
            max_cost_usd: 1.0,
            max_attempts: 1,
            max_workers: 1,
            max_repairs: 0,
            forbid: vec![ChangeKind::Dependencies, ChangeKind::Secrets],
            require_passing_baseline: false,
            expires_at: "2100-01-01T00:00:00Z".into(),
        };
        assert_eq!(
            policy.forbids("crates/x/Cargo.toml"),
            vec!["forbid dependencies (**/Cargo.toml)".to_owned()]
        );
        assert_eq!(
            policy.forbids("vendor/.env"),
            vec![
                "forbidden_paths vendor/**".to_owned(),
                "forbid secrets (**/.env)".to_owned()
            ]
        );
        assert!(policy.forbids("crates/x/src/credentials.rs").is_empty());
        assert!(policy.forbids("Cargo.lock").is_empty());
    }

    #[test]
    fn acknowledgement_is_a_person() {
        assert!(valid_policy_acknowledgement("Ada Lovelace"));
        assert!(!valid_policy_acknowledgement(""));
        assert!(!valid_policy_acknowledgement("  "));
        assert!(!valid_policy_acknowledgement("agent:claude"));
        assert!(!valid_policy_acknowledgement("Policy:abc"));
    }
}
