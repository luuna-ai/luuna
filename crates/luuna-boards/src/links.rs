//! The developer's linked folders: `~/.config/luuna/links.toml`.
//!
//! Links are per person and per machine (they hold absolute paths), so they never live in a
//! repository. The file is small, hand-editable TOML:
//!
//! ```toml
//! [[link]]
//! name = "notes"
//! path = "/Users/me/notes"
//! cards = ["projects"]   # folders whose notes are cards, by their `status:`
//! tasks = true           # a Tasks board of loose checkboxes (default: on unless a project)
//! inbox = "inbox.md"     # where a new Tasks card is written
//! ```
use crate::{fail, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The environment variable that names another links file (tests, several setups).
pub const FILE_VARIABLE: &str = "LUUNA_LINKS_FILE";

/// One linked folder.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Link {
    pub name: String,
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<String>,
    /// The order of a card folder's columns; statuses not named follow, sorted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub columns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox: Option<String>,
    /// Not written: the current folder's project, shown without being linked.
    #[serde(skip)]
    pub implicit: bool,
}

impl Link {
    /// Whether the folder holds a Luuna ticket store.
    pub fn is_project(&self) -> bool {
        self.path.join(".luuna").join("missions").is_dir()
    }

    /// Whether loose checkboxes make a Tasks board here.
    pub fn wants_tasks(&self) -> bool {
        self.tasks.unwrap_or(!self.is_project())
    }

    pub fn inbox(&self) -> &str {
        self.inbox.as_deref().unwrap_or("inbox.md")
    }
}

#[derive(Default, Deserialize)]
struct File {
    #[serde(default)]
    link: Vec<Link>,
}

/// Every link, as read from the links file.
#[derive(Clone, Debug, Default)]
pub struct Links {
    pub file: PathBuf,
    pub links: Vec<Link>,
}

impl Links {
    /// Where the links file is: `$LUUNA_LINKS_FILE`, else `$XDG_CONFIG_HOME/luuna/links.toml`,
    /// else `~/.config/luuna/links.toml`.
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

