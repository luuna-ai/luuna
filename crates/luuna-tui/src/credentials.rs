//! Provider and GitHub credentials for the local runtime (ADR 0070).
//!
//! Each credential is found in this order, and the first that has a value
//! wins: the process environment, the operating system's keychain (macOS
//! Keychain through `security`, the freedesktop Secret Service through
//! `secret-tool`), then Luuna's private settings file (owner-only, outside
//! every repository). `lu init` asks only when none of them has a provider
//! key. Values are never printed, logged or written under a work tree, and
//! subscription tokens of other tools (Claude.ai, Codex) are never read.
use std::{
    collections::BTreeMap,
    io::{self, Write},
    process::{Command, Stdio},
};

/// Keychain service name for every Luuna credential.
const SERVICE: &str = "luuna";
/// Settings entry listing the names held in the keychain (names only).
pub const KEYCHAIN_NAMES: &str = "LUUNA_KEYCHAIN_NAMES";

/// Provider credentials the runtime passes to Pi, plus the GitHub token
/// publication uses.
pub const NAMES: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "MISTRAL_API_KEY",
    "GROQ_API_KEY",
    "XAI_API_KEY",
    "OPENROUTER_API_KEY",
    "LUUNA_GITHUB_TOKEN",
];

/// Where a credential's value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Environment,
    Keychain,
    Settings,
    Missing,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Environment => "environment",
            Source::Keychain => "keychain",
            Source::Settings => "private settings file",
            Source::Missing => "not set",
        }
    }
}

/// A secret store of the operating system.
pub trait Keychain {
    fn name(&self) -> &'static str;
    fn get(&self, account: &str) -> Option<String>;
    fn set(&self, account: &str, value: &str) -> io::Result<()>;
    fn remove(&self, account: &str) -> io::Result<()>;
}

/// The keychain of this machine, unless `LUUNA_KEYCHAIN=off` or none is
/// available (Windows, or Linux without `secret-tool`).
pub fn system() -> Option<Box<dyn Keychain>> {
    if std::env::var("LUUNA_KEYCHAIN").is_ok_and(|v| v.eq_ignore_ascii_case("off")) {
        return None;
    }
    if cfg!(target_os = "macos") && on_path("security") {
        return Some(Box::new(MacKeychain));
    }
    if cfg!(all(unix, not(target_os = "macos"))) && on_path("secret-tool") {
        return Some(Box::new(SecretService));
    }
    None
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|directory| directory.join(program).is_file())
    })
}

/// Runs `program` with `input` on stdin; the secret never appears on a
/// command line, where other users could read it.
fn run(program: &str, args: &[&str], input: Option<&str>) -> io::Result<std::process::Output> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin.write_all(text.as_bytes())?;
    }
    child.wait_with_output()
}

/// A value safe to hand to a keychain tool: visible ASCII, no quotes or
/// backslashes, at most 4 KiB. Provider keys and tokens always are.
fn plain(value: &str) -> io::Result<()> {
    if value.is_empty()
        || value.len() > 4096
        || !value
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\'' && b != b'\\')
    {
        return Err(io::Error::other(
            "A credential must be visible ASCII without spaces, quotes or backslashes",
        ));
    }
    Ok(())
}

struct MacKeychain;
impl Keychain for MacKeychain {
    fn name(&self) -> &'static str {
        "macOS Keychain"
    }
    fn get(&self, account: &str) -> Option<String> {
        let output = run(
            "security",
            &["find-generic-password", "-s", SERVICE, "-a", account, "-w"],
            None,
        )
        .ok()?;
        let value = String::from_utf8(output.stdout).ok()?.trim_end().to_owned();
        (output.status.success() && !value.is_empty()).then_some(value)
    }
    fn set(&self, account: &str, value: &str) -> io::Result<()> {
        plain(value)?;
        // `security -i` reads the command from stdin, keeping the value off argv.
        let command = format!("add-generic-password -U -s {SERVICE} -a {account} -w \"{value}\"\n");
        let output = run("security", &["-i"], Some(&command))?;
        if !output.status.success() || self.get(account).as_deref() != Some(value) {
            return Err(io::Error::other(
                "The macOS Keychain refused the credential",
            ));
        }
        Ok(())
    }
    fn remove(&self, account: &str) -> io::Result<()> {
        // An exit status alone cannot tell "not there" from "not removed":
        // success means the credential is gone afterwards.
        run(
            "security",
            &["delete-generic-password", "-s", SERVICE, "-a", account],
            None,
        )?;
        if self.get(account).is_some() {
            return Err(io::Error::other(
                "The macOS Keychain did not remove the credential; it is still saved there",
            ));
        }
        Ok(())
    }
}

