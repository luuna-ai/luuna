//! Where the agent host keeps its files: `<LUUNA_DATA_DIR>/agent/`.

use std::path::{Path, PathBuf};

/// The agent host's folder and files under one runtime data folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentPaths {
    /// `<data>/agent`, mode 0700.
    pub dir: PathBuf,
    /// `<data>/agent/agent.sock`, mode 0600.
    pub socket: PathBuf,
    /// `<data>/agent/profiles/`.
    pub profiles: PathBuf,
    /// `<data>/agent/tokens.json`, mode 0600: SHA-256 hashes only.
    pub tokens: PathBuf,
    /// `<data>/agent/journal.sqlite`.
    pub journal: PathBuf,
}

impl AgentPaths {
    pub fn new(data_dir: &Path) -> Self {
        let dir = data_dir.join("agent");
        Self {
            socket: dir.join("agent.sock"),
            profiles: dir.join("profiles"),
            tokens: dir.join("tokens.json"),
            journal: dir.join("journal.sqlite"),
            dir,
        }
    }

    /// Creates the folder and the profiles folder (0700) and writes the built-in profiles that
    /// are missing. An existing profile file is never changed.
    pub fn prepare(&self) -> std::io::Result<()> {
        private_dir(&self.dir)?;
        private_dir(&self.profiles)?;
        crate::profile::write_builtin_profiles(&self.profiles)
    }
}

/// Creates `path` (and parents) and sets it to mode 0700 on Unix.
pub fn private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Writes `bytes` to `path` atomically (a temporary sibling, fsync, rename) with mode 0600.
pub fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("the file has no parent folder"))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Unique per call (not only per process), so two writers never share a temporary file.
    let unique = crate::hex(&crate::random_bytes::<8>().map_err(std::io::Error::other)?);
    let temporary = parent.join(format!(".{name}.{}.{unique}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)?;
        // The rename itself is durable only once the folder is synced.
        #[cfg(unix)]
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}
