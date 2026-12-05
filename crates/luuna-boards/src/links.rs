//! The notes vault and the project boards linked into it.
//!
//! `lu links vault <folder>` names the developer's notes folder once; `lu links project` then
//! puts a symbolic link to the current project's board file into it, at
//! `<vault>/<dir>/<project>/board.md` (`dir` is `Projects` unless set). The vault setting is
//! per person and per machine, so it lives in `~/.config/luuna/links.toml`, never in a
//! repository:
//!
//! ```toml
//! [vault]
//! path = "/Users/me/notes"
//! dir = "Projects"
//! ```
use crate::project::Project;
use crate::{fail, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The environment variable that names another links file (tests, several setups).
pub const FILE_VARIABLE: &str = "LUUNA_LINKS_FILE";
pub const DEFAULT_DIR: &str = "Projects";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Vault {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

impl Vault {
    pub fn dir(&self) -> &str {
        self.dir.as_deref().unwrap_or(DEFAULT_DIR)
    }

    /// Where a project's board is linked: `<vault>/<dir>/<project>/board.md`.
    pub fn board_link(&self, project: &Project) -> PathBuf {
        self.path
            .join(self.dir())
            .join(&project.name)
            .join("board.md")
    }
}

#[derive(Default, Deserialize)]
struct File {
    vault: Option<Vault>,
}

/// The links file.
#[derive(Clone, Debug, Default)]
pub struct Links {
    pub file: PathBuf,
    pub vault: Option<Vault>,
}

impl Links {
    /// `$LUUNA_LINKS_FILE`, else `$XDG_CONFIG_HOME/luuna/links.toml`, else
    /// `~/.config/luuna/links.toml`.
    pub fn default_file(env: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf> {
        if let Some(file) = env(FILE_VARIABLE).filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(file));
        }
        if let Some(config) = env("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(config).join("luuna").join("links.toml"));
        }
        match env("HOME")
            .or_else(|| env("USERPROFILE"))
            .filter(|v| !v.is_empty())
        {
            Some(home) => Ok(PathBuf::from(home)
                .join(".config")
                .join("luuna")
                .join("links.toml")),
            None => fail("cannot find your home folder to keep links in; set LUUNA_LINKS_FILE"),
        }
    }

    /// Reads the links file; a missing file is no vault.
    pub fn load(file: &Path) -> Result<Links> {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return fail(format!("cannot read {}: {e}", file.display())),
        };
        let parsed: File = toml::from_str(&text)
            .map_err(|e| crate::Error(format!("{} is not valid: {e}", file.display())))?;
        Ok(Links {
            file: file.to_path_buf(),
            vault: parsed.vault,
        })
    }

    /// Writes the links file (atomically, under its lock).
    pub fn save(&self) -> Result<()> {
        if let Some(parent) = self.file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _lock = luuna_fs::acquire(&self.file).map_err(|e| crate::Error(e.to_string()))?;
        let mut text = String::from(
            "# Your notes vault for Luuna (lu links). Project boards are linked into it.\n",
        );
        if let Some(vault) = &self.vault {
            text.push_str("\n[vault]\n");
            text.push_str(&format!(
                "path = {}\n",
                quote(&vault.path.to_string_lossy())
            ));
            if let Some(dir) = &vault.dir {
                text.push_str(&format!("dir = {}\n", quote(dir)));
            }
        }
        luuna_fs::write_atomic(&self.file, text.as_bytes()).map_err(|e| crate::Error(e.to_string()))
    }

    pub fn vault(&self) -> Result<&Vault> {
        self.vault
            .as_ref()
            .map_or_else(|| fail("no notes vault yet: lu links vault <folder>"), Ok)
    }

    /// Sets the vault to `path` (an existing folder) and its project folder to `dir`.
    pub fn set_vault(&mut self, path: &Path, dir: Option<String>) -> Result<&Vault> {
        let path = path.canonicalize().map_err(|e| {
            crate::Error(format!("cannot use {} as the vault: {e}", path.display()))
        })?;
        if !path.is_dir() {
            return fail(format!("{} is not a folder", path.display()));
        }
        if let Some(d) = &dir {
            if !safe_relative(d) {
                return fail(format!("{d} is not a folder name inside the vault"));
            }
        }
        self.vault = Some(Vault { path, dir });
        Ok(self.vault.as_ref().expect("just set"))
    }
}