    /// Reads the links file; a missing file is no links.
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
            links: parsed.link,
        })
    }

    /// Writes the links file (atomically, under its lock).
    pub fn save(&self) -> Result<()> {
        if let Some(parent) = self.file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _lock = luuna_fs::acquire(&self.file).map_err(|e| crate::Error(e.to_string()))?;
        let mut text = String::from(
            "# Folders linked to Luuna (lu links). Edit freely; one [[link]] per folder.\n",
        );
        for link in self.links.iter().filter(|l| !l.implicit) {
            text.push_str("\n[[link]]\n");
            text.push_str(&format!("name = {}\n", quote(&link.name)));
            text.push_str(&format!("path = {}\n", quote(&link.path.to_string_lossy())));
            if !link.cards.is_empty() {
                text.push_str(&format!("cards = {}\n", list(&link.cards)));
            }
            if !link.columns.is_empty() {
                text.push_str(&format!("columns = {}\n", list(&link.columns)));
            }
            if let Some(tasks) = link.tasks {
                text.push_str(&format!("tasks = {tasks}\n"));
            }
            if let Some(inbox) = &link.inbox {
                text.push_str(&format!("inbox = {}\n", quote(inbox)));
            }
        }
        luuna_fs::write_atomic(&self.file, text.as_bytes()).map_err(|e| crate::Error(e.to_string()))
    }

    pub fn get(&self, name: &str) -> Option<&Link> {
        self.links.iter().find(|l| l.name == name)
    }

    /// Adds a link to `path`, named `name` or after the folder. A folder already linked, or
    /// inside or around a linked folder, is refused so no board is listed twice.
    pub fn add(&mut self, path: &Path, name: Option<&str>, cards: Vec<String>) -> Result<&Link> {
        let path = path
            .canonicalize()
            .map_err(|e| crate::Error(format!("cannot link {}: {e}", path.display())))?;
        if !path.is_dir() {
            return fail(format!("{} is not a folder", path.display()));
        }
        for card in &cards {
            if !safe_relative(card) || !path.join(card).is_dir() {
                return fail(format!("{card} is not a folder inside {}", path.display()));
            }
        }
        if let Some(other) = self
            .links
            .iter()
            .find(|l| !l.implicit && (path.starts_with(&l.path) || l.path.starts_with(&path)))
        {
            return fail(format!(
                "{} overlaps the link {} ({}); remove that one first",
                path.display(),
                other.name,
                other.path.display()
            ));
        }
        let name = match name {
            Some(name) => name.to_string(),
            None => path
                .file_name()
                .map(|n| {
                    n.to_string_lossy()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join("-")
                })
                .unwrap_or_else(|| "root".into()),
        };
        if name.is_empty()
            || name.contains(['/', '\\', '#'])
            || name.chars().any(char::is_whitespace)
        {
            return fail(format!(
                "{name:?} cannot be a link name: use letters, digits, - or _"
            ));
        }
        if self.get(&name).is_some() {
            return fail(format!("a link named {name} exists; pass --name"));
        }
        self.links.retain(|l| !l.implicit);
        self.links.push(Link {
            name,
            path,
            cards,
            columns: Vec::new(),
            tasks: None,
            inbox: None,
            implicit: false,
        });
        Ok(self.links.last().expect("just pushed"))
    }

    /// Forgets a link. No file in the folder is touched.
    pub fn remove(&mut self, name: &str) -> Result<Link> {
        match self
            .links
            .iter()
            .position(|l| l.name == name && !l.implicit)
        {
            Some(i) => Ok(self.links.remove(i)),
            None => fail(format!("no link named {name} (lu links list)")),
        }
    }

    /// Adds the project around `cwd` (the nearest folder with `.luuna/missions/`) as an
    /// implicit link when no link covers it, so the current project's tickets always show.
    pub fn with_current_project(mut self, cwd: &Path) -> Links {
        let Ok(cwd) = cwd.canonicalize() else {
            return self;
        };
        let Some(root) = cwd
            .ancestors()
            .find(|dir| dir.join(".luuna").join("missions").is_dir())
        else {
            return self;
        };
        if self.links.iter().any(|l| root.starts_with(&l.path)) {
            return self;
        }
        let mut name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "project".into());
        if self.get(&name).is_some() {
            name.push_str("-here");
        }
        self.links.push(Link {
            name,
            path: root.to_path_buf(),
            cards: Vec::new(),
            columns: Vec::new(),
            tasks: None,
            inbox: None,
            implicit: true,
        });
        self
    }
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

fn list(items: &[String]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|i| quote(i))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_round_trip_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let notes = dir.path().join("my notes");
        std::fs::create_dir_all(notes.join("projects")).unwrap();
        let file = dir.path().join("cfg").join("links.toml");
        let mut links = Links::load(&file).unwrap();
        assert!(links.links.is_empty());
        links.add(&notes, None, vec!["projects".into()]).unwrap();
        links.links[0].inbox = Some("in \"box\".md".into());
        links.save().unwrap();
        let again = Links::load(&file).unwrap();
        assert_eq!(again.links, links.links);
        assert_eq!(again.links[0].name, "my-notes");
    }

    #[test]
    fn overlapping_and_unsafe_links_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a").join("b")).unwrap();
        let mut links = Links {
            file: dir.path().join("l.toml"),
            links: Vec::new(),
        };
        links.add(&dir.path().join("a"), Some("a"), vec![]).unwrap();
        assert!(links
            .add(&dir.path().join("a").join("b"), Some("b"), vec![])
            .is_err());
        assert!(links.add(dir.path(), Some("root"), vec![]).is_err());
        let mut fresh = Links {
            file: dir.path().join("l.toml"),
            links: Vec::new(),
        };
        assert!(fresh
            .add(&dir.path().join("a"), Some("x"), vec!["../a".into()])
            .is_err());
        assert!(fresh
            .add(&dir.path().join("a"), Some("bad name"), vec![])
            .is_err());
        assert!(fresh.remove("nope").is_err());
    }
}
