//! Per-app tokens. `lu agent token <profile>` mints 32 random bytes (64 hex characters) and only
//! their SHA-256 is stored, in `<data>/agent/tokens.json` (mode 0600). Minting again replaces the
//! profile's token. The runtime re-reads the file on every `hello`, so a new token works at once
//! and a replaced one stops working at once. The admin `LUUNA_API_TOKEN` is never an app token.

use crate::{AgentError, Code};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Default, Serialize, Deserialize)]
struct TokenFile {
    version: u32,
    /// Profile name to its token's record.
    profiles: BTreeMap<String, TokenRecord>,
}

#[derive(Debug, Serialize, Deserialize)]
struct TokenRecord {
    /// Lowercase hex SHA-256 of the token's text.
    sha256: String,
    minted_at: String,
}

fn read(path: &Path) -> Result<TokenFile, AgentError> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
            AgentError::internal(format!("{} is not a token file: {error}", path.display()))
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(TokenFile {
            version: 1,
            ..TokenFile::default()
        }),
        Err(error) => Err(AgentError::internal(format!(
            "cannot read {}: {error}",
            path.display()
        ))),
    }
}

/// Mints a new token for `profile`, replacing its old one, and returns it. Only its hash is kept.
pub fn mint(path: &Path, profile: &str) -> Result<String, AgentError> {
    if !crate::profile::valid_profile_name(profile) {
        return Err(AgentError::new(
            Code::ProfileInvalid,
            format!("{profile:?} is not a valid profile name"),
        ));
    }
    let token = crate::hex(&crate::random_bytes::<32>()?);
    // Read-modify-write under an exclusive lock, so two mints at once cannot lose one.
    let _lock = lock(path)?;
    let mut file = read(path)?;
    file.version = 1;
    file.profiles.insert(
        profile.to_string(),
        TokenRecord {
            sha256: crate::sha256_hex(token.as_bytes()),
            minted_at: crate::now(),
        },
    );
    let bytes = serde_json::to_vec_pretty(&file)
        .map_err(|error| AgentError::internal(error.to_string()))?;
    crate::paths::write_private_file(path, &bytes).map_err(|error| {
        AgentError::internal(format!("cannot write {}: {error}", path.display()))
    })?;
    Ok(token)
}

/// An exclusive advisory lock on `<tokens file>.lock`, held until dropped (the operating system
/// releases it if the process dies).
struct Lock(#[allow(dead_code)] std::fs::File);

fn lock(path: &Path) -> Result<Lock, AgentError> {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let lock_path = std::path::PathBuf::from(name);
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&lock_path).map_err(|error| {
        AgentError::internal(format!("cannot open {}: {error}", lock_path.display()))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        loop {
            // SAFETY: the descriptor is open for the call's duration.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                break;
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(AgentError::internal(format!(
                    "cannot lock {}: {error}",
                    lock_path.display()
                )));
            }
        }
    }
    Ok(Lock(file))
}

/// The profile `token` belongs to, or None. Compares hashes in constant time and checks every
/// entry, so timing does not reveal which profile matched.
pub fn verify(path: &Path, token: &str) -> Result<Option<String>, AgentError> {
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let presented = crate::sha256_hex(token.as_bytes());
    let file = read(path)?;
    let mut found = None;
    for (profile, record) in &file.profiles {
        if constant_time_eq(presented.as_bytes(), record.sha256.as_bytes()) {
            found = Some(profile.clone());
        }
    }
    Ok(found)
}

/// Equal-length byte comparison whose time does not depend on where the inputs differ.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_mints_keep_every_profile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tokens.json");
        let minted: Vec<(String, String)> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..16)
                .map(|i| {
                    let path = path.clone();
                    scope.spawn(move || {
                        let profile = format!("app-{i}");
                        let token = mint(&path, &profile).unwrap();
                        (profile, token)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for (profile, token) in minted {
            assert_eq!(
                verify(&path, &token).unwrap().as_deref(),
                Some(profile.as_str()),
                "a concurrent mint lost {profile}"
            );
        }
    }

    #[test]
    fn mint_stores_only_the_hash_and_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tokens.json");
        let first = mint(&path, "daily-workspace").unwrap();
        assert_eq!(first.len(), 64);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains(&first));
        assert!(text.contains(&crate::sha256_hex(first.as_bytes())));
        assert_eq!(
            verify(&path, &first).unwrap().as_deref(),
            Some("daily-workspace")
        );
        let second = mint(&path, "daily-workspace").unwrap();
        assert_eq!(
            verify(&path, &first).unwrap(),
            None,
            "minting again replaces"
        );
        assert_eq!(
            verify(&path, &second).unwrap().as_deref(),
            Some("daily-workspace")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