struct SecretService;
impl Keychain for SecretService {
    fn name(&self) -> &'static str {
        "Secret Service"
    }
    fn get(&self, account: &str) -> Option<String> {
        let output = run(
            "secret-tool",
            &["lookup", "service", SERVICE, "account", account],
            None,
        )
        .ok()?;
        let value = String::from_utf8(output.stdout).ok()?.trim_end().to_owned();
        (output.status.success() && !value.is_empty()).then_some(value)
    }
    fn set(&self, account: &str, value: &str) -> io::Result<()> {
        plain(value)?;
        let label = format!("Luuna {account}");
        let output = run(
            "secret-tool",
            &[
                "store", "--label", &label, "service", SERVICE, "account", account,
            ],
            Some(value),
        )?;
        if !output.status.success() || self.get(account).as_deref() != Some(value) {
            return Err(io::Error::other(
                "The Secret Service refused the credential",
            ));
        }
        Ok(())
    }
    fn remove(&self, account: &str) -> io::Result<()> {
        // An exit status alone cannot tell "not there" from "not removed":
        // success means the credential is gone afterwards.
        run(
            "secret-tool",
            &["clear", "service", SERVICE, "account", account],
            None,
        )?;
        if self.get(account).is_some() {
            return Err(io::Error::other(
                "The Secret Service did not remove the credential; it is still saved there",
            ));
        }
        Ok(())
    }
}

