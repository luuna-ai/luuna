//! Replacing a store file atomically (ADR 0090).
//!
//! [`write_atomic`] writes `<name>.tmp.<16 hex>` in the target's folder,
//! created exclusively with mode 0600, gives it the old file's permission
//! bits when the target exists, syncs it, and renames it over the target.
//! Readers therefore see the old file or the new one, never a part, and a
//! crash after the rename keeps the new content. The temporary file is
//! removed on any failure. On Windows the rename is retried for a short
//! while when another process has the target open.

use std::fmt;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The step of [`write_atomic`] that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteStep {
    /// Reading the target's metadata.
    Stat,
    /// Creating the temporary file.
    Create,
    /// Writing or syncing the temporary file.
    Write,
    /// Copying the target's permission bits to the temporary file.
    Chmod,
    /// Renaming the temporary file over the target.
    Rename,
}

impl WriteStep {
    /// A short verb for messages: `stat`, `create`, `write`, `chmod`,
    /// `rename`.
    pub fn verb(self) -> &'static str {
        match self {
            Self::Stat => "stat",
            Self::Create => "create",
            Self::Write => "write",
            Self::Chmod => "chmod",
            Self::Rename => "rename",
        }
    }
}

/// Why [`write_atomic`] failed. The target is unchanged.
#[derive(Debug)]
pub struct WriteError {
    pub step: WriteStep,
    /// The file the step acted on: the target for `Stat`, otherwise the
    /// temporary file.
    pub path: PathBuf,
    pub target: PathBuf,
    pub source: io::Error,
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.step {
            WriteStep::Rename => write!(
                f,
                "rename {} {}: {}",
                self.path.display(),
                self.target.display(),
                self.source
            ),
            step => write!(
                f,
                "{} {}: {}",
                step.verb(),
                self.path.display(),
                self.source
            ),
        }
    }
}

impl std::error::Error for WriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Replaces `path` with `content` atomically. The folder must exist.
pub fn write_atomic(path: &Path, content: &[u8]) -> Result<(), WriteError> {
    let target = path.to_path_buf();
    let fail = |step, at: &Path, source| WriteError {
        step,
        path: at.to_path_buf(),
        target: target.clone(),
        source,
    };
    let previous = match fs::metadata(path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(fail(WriteStep::Stat, path, error)),
    };
    let (temp, mut file) =
        create_temp(path).map_err(|(at, error)| fail(WriteStep::Create, &at, error))?;
    let guard = RemoveOnDrop(Some(temp));
    let temp = guard.0.as_deref().expect("set above");
    file.write_all(content)
        .and_then(|()| file.sync_all())
        .map_err(|error| fail(WriteStep::Write, temp, error))?;
    if let Some(previous) = previous {
        file.set_permissions(permission_bits(&previous))
            .map_err(|error| fail(WriteStep::Chmod, temp, error))?;
    }
    drop(file);
    rename_replacing(temp, path).map_err(|error| fail(WriteStep::Rename, temp, error))?;
    guard.disarm();
    Ok(())
}

/// `<name>.tmp.<16 hex>` next to `path`, created exclusively with mode 0600.
fn create_temp(path: &Path) -> Result<(PathBuf, fs::File), (PathBuf, io::Error)> {
    let name = path.file_name().unwrap_or_default();
    let mut last = None;
    for _ in 0..100 {
        let mut temp_name = name.to_owned();
        temp_name.push(".tmp.");
        temp_name.push(crate::random::hex16());
        let temp = path.with_file_name(temp_name);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&temp) {
            Ok(file) => return Ok((temp, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                last = Some((temp, error));
            }
            Err(error) => return Err((temp, error)),
        }
    }
    Err(last.expect("at least one attempt was made"))
}

#[cfg(unix)]
fn permission_bits(metadata: &fs::Metadata) -> fs::Permissions {
    use std::os::unix::fs::PermissionsExt;
    fs::Permissions::from_mode(metadata.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn permission_bits(metadata: &fs::Metadata) -> fs::Permissions {
    metadata.permissions()
}

/// `fs::rename`, retried on Windows up to 20 times while the target is in
/// use, waiting 10 ms doubled per attempt and capped at 100 ms.
pub fn rename_replacing(from: &Path, to: &Path) -> io::Result<()> {
    let mut attempt: u32 = 1;
    loop {
        let error = match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        if !cfg!(windows) || attempt >= 20 || error.kind() != io::ErrorKind::PermissionDenied {
            return Err(error);
        }
        let delay = Duration::from_millis(5)
            .saturating_mul(1 << attempt.min(31))
            .min(Duration::from_millis(100));
        std::thread::sleep(delay);
        attempt += 1;
    }
}

struct RemoveOnDrop(Option<PathBuf>);

impl RemoveOnDrop {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_new_file_is_written_with_mode_0600_and_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("issues.jsonl");
        write_atomic(&path, b"one\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"one\n");
        assert_eq!(names(dir.path()), ["issues.jsonl"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn a_replaced_file_keeps_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("issues.jsonl");
        fs::write(&path, b"old\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        }
        write_atomic(&path, b"new\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new\n");
        assert_eq!(names(dir.path()), ["issues.jsonl"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o640
            );
        }
    }

    #[test]
    fn a_failed_rename_leaves_the_target_and_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        // A non-empty folder cannot be replaced by a file.
        let blocked = dir.path().join("blocked");
        fs::create_dir(&blocked).unwrap();
        fs::write(blocked.join("x"), "").unwrap();
        let error = write_atomic(&blocked, b"data").unwrap_err();
        assert_eq!(error.step, WriteStep::Rename);
        assert_eq!(error.target, blocked);
        assert!(error.to_string().starts_with("rename "));
        assert!(blocked.is_dir());
        assert_eq!(names(dir.path()), ["blocked"]);
    }

    #[test]
    fn a_missing_folder_fails_at_create() {
        let dir = tempfile::tempdir().unwrap();
        let error = write_atomic(&dir.path().join("absent").join("f"), b"x").unwrap_err();
        assert_eq!(error.step, WriteStep::Create);
    }

    #[test]
    fn temporary_names_do_not_repeat() {
        let a = crate::random::hex16();
        let b = crate::random::hex16();
        assert_ne!(a, b);
        assert_eq!(a.len(), 16);
    }
}