/// Where a project's board link stands.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    /// No file at the link's place.
    Missing,
    /// A symbolic link to this project's board.
    Linked,
    /// Something else is there; it is never replaced.
    Other,
}

/// Whether `link` is a symbolic link to `target`.
pub fn state(link: &Path, target: &Path) -> LinkState {
    match std::fs::symlink_metadata(link) {
        Err(_) => LinkState::Missing,
        Ok(meta) if meta.file_type().is_symlink() => match std::fs::read_link(link) {
            Ok(to) if to == target => LinkState::Linked,
            Ok(to) => {
                let resolved = link.parent().map(|p| p.join(&to)).unwrap_or(to);
                match (resolved.canonicalize(), target.canonicalize()) {
                    (Ok(a), Ok(b)) if a == b => LinkState::Linked,
                    _ => LinkState::Other,
                }
            }
            Err(_) => LinkState::Other,
        },
        Ok(_) => LinkState::Other,
    }
}

/// Puts a symbolic link to the project's board file at `link`.
pub fn link_board(link: &Path, target: &Path) -> Result<bool> {
    match state(link, target) {
        LinkState::Linked => return Ok(false),
        LinkState::Other => {
            return fail(format!(
                "{} already exists and is not this project's board; move it away or pass --name",
                link.display()
            ))
        }
        LinkState::Missing => {}
    }
    if let Some(parent) = link.parent() {
        std::fs::create_dir_all(parent)?;
    }
    symlink(target, link)
        .map_err(|e| crate::Error(format!("cannot link {}: {e}", link.display())))?;
    Ok(true)
}

/// Removes the link at `link` if it is this project's board link; nothing else is removed.
pub fn unlink_board(link: &Path, target: &Path) -> Result<()> {
    match state(link, target) {
        LinkState::Linked => {
            std::fs::remove_file(link)?;
            if let Some(parent) = link.parent() {
                // Only an empty folder goes, so nothing of the developer's is lost.
                let _ = std::fs::remove_dir(parent);
            }
            Ok(())
        }
        LinkState::Missing => fail(format!("{} is not linked", link.display())),
        LinkState::Other => fail(format!(
            "{} is not this project's board link; it was left alone",
            link.display()
        )),
    }
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

/// A relative path that stays inside its folder.
pub(crate) fn safe_relative(path: &str) -> bool {
    let p = Path::new(path);
    !path.is_empty()
        && p.is_relative()
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vault_round_trips_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let notes = dir.path().join("my \"notes\"");
        std::fs::create_dir_all(&notes).unwrap();
        let file = dir.path().join("cfg").join("links.toml");
        let mut links = Links::load(&file).unwrap();
        assert!(links.vault().is_err());
        links
            .set_vault(&notes, Some("Work/Projects".into()))
            .unwrap();
        links.save().unwrap();
        let again = Links::load(&file).unwrap();
        assert_eq!(again.vault, links.vault);
        assert_eq!(again.vault().unwrap().dir(), "Work/Projects");
        assert!(links.set_vault(&notes, Some("../out".into())).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_board_link_never_replaces_another_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("board.md");
        std::fs::write(&target, "x").unwrap();
        let link = dir.path().join("vault").join("p").join("board.md");
        assert_eq!(state(&link, &target), LinkState::Missing);
        assert!(link_board(&link, &target).unwrap());
        assert!(!link_board(&link, &target).unwrap());
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "x");
        let other = dir.path().join("vault").join("q").join("board.md");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(&other, "mine").unwrap();
        assert!(link_board(&other, &target).is_err());
        assert!(unlink_board(&other, &target).is_err());
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "mine");
        unlink_board(&link, &target).unwrap();
        assert!(!link.parent().unwrap().exists());
        assert!(target.exists());
    }
}