/// Names the settings record as held in the keychain.
pub fn keychain_names(vars: &BTreeMap<String, String>) -> Vec<String> {
    vars.get(KEYCHAIN_NAMES)
        .map(|names| {
            names
                .split(',')
                .filter(|name| NAMES.contains(name))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn set_keychain_names(vars: &mut BTreeMap<String, String>, names: Vec<String>) {
    let mut names = names;
    names.sort();
    names.dedup();
    if names.is_empty() {
        vars.remove(KEYCHAIN_NAMES);
    } else {
        vars.insert(KEYCHAIN_NAMES.into(), names.join(","));
    }
}

/// Where `name` is found, in chain order.
pub fn source(
    name: &str,
    env: &dyn Fn(&str) -> Option<String>,
    vars: &BTreeMap<String, String>,
    keychain: Option<&dyn Keychain>,
) -> Source {
    if env(name).is_some_and(|v| !v.trim().is_empty()) {
        return Source::Environment;
    }
    if let Some(keychain) = keychain {
        if keychain_names(vars).iter().any(|n| n == name) && keychain.get(name).is_some() {
            return Source::Keychain;
        }
    }
    if vars.get(name).is_some_and(|v| !v.trim().is_empty()) {
        return Source::Settings;
    }
    Source::Missing
}

/// The keychain credentials the settings list, for a runtime about to start:
/// only those the environment does not set. They override the settings file,
/// the same precedence `source()` reports.
pub fn from_keychain(
    env: &dyn Fn(&str) -> Option<String>,
    vars: &BTreeMap<String, String>,
    keychain: Option<&dyn Keychain>,
) -> BTreeMap<String, String> {
    let Some(keychain) = keychain else {
        return BTreeMap::new();
    };
    keychain_names(vars)
        .into_iter()
        .filter(|name| env(name).is_none_or(|v| v.trim().is_empty()))
        .filter_map(|name| keychain.get(&name).map(|value| (name, value)))
        .collect()
}

/// Saves `value` for `name`: in the keychain when there is one, otherwise in
/// the settings file. Returns where it went. The caller saves `vars`.
pub fn store(
    name: &str,
    value: &str,
    vars: &mut BTreeMap<String, String>,
    keychain: Option<&dyn Keychain>,
) -> io::Result<Source> {
    if !NAMES.contains(&name) {
        return Err(io::Error::other(format!(
            "{name} is not a credential Luuna keeps; use one of {}",
            NAMES.join(", ")
        )));
    }
    let value = value.trim();
    plain(value)?;
    if let Some(keychain) = keychain {
        if keychain.set(name, value).is_ok() {
            vars.remove(name);
            let mut names = keychain_names(vars);
            names.push(name.to_owned());
            set_keychain_names(vars, names);
            return Ok(Source::Keychain);
        }
    }
    if keychain_names(vars).iter().any(|n| n == name) {
        // A value already in the keychain would keep winning over the file.
        return Err(io::Error::other(format!(
            "{name} is saved in the keychain, which cannot be written now; \
             make the keychain available and try again, or run `lu auth remove {name}` there first"
        )));
    }
    vars.insert(name.to_owned(), value.to_owned());
    Ok(Source::Settings)
}

/// Forgets `name` in the keychain and the settings file. The caller saves `vars`.
pub fn forget(
    name: &str,
    vars: &mut BTreeMap<String, String>,
    keychain: Option<&dyn Keychain>,
) -> io::Result<()> {
    if !NAMES.contains(&name) {
        return Err(io::Error::other(format!(
            "{name} is not a credential Luuna keeps"
        )));
    }
    let mut names = keychain_names(vars);
    if names.iter().any(|n| n == name) {
        let Some(keychain) = keychain else {
            // Keep the marker, or the secret would stay in the keychain unnamed.
            return Err(io::Error::other(format!(
                "{name} is saved in the keychain, which is off or unavailable; \
                 run `lu auth remove {name}` again with the keychain available"
            )));
        };
        keychain.remove(name)?;
        names.retain(|n| n != name);
        set_keychain_names(vars, names);
    }
    vars.remove(name);
    Ok(())
}

/// The `lu auth status` table: each credential and where it comes from,
/// never a value.
pub fn status(
    env: &dyn Fn(&str) -> Option<String>,
    vars: &BTreeMap<String, String>,
    keychain: Option<&dyn Keychain>,
) -> Vec<(&'static str, Source)> {
    let mut rows = vec![("LUUNA_API_TOKEN", token_source(env, vars))];
    rows.extend(
        NAMES
            .iter()
            .map(|name| (*name, source(name, env, vars, keychain))),
    );
    rows
}

fn token_source(env: &dyn Fn(&str) -> Option<String>, vars: &BTreeMap<String, String>) -> Source {
    if env("LUUNA_API_TOKEN").is_some_and(|v| !v.trim().is_empty()) {
        Source::Environment
    } else if vars.contains_key("LUUNA_API_TOKEN") {
        Source::Settings
    } else {
        Source::Missing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Fake(RefCell<BTreeMap<String, String>>, bool);
    impl Keychain for Fake {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn get(&self, account: &str) -> Option<String> {
            self.0.borrow().get(account).cloned()
        }
        fn set(&self, account: &str, value: &str) -> io::Result<()> {
            if self.1 {
                return Err(io::Error::other("locked"));
            }
            self.0.borrow_mut().insert(account.into(), value.into());
            Ok(())
        }
        fn remove(&self, account: &str) -> io::Result<()> {
            self.0.borrow_mut().remove(account);
            Ok(())
        }
    }

    fn none(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn a_stored_key_goes_to_the_keychain_and_never_to_the_settings_file() {
        let keychain = Fake::default();
        let mut vars = BTreeMap::new();
        let at = store(
            "OPENROUTER_API_KEY",
            " sk-or-1 \n",
            &mut vars,
            Some(&keychain),
        )
        .unwrap();
        assert_eq!(at, Source::Keychain);
        assert!(!vars.contains_key("OPENROUTER_API_KEY"));
        assert_eq!(vars[KEYCHAIN_NAMES], "OPENROUTER_API_KEY");
        assert_eq!(
            keychain.get("OPENROUTER_API_KEY").as_deref(),
            Some("sk-or-1")
        );
        assert_eq!(
            source("OPENROUTER_API_KEY", &none, &vars, Some(&keychain)),
            Source::Keychain
        );
        let runtime = from_keychain(&none, &vars, Some(&keychain));
        assert_eq!(runtime["OPENROUTER_API_KEY"], "sk-or-1");
    }

    #[test]
    fn without_a_usable_keychain_the_settings_file_is_the_fallback() {
        let mut vars = BTreeMap::new();
        assert_eq!(
            store("ANTHROPIC_API_KEY", "sk-ant-1", &mut vars, None).unwrap(),
            Source::Settings
        );
        let locked = Fake(RefCell::default(), true);
        assert_eq!(
            store("OPENAI_API_KEY", "sk-1", &mut vars, Some(&locked)).unwrap(),
            Source::Settings
        );
        assert_eq!(vars["ANTHROPIC_API_KEY"], "sk-ant-1");
        assert_eq!(
            source("OPENAI_API_KEY", &none, &vars, Some(&locked)),
            Source::Settings
        );
        assert!(!vars.contains_key(KEYCHAIN_NAMES));
    }

    #[test]
    fn the_environment_wins_and_is_never_overridden() {
        let keychain = Fake::default();
        let mut vars = BTreeMap::new();
        store("OPENROUTER_API_KEY", "saved", &mut vars, Some(&keychain)).unwrap();
        let env = |name: &str| (name == "OPENROUTER_API_KEY").then(|| "exported".to_owned());
        assert_eq!(
            source("OPENROUTER_API_KEY", &env, &vars, Some(&keychain)),
            Source::Environment
        );
        assert!(from_keychain(&env, &vars, Some(&keychain)).is_empty());
    }

    #[test]
    fn unknown_names_and_unsafe_values_are_refused() {
        let mut vars = BTreeMap::new();
        assert!(store("CLAUDE_CODE_OAUTH_TOKEN", "x", &mut vars, None).is_err());
        assert!(store("OPENAI_API_KEY", "has space", &mut vars, None).is_err());
        assert!(store("OPENAI_API_KEY", "quo\"te", &mut vars, None).is_err());
        assert!(store("OPENAI_API_KEY", "", &mut vars, None).is_err());
        assert!(vars.is_empty());
    }

    #[test]
    fn forgetting_removes_the_key_everywhere() {
        let keychain = Fake::default();
        let mut vars = BTreeMap::new();
        store("OPENROUTER_API_KEY", "sk-or-1", &mut vars, Some(&keychain)).unwrap();
        vars.insert("GROQ_API_KEY".into(), "gsk".into());
        forget("OPENROUTER_API_KEY", &mut vars, Some(&keychain)).unwrap();
        forget("GROQ_API_KEY", &mut vars, Some(&keychain)).unwrap();
        assert!(vars.is_empty());
        assert!(keychain.get("OPENROUTER_API_KEY").is_none());
    }

    #[test]
    fn a_key_in_the_keychain_is_never_shadowed_or_orphaned() {
        let keychain = Fake::default();
        let mut vars = BTreeMap::new();
        store(
            "OPENROUTER_API_KEY",
            "in-keychain",
            &mut vars,
            Some(&keychain),
        )
        .unwrap();
        // The keychain cannot be written now: no silent file copy that the keychain would shadow.
        let locked = Fake(RefCell::new(keychain.0.borrow().clone()), true);
        assert!(store("OPENROUTER_API_KEY", "newer", &mut vars, Some(&locked)).is_err());
        assert!(store("OPENROUTER_API_KEY", "newer", &mut vars, None).is_err());
        assert!(!vars.contains_key("OPENROUTER_API_KEY"));
        // An older file value never wins over the keychain at startup either.
        vars.insert("OPENROUTER_API_KEY".into(), "stale".into());
        assert_eq!(
            source("OPENROUTER_API_KEY", &none, &vars, Some(&keychain)),
            Source::Keychain
        );
        assert_eq!(
            from_keychain(&none, &vars, Some(&keychain))["OPENROUTER_API_KEY"],
            "in-keychain"
        );
        // Removal without the keychain keeps the marker so a later removal can delete it.
        assert!(forget("OPENROUTER_API_KEY", &mut vars, None).is_err());
        assert_eq!(vars[KEYCHAIN_NAMES], "OPENROUTER_API_KEY");
        forget("OPENROUTER_API_KEY", &mut vars, Some(&keychain)).unwrap();
        assert!(keychain.get("OPENROUTER_API_KEY").is_none());
        assert!(vars.is_empty());
    }

    #[test]
    fn status_names_every_credential_and_its_source_only() {
        let keychain = Fake::default();
        let mut vars = BTreeMap::from([("LUUNA_API_TOKEN".to_owned(), "t".repeat(64))]);
        store("OPENROUTER_API_KEY", "sk-or-1", &mut vars, Some(&keychain)).unwrap();
        let rows = status(&none, &vars, Some(&keychain));
        assert_eq!(rows[0], ("LUUNA_API_TOKEN", Source::Settings));
        assert!(rows.contains(&("OPENROUTER_API_KEY", Source::Keychain)));
        assert!(rows.contains(&("LUUNA_GITHUB_TOKEN", Source::Missing)));
        assert_eq!(rows.len(), NAMES.len() + 1);
    }
}
