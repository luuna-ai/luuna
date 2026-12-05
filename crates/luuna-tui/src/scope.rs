//! The workbench's project scope (ADR 0074): the workbench works on the one project whose
//! checkout holds the folder it was opened in. It never shows or acts on another project's records.
//! Switching (ADR 0096) moves the whole window: it reopens the workbench in the other project's
//! checkout, exactly as running `lu` there would, once nothing is in flight.
use serde_json::Value;
use std::path::{Path, PathBuf};

/// What the launch folder resolved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScopeState {
    /// Waiting for the runtime's project list.
    Resolving,
    /// The one project this workbench works on.
    Locked(String),
    /// No registered project has a checkout at, above or below the launch folder.
    Unregistered,
    /// More than one project has a checkout below the launch folder: (id, checkout) pairs.
    Ambiguous(Vec<(String, String)>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchScope {
    pub dir: PathBuf,
    pub state: ScopeState,
    /// Every registered project as the launch read listed it, for switching (ADR 0096).
    pub known: Vec<KnownProject>,
}

/// A registered project the workbench can reopen in: its id, name and first present checkout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownProject {
    pub id: String,
    pub name: String,
    pub checkout: String,
}

/// The projects a Home summary lists, each with the first checkout that exists on this machine.
pub fn known_projects(projects: &[Value]) -> Vec<KnownProject> {
    projects
        .iter()
        .filter_map(|project| {
            let id = project.get("id").and_then(Value::as_str)?.to_string();
            let name = project
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_string();
            let checkouts: Vec<String> = project
                .get("repositories")
                .and_then(Value::as_array)
                .map(|repositories| {
                    repositories
                        .iter()
                        .filter_map(|r| r.get("local_path").and_then(Value::as_str))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let checkout = checkouts
                .iter()
                .find(|path| Path::new(path).is_dir())
                .or(checkouts.first())
                .cloned()?;
            (!id.is_empty()).then_some(KnownProject { id, name, checkout })
        })
        .collect()
}

/// Actions that list, add or create other projects. A scoped workbench neither offers nor sends them.
pub const OTHER_PROJECT_COMMANDS: &[&str] = &[
    "projects",
    "register",
    "import",
    "propose-scaffold",
    "scaffold",
];

/// Reads that list every project unless told which one; a scoped workbench always tells them.
pub const PROJECT_FILTERED_READS: &[&str] = &["home", "board", "runs"];

impl LaunchScope {
    pub fn new(dir: PathBuf) -> Self {
        let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
        Self {
            dir,
            state: ScopeState::Resolving,
            known: Vec::new(),
        }
    }
    pub fn locked(&self) -> Option<&str> {
        match &self.state {
            ScopeState::Locked(id) => Some(id),
            _ => None,
        }
    }
    /// One line saying why nothing project-specific can be shown, or None once locked.
    pub fn problem(&self) -> Option<String> {
        let dir = self.dir.display();
        match &self.state {
            ScopeState::Locked(_) => None,
            ScopeState::Resolving => Some(format!("Finding the project for {dir}…")),
            ScopeState::Unregistered => Some(format!(
                "{dir} is not part of a Luuna project yet. Press s to set it up here, or run lu in a project's folder."
            )),
            ScopeState::Ambiguous(found) => Some(format!(
                "{dir} holds more than one project ({}). Run lu inside the folder of the one you want.",
                found
                    .iter()
                    .map(|(id, path)| format!("{id} at {path}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
}

fn canonical(path: &str) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path))
}

/// The project a folder belongs to, from the Home summary's projects (each with `repositories`
/// carrying `local_path`). The deepest checkout holding the folder wins. Failing that, a folder
/// that holds the checkouts of exactly one project (a workspace folder above one repository)
/// belongs to that project.
pub fn resolve(projects: &[Value], dir: &Path) -> ScopeState {
    let checkouts: Vec<(String, PathBuf)> = projects
        .iter()
        .flat_map(|project| {
            let id = project
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            project
                .get("repositories")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter_map(move |repository| {
                    let path = repository.get("local_path").and_then(Value::as_str)?;
                    (!id.is_empty() && !path.is_empty()).then(|| (id.clone(), canonical(path)))
                })
        })
        .collect();
    let mut holding: Vec<(usize, &str)> = checkouts
        .iter()
        .filter(|(_, path)| dir.starts_with(path))
        .map(|(id, path)| (path.components().count(), id.as_str()))
        .collect();
    holding.sort_by(|a, b| b.0.cmp(&a.0));
    if let Some(&(depth, id)) = holding.first() {
        let tied: Vec<&str> = holding
            .iter()
            .filter(|(d, other)| *d == depth && *other != id)
            .map(|(_, other)| *other)
            .collect();
        if tied.is_empty() {
            return ScopeState::Locked(id.to_string());
        }
    }
    let mut below: Vec<(String, String)> = Vec::new();
    for (id, path) in &checkouts {
        if path.starts_with(dir) && !below.iter().any(|(seen, _)| seen == id) {
            below.push((id.clone(), path.display().to_string()));
        }
    }
    match below.len() {
        0 => ScopeState::Unregistered,
        1 => ScopeState::Locked(below.remove(0).0),
        _ => ScopeState::Ambiguous(below),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn projects() -> Vec<Value> {
        vec![
            json!({"id": "luuna", "repositories": [{"repository_id": "app", "local_path": "/w/github/luuna/luuna"}]}),
            json!({"id": "daily", "repositories": [{"repository_id": "app", "local_path": "/w/daily"}, {"repository_id": "api", "local_path": "/w/daily-api"}]}),
            json!({"id": "nested", "repositories": [{"repository_id": "app", "local_path": "/w/github/luuna/luuna/examples/demo"}]}),
        ]
    }

    #[test]
    fn a_folder_inside_a_checkout_belongs_to_that_project_and_the_deepest_checkout_wins() {
        let p = projects();
        assert_eq!(
            resolve(&p, Path::new("/w/github/luuna/luuna")),
            ScopeState::Locked("luuna".into())
        );
        assert_eq!(
            resolve(&p, Path::new("/w/github/luuna/luuna/crates")),
            ScopeState::Locked("luuna".into())
        );
        assert_eq!(
            resolve(&p, Path::new("/w/daily-api/src")),
            ScopeState::Locked("daily".into())
        );
        assert_eq!(
            resolve(&p, Path::new("/w/github/luuna/luuna/examples/demo/src")),
            ScopeState::Locked("nested".into())
        );
    }

    #[test]
    fn a_workspace_folder_above_one_project_belongs_to_it_and_above_several_is_ambiguous() {
        let p = projects();
        // `/w/github/luuna` holds `luuna` and `nested`, both checkouts of different projects.
        assert!(
            matches!(resolve(&p, Path::new("/w/github/luuna")), ScopeState::Ambiguous(found) if found.len() == 2)
        );
        assert_eq!(
            resolve(&p[..2], Path::new("/w/github")),
            ScopeState::Locked("luuna".into())
        );
        assert!(
            matches!(resolve(&p, Path::new("/w")), ScopeState::Ambiguous(found) if found.len() == 3)
        );
    }

    #[test]
    fn an_unrelated_folder_is_unregistered_and_a_name_prefix_is_not_a_parent() {
        let p = projects();
        assert_eq!(
            resolve(&p, Path::new("/elsewhere")),
            ScopeState::Unregistered
        );
        assert_eq!(
            resolve(&p, Path::new("/w/dailyx")),
            ScopeState::Unregistered
        );
        assert_eq!(resolve(&[], Path::new("/w")), ScopeState::Unregistered);
    }

    #[test]
    fn only_a_locked_scope_has_no_problem_to_show() {
        let mut scope = LaunchScope {
            dir: "/w/x".into(),
            state: ScopeState::Resolving,
            known: Vec::new(),
        };
        assert!(scope.problem().is_some());
        scope.state = ScopeState::Unregistered;
        assert!(scope.problem().unwrap().contains("Press s"));
        scope.state = ScopeState::Locked("x".into());
        assert_eq!(scope.problem(), None);
        assert_eq!(scope.locked(), Some("x"));
    }
}
