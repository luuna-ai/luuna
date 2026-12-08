//! Startup-only agent defaults. No client settings or credentials are read here.
use std::{ffi::OsString, path::Path};

use serde::Deserialize;

use crate::StartupError;

pub(crate) const GUIDANCE: &str = "no default provider/model: set provider and model in runtime.json under LUUNA_DATA_DIR (default .luuna/runtime.json), or set LUUNA_PI_PROVIDER and LUUNA_PI_MODEL, then restart the runtime; alternatively supply provider and model per request";

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Defaults {
    provider: Option<String>,
    model: Option<String>,
}

fn normalized(value: Option<String>, limit: usize) -> Result<Option<String>, StartupError> {
    let value = value.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    if value.as_ref().is_some_and(|s| s.len() > limit) {
        return Err(StartupError(format!(
            "runtime provider/model default exceeds its supported length ({limit} bytes)"
        )));
    }
    Ok(value)
}

pub(crate) fn resolve(
    data_dir: &Path,
    var: impl Fn(&str) -> Option<OsString>,
) -> Result<(Option<String>, Option<String>), StartupError> {
    let path = data_dir.join("runtime.json");
    let defaults = match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Defaults::default(),
        Err(_) => return Err(StartupError("cannot inspect runtime.json".into())),
        Ok(metadata) => {
            if !metadata.is_file() || metadata.len() > 16 * 1024 {
                return Err(StartupError(
                    "runtime.json must be a regular file of at most 16 KiB".into(),
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o077 != 0 {
                    return Err(StartupError(
                        "runtime.json must be private (chmod 600)".into(),
                    ));
                }
            }
            let bytes = std::fs::read(&path)
                .map_err(|_| StartupError("cannot read runtime.json".into()))?;
            serde_json::from_slice::<Defaults>(&bytes).map_err(|_| {
                StartupError(
                    "runtime.json must contain only optional string keys provider and model".into(),
                )
            })?
        }
    };
    let choose = |name: &str, stored: Option<String>, limit| {
        let stored = normalized(stored, limit)?;
        let env = var(name)
            .map(|s| {
                s.into_string()
                    .map_err(|_| StartupError(format!("{name} must be valid UTF-8")))
            })
            .transpose()?;
        // An explicitly empty environment value clears the persisted default.
        match env {
            Some(value) => normalized(Some(value), limit),
            None => Ok(stored),
        }
    };
    Ok((
        choose("LUUNA_PI_PROVIDER", defaults.provider, 128)?,
        choose("LUUNA_PI_MODEL", defaults.model, 256)?,
    ))
}

pub(crate) fn ready(provider: Option<&str>, model: Option<&str>) -> bool {
    provider.is_some_and(|s| !s.trim().is_empty() && s.len() <= 128)
        && model.is_some_and(|s| !s.trim().is_empty() && s.len() <= 256)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_environment_and_empty_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runtime.json");
        std::fs::write(&path, r#"{"provider":" saved ","model":"model"}"#).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(
            resolve(dir.path(), |_| None).unwrap(),
            (Some("saved".into()), Some("model".into()))
        );
        assert_eq!(
            resolve(dir.path(), |key| (key == "LUUNA_PI_PROVIDER")
                .then(|| "env".into()))
            .unwrap()
            .0,
            Some("env".into())
        );
        assert_eq!(
            resolve(dir.path(), |key| (key == "LUUNA_PI_MODEL")
                .then(|| "  ".into()))
            .unwrap()
            .1,
            None
        );
        std::fs::write(&path, r#"{"provider":" ","model":""}"#).unwrap();
        assert_eq!(resolve(dir.path(), |_| None).unwrap(), (None, None));
        std::fs::write(&path, r#"{"token":"do not echo"}"#).unwrap();
        let error = resolve(dir.path(), |_| None).unwrap_err().to_string();
        assert!(!error.contains("do not echo"));
    }

    #[test]
    fn lengths_and_readiness() {
        assert!(normalized(Some("x".repeat(129)), 128).is_err());
        assert!(normalized(Some("x".repeat(257)), 256).is_err());
        assert!(!ready(Some("provider"), None));
        assert!(!ready(None, Some("model")));
        assert!(!ready(Some(" "), Some("model")));
        assert!(ready(Some("provider"), Some("model")));
    }
}
