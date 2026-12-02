//! Stack and check-recipe discovery for registered repositories.
//!
//! Discovery reads a bounded set of well-known manifest files and proposes
//! recipes with file-level evidence and uncertainty markers. It never executes
//! repository text: a `package.json` script becomes a proposed `npm run …`
//! recipe, and a `justfile` or `Makefile` recipe named like a check a proposed
//! `just …` or `make …` recipe, that the developer confirms, and the M2b
//! executor later runs under runtime policy. Imported text cannot widen scope
//! or request secrets.
use luuna_domain::{
    Confidence, DirtyState, Discovery, DiscoveryQuestion, ExecutionProfile, HostCapabilities,
    ManifestCheck, ProjectManifest, ProjectPolicy, ProposedCheck, RepositoryDiscovery,
    RepositoryManifest, RepositoryObservation, SCHEMA_VERSION,
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};
use thiserror::Error;

pub mod capabilities;
pub mod relationships;
pub mod scaffold;
mod task_runners;

pub const MAX_MANIFEST_FILE_BYTES: u64 = 1024 * 1024;
const EVIDENCE_EXCERPT_CHARS: usize = 160;

#[derive(Debug, Error)]
pub enum DiscoveryError {
    #[error("repository root is not a readable directory: {0}")]
    Unreadable(String),
    #[error("{0}")]
    Domain(#[from] luuna_domain::DomainError),
}

pub struct RepositoryInput {
    pub repository_id: String,
    pub root: PathBuf,
    pub observation: RepositoryObservation,
}

pub struct DiscoveryRequest {
    pub id: String,
    pub project_id: String,
    pub project_name: String,
    /// Revision the confirmed manifest would carry (current revision + 1).
    pub manifest_revision: u64,
    pub created_at: String,
    pub repositories: Vec<RepositoryInput>,
    /// The host's probed toolchain (M5). With it, every proposed check is
    /// annotated `available` or `missing` and each missing tool is a
    /// question; without it, nothing is annotated.
    pub host_capabilities: Option<HostCapabilities>,
}

/// A proposed command: executable plus argument array, never shell text.
struct Recipe<'a> {
    id: &'a str,
    executable: &'a str,
    args: &'a [&'a str],
    required: bool,
    timeout_seconds: u64,
    capabilities: &'a [&'a str],
}

struct Facts {
    profiles: Vec<String>,
    evidence: Vec<String>,
    checks: Vec<ProposedCheck>,
    questions: Vec<DiscoveryQuestion>,
}

impl Facts {
    fn question(&mut self, repository_id: &str, topic: &str, detail: impl Into<String>) {
        self.questions.push(DiscoveryQuestion {
            repository_id: Some(repository_id.into()),
            topic: topic.into(),
            detail: detail.into(),
        });
    }
    fn profile(&mut self, name: &str, evidence: impl Into<String>) {
        if !self.profiles.iter().any(|p| p == name) {
            self.profiles.push(name.into());
        }
        self.evidence.push(evidence.into());
    }
    fn check(&mut self, recipe: Recipe<'_>, evidence: Vec<String>, confidence: Confidence) {
        if self.checks.iter().any(|c| c.check.id == recipe.id) {
            return;
        }
        self.checks.push(ProposedCheck {
            check: ManifestCheck {
                id: recipe.id.into(),
                executable: recipe.executable.into(),
                args: recipe.args.iter().map(|a| (*a).to_owned()).collect(),
                required: recipe.required,
                timeout_seconds: recipe.timeout_seconds,
                capabilities: recipe
                    .capabilities
                    .iter()
                    .map(|c| (*c).to_owned())
                    .collect(),
                cwd: ".".into(),
            },
            evidence,
            confidence,
            capability: None,
            missing_tools: Vec::new(),
        });
    }
}

/// Produce a proposal for every registered repository. Read-only.
pub fn discover(request: DiscoveryRequest) -> Result<Discovery, DiscoveryError> {
    let mut repositories = Vec::new();
    let mut questions = Vec::new();
    let mut manifests = Vec::new();
    // Repository roots outlive the per-repository loop: relationships between
    // registered repositories are proposed from evidence across them (M4).
    let roots: Vec<(String, PathBuf)> = request
        .repositories
        .iter()
        .map(|input| (input.repository_id.clone(), input.root.clone()))
        .collect();
    for input in request.repositories {
        let id = input.repository_id;
        if !input.root.is_dir() {
            return Err(DiscoveryError::Unreadable(input.root.display().to_string()));
        }
        let mut facts = inspect_stack(&input.root, &id, request.host_capabilities.as_ref());
        let observation = input.observation;
        flag_uncommitted_evidence(&id, &observation.dirty, &mut facts);
        if !observation.dirty.is_clean() {
            facts.question(
                &id,
                "dirty-checkout",
                format!(
                    "{} staged, {} unstaged, {} untracked and {} conflicted paths are present; Luuna preserves them and later works from task worktrees based on explicit commits",
                    observation.dirty.staged,
                    observation.dirty.unstaged,
                    observation.dirty.untracked,
                    observation.dirty.conflicted
                ),
            );
        }
        let remote = match &observation.identity.remote {
            Some(remote) => remote.clone(),
            None => {
                facts.question(
                    &id,
                    "remote",
                    format!(
                        "no portable origin remote is configured (none, or a filesystem path), so the proposal uses the explicit identity local:{id}; if you add a URL remote later, the registration no longer matches: rebind the repository with POST /api/v1/projects/{}/repositories/{id}/rebind, then confirm a manifest revision with that remote before publication work",
                        request.project_id
                    ),
                );
                format!("local:{id}")
            }
        };
        let default_branch = propose_default_branch(&observation, &id, &mut facts);
        if facts.profiles.is_empty() {
            facts.question(
                &id,
                "stack",
                "no supported stack manifest was recognised; supply the profile and check recipes manually",
            );
            facts.profiles.push("unrecognized".into());
        }
        if !facts.checks.iter().any(|c| c.check.required) {
            facts.question(
                &id,
                "checks",
                "no required check recipe could be proposed, and a manifest needs at least one: add a test command to the repository, commit it and run discovery again, or enter a required recipe for a command the repository already supports before confirming; Luuna does not create a testing-prerequisite task, so tests are added outside Luuna for now",
            );
        }
        manifests.push(RepositoryManifest {
            id: id.clone(),
            remote,
            default_branch,
            profiles: facts.profiles.clone(),
            execution: ExecutionProfile::Native,
            checks: facts.checks.iter().map(|c| c.check.clone()).collect(),
        });
        questions.append(&mut facts.questions);
        repositories.push(RepositoryDiscovery {
            repository_id: id,
            observation,
            profiles: facts.profiles,
            evidence: facts.evidence,
            proposed_checks: facts.checks,
        });
    }
    let proposed_manifest = ProjectManifest {
        schema_version: SCHEMA_VERSION.into(),
        id: request.project_id.clone(),
        name: request.project_name,
        revision: request.manifest_revision,
        repositories: manifests,
        relationships: relationships::propose(&roots),
        policy: ProjectPolicy::v1(1, 1, 2),
    };
    let manifest_problems = match proposed_manifest.validate() {
        Ok(()) => Vec::new(),
        Err(error) => vec![error.to_string()],
    };
    Ok(Discovery {
        schema_version: SCHEMA_VERSION.into(),
        id: request.id,
        project_id: request.project_id,
        created_at: request.created_at,
        repositories,
        proposed_manifest,
        manifest_problems,
        questions,
        host_capabilities: request.host_capabilities,
    })
}

/// Recipes are read from the working tree, while baselines and Luuna worktrees
/// use the committed HEAD. A recipe whose evidence file has uncommitted changes
/// (or whose checkout has too many changed paths to tell) is only inferred, and
/// the developer is asked about it explicitly.
fn flag_uncommitted_evidence(id: &str, dirty: &DirtyState, facts: &mut Facts) {
    let prefix = format!("{id}:");
    let mut files = BTreeSet::new();
    let mut checks = Vec::new();
    for proposed in &mut facts.checks {
        let changed: Vec<String> = proposed
            .evidence
            .iter()
            .filter_map(|evidence| evidence.strip_prefix(&prefix))
            .filter_map(|evidence| evidence.split(['#', ' ']).next())
            .filter(|file| dirty.truncated || dirty.paths.iter().any(|path| path == file))
            .map(ToOwned::to_owned)
            .collect();
        if changed.is_empty() {
            continue;
        }
        files.extend(changed);
        proposed.confidence = Confidence::Inferred;
        checks.push(proposed.check.id.clone());
    }
    if checks.is_empty() {
        return;
    }
    facts.question(
        id,
        "uncommitted-evidence",
        format!(
            "uncommitted changes in {} (or too many changed paths to tell): recipes {} were read from the working tree, but baselines and Luuna worktrees use the committed HEAD, so commit the change and run discovery again, or confirm these recipes only if HEAD supports them",
            files.into_iter().collect::<Vec<_>>().join(", "),
            checks.join(", ")
        ),
    );
}

const CONVENTIONAL_BRANCHES: [&str; 4] = ["main", "master", "trunk", "develop"];

/// Only `refs/remotes/origin/HEAD` or a conventional current branch is proposed
/// silently; a checked-out feature branch always raises a question.
fn propose_default_branch(
    observation: &RepositoryObservation,
    id: &str,
    facts: &mut Facts,
) -> String {
    if let Some(branch) = &observation.remote_default_branch {
        facts
            .evidence
            .push(format!("{id}:refs/remotes/origin/HEAD -> {branch}"));
        return branch.clone();
    }
    let current = observation.branch.as_deref();
    if let Some(branch) = current.filter(|b| CONVENTIONAL_BRANCHES.contains(b)) {
        facts.evidence.push(format!("{id}:HEAD -> {branch}"));
        return branch.to_owned();
    }
    let position = match current {
        Some(branch) => format!("HEAD is on `{branch}`, which is not a conventional default"),
        None => "HEAD is detached".to_owned(),
    };
    for candidate in CONVENTIONAL_BRANCHES {
        if observation.local_branches.iter().any(|b| b == candidate) {
            facts.question(
                id,
                "default-branch",
                format!("{position}; `{candidate}` was assumed from local branches"),
            );
            return candidate.to_owned();
        }
    }
    let fallback = current
        .map(ToOwned::to_owned)
        .or_else(|| observation.local_branches.first().cloned())
        .unwrap_or_else(|| "main".into());
    facts.question(
        id,
        "default-branch",
        format!("{position} and no conventional branch exists; `{fallback}` is a placeholder"),
    );
    fallback
}

/// Reads a regular file directly under the root. Symlinks are refused so a
/// repository cannot point a manifest name at data outside its registered root.
fn read_bounded(root: &Path, name: &str) -> Option<String> {
    let path = root.join(name);
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_MANIFEST_FILE_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn exists(root: &Path, name: &str) -> bool {
    std::fs::symlink_metadata(root.join(name))
        .map(|m| !m.file_type().is_symlink())
        .unwrap_or(false)
}

fn excerpt(value: &str) -> String {
    let mut text: String = value.chars().take(EVIDENCE_EXCERPT_CHARS).collect();
    if value.chars().count() > EVIDENCE_EXCERPT_CHARS {
        text.push('…');
    }
    text
}

fn inspect_stack(root: &Path, id: &str, host: Option<&HostCapabilities>) -> Facts {
    let mut facts = Facts {
        profiles: Vec::new(),
        evidence: Vec::new(),
        checks: Vec::new(),
        questions: Vec::new(),
    };
    rust(root, id, &mut facts);
    node(root, id, &mut facts);
    go(root, id, &mut facts);
    python(root, id, host, &mut facts);
    dart(root, id, &mut facts);
    android(root, id, &mut facts);
    ios(root, id, &mut facts);
    task_runners::inspect(root, id, &mut facts);
    if let Some(host) = host {
        let mut questions =
            capabilities::annotate(id, root, &facts.profiles, &mut facts.checks, host);
        facts.questions.append(&mut questions);
    }
    facts
}

fn rust(root: &Path, id: &str, facts: &mut Facts) {
    let Some(cargo) = read_bounded(root, "Cargo.toml") else {
        return;
    };
    facts.profile("rust", format!("{id}:Cargo.toml"));
    let workspace = cargo.contains("[workspace]");
    if workspace {
        facts.evidence.push(format!("{id}:Cargo.toml#[workspace]"));
    }
    let locked = exists(root, "Cargo.lock");
    let mut args = vec!["test"];
    if locked {
        args.push("--locked");
        facts.evidence.push(format!("{id}:Cargo.lock"));
    } else {
        facts.question(
            id,
            "rust-lockfile",
            "Cargo.lock is absent, so the proposed cargo recipes cannot pin dependencies",
        );
    }
    if workspace {
        args.push("--workspace");
    }
    facts.check(
        Recipe {
            id: "cargo-test",
            executable: "cargo",
            args: &args,
            required: true,
            timeout_seconds: 1800,
            capabilities: &["rust", "cargo"],
        },
        vec![format!("{id}:Cargo.toml")],
        Confidence::Observed,
    );
    let mut clippy = vec!["clippy"];
    if locked {
        clippy.push("--locked");
    }
    if workspace {
        clippy.push("--workspace");
    }
    clippy.extend(["--all-targets", "--", "-D", "warnings"]);
    facts.check(
        Recipe {
            id: "cargo-clippy",
            executable: "cargo",
            args: &clippy,
            required: false,
            timeout_seconds: 1800,
            capabilities: &["rust", "cargo", "clippy"],
        },
        vec![format!("{id}:Cargo.toml")],
        Confidence::Inferred,
    );
}

fn node(root: &Path, id: &str, facts: &mut Facts) {
    let Some(raw) = read_bounded(root, "package.json") else {
        return;
    };
    facts.profile("node", format!("{id}:package.json"));
    let package: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(value) => value,
        Err(_) => {
            facts.question(id, "node-manifest", "package.json is not valid JSON");
            return;
        }
    };
    let lockfiles: Vec<(&str, &str)> = [
        ("bun.lock", "bun"),
        ("bun.lockb", "bun"),
        ("pnpm-lock.yaml", "pnpm"),
        ("yarn.lock", "yarn"),
        ("package-lock.json", "npm"),
    ]
    .into_iter()
    .filter(|(file, _)| exists(root, file))
    .collect();
    for (file, _) in &lockfiles {
        facts.evidence.push(format!("{id}:{file}"));
    }
    let pnpm_workspace = exists(root, "pnpm-workspace.yaml");
    if pnpm_workspace {
        facts.evidence.push(format!("{id}:pnpm-workspace.yaml"));
    }
    let from_lockfile = lockfiles.first().map(|(_, manager)| *manager);
    let ambiguous_lockfiles = lockfiles
        .iter()
        .map(|(_, manager)| *manager)
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        > 1;
    // An explicit packageManager declaration wins over lockfile inference.
    let declared = package["packageManager"].as_str().and_then(|value| {
        let name = value.split('@').next().unwrap_or("");
        let known = ["npm", "pnpm", "yarn", "bun"]
            .into_iter()
            .find(|known| *known == name);
        facts.evidence.push(format!(
            "{id}:package.json#packageManager = {}",
            excerpt(value)
        ));
        if known.is_none() {
            facts.question(
                id,
                "node-package-manager",
                format!(
                    "packageManager `{}` is not a supported manager",
                    excerpt(value)
                ),
            );
        }
        known
    });
    let manager = match (declared, from_lockfile) {
        (Some(declared), Some(lockfile)) if declared != lockfile => {
            facts.question(
                id,
                "node-package-manager",
                format!(
                    "package.json declares {declared} but a {lockfile} lockfile is present; {declared} was proposed"
                ),
            );
            declared
        }
        (Some(declared), _) => declared,
        (None, Some(lockfile)) if ambiguous_lockfiles => {
            let names: Vec<&str> = lockfiles.iter().map(|(file, _)| *file).collect();
            facts.question(
                id,
                "node-package-manager",
                format!(
                    "lockfiles for different managers coexist ({}) and package.json declares none; {lockfile} was proposed",
                    names.join(", ")
                ),
            );
            lockfile
        }
        (None, Some(lockfile)) => lockfile,
        (None, None) if pnpm_workspace => {
            facts.question(
                id,
                "node-lockfile",
                "no package manager lockfile or packageManager declaration was found; pnpm was assumed from pnpm-workspace.yaml",
            );
            "pnpm"
        }
        (None, None) => {
            facts.question(
                id,
                "node-lockfile",
                "no package manager lockfile or packageManager declaration was found; npm was assumed",
            );
            "npm"
        }
    };
    if exists(root, "tsconfig.json") {
        facts.profile("typescript", format!("{id}:tsconfig.json"));
    }
    let dependencies = ["dependencies", "devDependencies"]
        .iter()
        .filter_map(|key| package[key].as_object())
        .flat_map(|map| map.keys().cloned())
        .collect::<Vec<_>>();
    if dependencies.iter().any(|d| d == "next") {
        facts.profile("nextjs", format!("{id}:package.json#dependencies.next"));
    } else if dependencies.iter().any(|d| d == "react") {
        facts.profile("react", format!("{id}:package.json#dependencies.react"));
    }
    if package["workspaces"].is_array() || package["workspaces"].is_object() {
        facts.evidence.push(format!("{id}:package.json#workspaces"));
    }
    let scripts = package["scripts"].as_object();
    let script = |name: &str| -> Option<String> {
        scripts
            .and_then(|s| s.get(name))
            .and_then(|v| v.as_str())
            .filter(|body| !body.trim().is_empty() && !body.contains("no test specified"))
            .map(ToOwned::to_owned)
    };
    let run = |name: &str| -> Vec<String> {
        if name == "test" && manager != "bun" {
            vec!["test".into()]
        } else {
            vec!["run".into(), name.into()]
        }
    };
    if let Some(runner) = script("test").as_deref().and_then(test_runner) {
        facts
            .evidence
            .push(format!("{id}:package.json#scripts.test runner = {runner}"));
    }
    // `check:*` scripts with a safe name and a usable body, sorted and bounded.
    let mut check_scripts: Vec<&str> = scripts
        .into_iter()
        .flat_map(|s| s.keys())
        .map(String::as_str)
        .filter(|name| check_script_name(name) && script(name).is_some())
        .collect();
    check_scripts.sort_unstable();
    check_scripts.truncate(MAX_CHECK_SCRIPTS);
    // Proposal order (ADR 0081); the first present script is the required one:
    // `test` when usable, otherwise the step that verifies the most.
    let mut candidates = vec![
        ("test", "test"),
        ("typecheck", "typecheck"),
        ("check", "check"),
    ];
    candidates.extend(check_scripts.iter().map(|name| (*name, "check")));
    candidates.extend([("lint", "lint"), ("build", "build")]);
    let present: Vec<(&str, &str, String)> = candidates
        .into_iter()
        .filter_map(|(name, tag)| script(name).map(|body| (name, tag, body)))
        .collect();
    for (index, (name, tag, body)) in present.iter().enumerate() {
        let required = index == 0;
        let promoted = required && *name != "test";
        let args = run(name);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        // `check:a-b` and `check:a:b` share a base id. `Facts::check` keeps the
        // first proposal of an id, so a later script takes the first free `-2`,
        // `-3`, … suffix instead of being dropped. A base id is at most 61
        // bytes (a 4-byte manager and a 56-byte name), and with at most 8
        // `check:*` scripts the suffix is one digit, so the id fits 64 bytes.
        let base = format!("{manager}-{}", name.replace(':', "-"));
        let mut check_id = base.clone();
        let mut suffix = 1;
        while facts.checks.iter().any(|c| c.check.id == check_id) {
            suffix += 1;
            check_id = format!("{base}-{suffix}");
        }
        facts.check(
            Recipe {
                id: &check_id,
                executable: manager,
                args: &args,
                required,
                timeout_seconds: 900,
                capabilities: &["node", manager, tag],
            },
            vec![format!(
                "{id}:package.json#scripts.{name} = {}",
                excerpt(body)
            )],
            if promoted {
                Confidence::Inferred
            } else {
                Confidence::Observed
            },
        );
    }
    match present.first() {
        Some(("test", ..)) => {}
        Some((name, ..)) => facts.question(
            id,
            "node-tests",
            format!(
                "package.json declares no usable test script, so `{manager} run {name}` (scripts.{name}) was proposed as the required check; it proves that step, not that tests run: confirm it, or add and commit a test script and run discovery again; Luuna does not create a testing-prerequisite task"
            ),
        ),
        None => facts.question(
            id,
            "node-tests",
            "package.json declares no usable test script; add and commit one, then run discovery again, or confirm another required recipe; Luuna does not create a testing-prerequisite task",
        ),
    }
}

/// At most this many `check:*` scripts are proposed per repository.
const MAX_CHECK_SCRIPTS: usize = 8;

/// A `check:<suffix>` script name that is safe as a recipe argument and, with
/// `:` replaced by `-`, as part of a check id.
fn check_script_name(name: &str) -> bool {
    name.len() <= 56
        && name.strip_prefix("check:").is_some_and(|suffix| {
            !suffix.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.'))
        })
}

/// The test runner a `scripts.test` body names, for evidence only; the
/// recipe stays `<manager> test`, and the executor parses the runner's summary.
fn test_runner(body: &str) -> Option<&'static str> {
    let word = |needle: &str| {
        body.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '.')
            .any(|token| token == needle)
    };
    if word("vitest") {
        Some("vitest")
    } else if word("jest") {
        Some("jest")
    } else if body.contains("node --test") || (word("node") && word("--test")) {
        Some("node --test")
    } else if word("mocha") {
        Some("mocha")
    } else if word("ava") {
        Some("ava")
    } else if word("playwright") {
        Some("playwright")
    } else {
        None
    }
}

fn go(root: &Path, id: &str, facts: &mut Facts) {
    if read_bounded(root, "go.mod").is_none() {
        return;
    }
    facts.profile("go", format!("{id}:go.mod"));
    facts.check(
        Recipe {
            id: "go-test",
            executable: "go",
            args: &["test", "./..."],
            required: true,
            timeout_seconds: 1800,
            capabilities: &["go"],
        },
        vec![format!("{id}:go.mod")],
        Confidence::Inferred,
    );
    facts.check(
        Recipe {
            id: "go-vet",
            executable: "go",
            args: &["vet", "./..."],
            required: false,
            timeout_seconds: 900,
            capabilities: &["go"],
        },
        vec![format!("{id}:go.mod")],
        Confidence::Inferred,
    );
}

fn python(root: &Path, id: &str, host: Option<&HostCapabilities>, facts: &mut Facts) {
    let pyproject = read_bounded(root, "pyproject.toml");
    let setup = exists(root, "setup.py") || exists(root, "setup.cfg");
    let requirements = exists(root, "requirements.txt");
    if pyproject.is_none() && !setup && !requirements {
        return;
    }
    let marker = if pyproject.is_some() {
        "pyproject.toml"
    } else if setup {
        "setup.py"
    } else {
        "requirements.txt"
    };
    facts.profile("python", format!("{id}:{marker}"));
    let project = pyproject.as_deref().unwrap_or("");
    let interpreter = capabilities::python_executable(host);
    // pytest is proposed only when the repository configures or depends on
    // it; a plain `tests/` directory runs under the standard-library runner.
    let pytest_configured = project.contains("[tool.pytest")
        || project.contains("\"pytest")
        || project.contains("'pytest")
        || exists(root, "pytest.ini")
        || exists(root, "conftest.py")
        || read_bounded(root, "setup.cfg").is_some_and(|c| c.contains("[tool:pytest]"))
        || read_bounded(root, "tox.ini").is_some_and(|c| c.contains("[pytest]"))
        || read_bounded(root, "requirements.txt").is_some_and(|r| {
            r.lines()
                .any(|line| line.trim_start().to_ascii_lowercase().starts_with("pytest"))
        });
    let unittest_tests = exists(root, "tests") || exists(root, "test");
    if pytest_configured {
        let evidence = if exists(root, "pytest.ini") {
            "pytest.ini"
        } else if exists(root, "conftest.py") {
            "conftest.py"
        } else {
            marker
        };
        facts.check(
            Recipe {
                id: "pytest",
                executable: interpreter,
                args: &["-m", "pytest", "-q"],
                required: true,
                timeout_seconds: 1800,
                capabilities: &["python", "pytest"],
            },
            vec![format!("{id}:{evidence}#pytest")],
            Confidence::Inferred,
        );
    } else if unittest_tests {
        let directory = if exists(root, "tests") {
            "tests"
        } else {
            "test"
        };
        // When package.json scripts already supply the required check, the
        // repository is primarily JS/TS and the standard-library fallback is
        // only offered (ADR 0081).
        let node_required = facts
            .checks
            .iter()
            .any(|c| c.check.required && c.check.capabilities.iter().any(|cap| cap == "node"));
        facts.check(
            Recipe {
                id: "unittest",
                executable: interpreter,
                args: &["-m", "unittest", "-v"],
                required: !node_required,
                timeout_seconds: 1800,
                capabilities: &["python"],
            },
            vec![format!("{id}:{directory}/"), format!("{id}:{marker}")],
            Confidence::Inferred,
        );
        let detail = if node_required {
            format!(
                "no pytest configuration was found and package.json scripts supply the required check, so `{interpreter} -m unittest -v` was proposed as optional; make it required if `{directory}/` holds Python tests, or configure pytest and run discovery again"
            )
        } else {
            format!(
                "no pytest configuration was found, so `{interpreter} -m unittest -v` (standard-library discovery of test*.py from the repository root; `{directory}/` must be an importable package) was proposed; confirm it or configure pytest and run discovery again"
            )
        };
        facts.question(id, "python-tests", detail);
    } else {
        facts.question(
            id,
            "python-tests",
            "no pytest configuration or tests directory was found; add tests (tests/test_*.py for `python -m unittest -v`, or configure pytest), commit them and run discovery again",
        );
    }
    if project.contains("[tool.ruff") || exists(root, "ruff.toml") || exists(root, ".ruff.toml") {
        let evidence = if exists(root, "ruff.toml") {
            "ruff.toml"
        } else if exists(root, ".ruff.toml") {
            ".ruff.toml"
        } else {
            "pyproject.toml#[tool.ruff]"
        };
        facts.check(
            Recipe {
                id: "ruff",
                executable: "ruff",
                args: &["check", "."],
                required: false,
                timeout_seconds: 600,
                capabilities: &["python", "ruff", "lint"],
            },
            vec![format!("{id}:{evidence}")],
            Confidence::Observed,
        );
    }
    if project.contains("[tool.mypy") || exists(root, "mypy.ini") || exists(root, ".mypy.ini") {
        let evidence = if exists(root, "mypy.ini") {
            "mypy.ini"
        } else if exists(root, ".mypy.ini") {
            ".mypy.ini"
        } else {
            "pyproject.toml#[tool.mypy]"
        };
        facts.check(
            Recipe {
                id: "mypy",
                executable: "mypy",
                args: &["."],
                required: false,
                timeout_seconds: 1200,
                capabilities: &["python", "mypy", "typecheck"],
            },
            vec![format!("{id}:{evidence}")],
            Confidence::Observed,
        );
    }
    if exists(root, "uv.lock") {
        facts.evidence.push(format!("{id}:uv.lock"));
    }
}

fn dart(root: &Path, id: &str, facts: &mut Facts) {
    let Some(pubspec) = read_bounded(root, "pubspec.yaml") else {
        return;
    };
    if pubspec.contains("flutter") {
        facts.profile("flutter", format!("{id}:pubspec.yaml#flutter"));
        facts.check(
            Recipe {
                id: "flutter-test",
                executable: "flutter",
                args: &["test"],
                required: true,
                timeout_seconds: 1800,
                capabilities: &["flutter"],
            },
            vec![format!("{id}:pubspec.yaml")],
            Confidence::Inferred,
        );
        facts.check(
            Recipe {
                id: "flutter-analyze",
                executable: "flutter",
                args: &["analyze"],
                required: false,
                timeout_seconds: 900,
                capabilities: &["flutter"],
            },
            vec![format!("{id}:pubspec.yaml")],
            Confidence::Inferred,
        );
    } else {
        facts.profile("dart", format!("{id}:pubspec.yaml"));
        facts.check(
            Recipe {
                id: "dart-test",
                executable: "dart",
                args: &["test"],
                required: true,
                timeout_seconds: 1800,
                capabilities: &["dart"],
            },
            vec![format!("{id}:pubspec.yaml")],
            Confidence::Inferred,
        );
    }
}

/// Gradle alone means a JVM project; only an Android plugin selects the Android profile.
fn android(root: &Path, id: &str, facts: &mut Facts) {
    let wrapper = exists(root, "gradlew");
    let wrapper_bat = exists(root, "gradlew.bat");
    let present: Vec<&str> = [
        "build.gradle",
        "build.gradle.kts",
        "settings.gradle",
        "settings.gradle.kts",
    ]
    .into_iter()
    .filter(|name| exists(root, name))
    .collect();
    if !wrapper && !wrapper_bat && present.is_empty() {
        return;
    }
    let android_plugin = present.iter().find(|name| {
        read_bounded(root, name)
            .is_some_and(|text| text.contains("com.android") || text.contains("android {"))
    });
    let capabilities: &[&str] = match android_plugin {
        Some(file) => {
            facts.profile("android", format!("{id}:{file}#com.android"));
            &["jdk", "android-sdk"]
        }
        None => {
            let evidence = present.first().copied().unwrap_or("gradlew");
            facts.profile("gradle", format!("{id}:{evidence}"));
            &["jdk"]
        }
    };
    // Windows starts the wrapper's batch file; other hosts the shell script.
    let executable = if cfg!(windows) && wrapper_bat {
        "./gradlew.bat"
    } else if wrapper {
        "./gradlew"
    } else if wrapper_bat {
        "./gradlew.bat"
    } else {
        ""
    };
    if executable.is_empty() {
        facts.question(
            id,
            "gradle-wrapper",
            "Gradle build files exist without a wrapper; supply the gradle executable and recipe",
        );
        return;
    }
    let evidence = executable.trim_start_matches("./");
    if android_plugin.is_some() {
        facts.check(
            Recipe {
                id: "gradle-unit-test",
                executable,
                args: &["testDebugUnitTest"],
                required: true,
                timeout_seconds: 3600,
                capabilities,
            },
            vec![format!("{id}:{evidence}")],
            Confidence::Inferred,
        );
        facts.check(
            Recipe {
                id: "gradle-connected-test",
                executable,
                args: &["connectedAndroidTest"],
                required: false,
                timeout_seconds: 3600,
                capabilities: &["jdk", "android-sdk", "android-device"],
            },
            vec![format!("{id}:{evidence}")],
            Confidence::Inferred,
        );
        facts.question(
            id,
            "gradle-host",
            "Gradle unit tests need a JDK and the Android SDK (ANDROID_HOME) on the execution host; connectedAndroidTest also needs a connected device or running emulator (capability android-device) and stays optional until one is available; Windows hosts use gradlew.bat",
        );
    } else {
        facts.check(
            Recipe {
                id: "gradle-test",
                executable,
                args: &["test"],
                required: true,
                timeout_seconds: 3600,
                capabilities,
            },
            vec![format!("{id}:{evidence}")],
            Confidence::Inferred,
        );
        facts.question(
            id,
            "gradle-host",
            "Gradle tests need a JDK on the execution host; Windows hosts use gradlew.bat",
        );
    }
}

fn ios(root: &Path, id: &str, facts: &mut Facts) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut projects: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(".xcodeproj") || name.ends_with(".xcworkspace"))
        .take(8)
        .collect();
    if projects.is_empty() {
        return;
    }
    projects.sort();
    for project in &projects {
        facts.profile("ios", format!("{id}:{project}"));
    }
    // A workspace wraps its projects; prefer it when one exists.
    let container = projects
        .iter()
        .find(|name| name.ends_with(".xcworkspace"))
        .unwrap_or(&projects[0]);
    let flag = if container.ends_with(".xcworkspace") {
        "-workspace"
    } else {
        "-project"
    };
    let scheme = container
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(container)
        .to_owned();
    facts.check(
        Recipe {
            id: "xcodebuild-test",
            executable: "xcodebuild",
            args: &[
                "test",
                flag,
                container,
                "-scheme",
                &scheme,
                "-destination",
                "platform=iOS Simulator,name=iPhone 16",
            ],
            required: true,
            timeout_seconds: 3600,
            capabilities: &["xcode"],
        },
        vec![format!("{id}:{container}")],
        Confidence::Inferred,
    );
    facts.question(
        id,
        "ios-scheme",
        format!(
            "`xcodebuild test` needs an explicit shared scheme; `{scheme}` is a placeholder derived from {container}: replace it before confirming"
        ),
    );
    facts.question(
        id,
        "ios-destination",
        "the destination `platform=iOS Simulator,name=iPhone 16` is a placeholder; set a simulator installed on the Mac that runs the checks. The recipe runs only on macOS with Xcode (capability xcode) and is recorded blocked on any other host",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use luuna_domain::{DirtyState, RepositoryIdentity};
    use std::fs;

    fn observation(
        path: &Path,
        branch: Option<&str>,
        remote: Option<&str>,
    ) -> RepositoryObservation {
        RepositoryObservation {
            local_path: path.display().to_string(),
            identity: RepositoryIdentity {
                remote: remote.map(Into::into),
                push_remote: None,
                root_commits: vec!["c".repeat(40)],
                shallow: false,
            },
            head_commit: "d".repeat(40),
            branch: branch.map(Into::into),
            remote_default_branch: None,
            local_branches: vec!["main".into()],
            dirty: DirtyState::default(),
            git_version: "git version 2.43.0".into(),
            observed_at: "2026-10-17T00:00:00.000Z".into(),
        }
    }
    fn request(root: &Path, observation: RepositoryObservation) -> DiscoveryRequest {
        DiscoveryRequest {
            id: "discovery-1".into(),
            project_id: "fixture".into(),
            project_name: "Fixture".into(),
            manifest_revision: 1,
            created_at: "2026-10-17T00:00:00.000Z".into(),
            repositories: vec![RepositoryInput {
                repository_id: "app".into(),
                root: root.to_path_buf(),
                observation,
            }],
            host_capabilities: None,
        }
    }

    #[test]
    fn node_scripts_are_proposed_as_recipes_with_evidence_not_executed() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("executed");
        // Serialize through serde_json so Windows path separators stay valid JSON.
        let package = serde_json::json!({
            "name": "x",
            "scripts": {
                "test": format!("touch {} && vitest run", marker.display()),
                "typecheck": "tsc --noEmit",
            },
            "devDependencies": {"react": "19.0.0"},
        });
        fs::write(dir.path().join("package.json"), package.to_string()).unwrap();
        fs::write(dir.path().join("package-lock.json"), "{}").unwrap();
        fs::write(dir.path().join("tsconfig.json"), "{}").unwrap();
        let discovery = discover(request(
            dir.path(),
            observation(
                dir.path(),
                Some("main"),
                Some("https://example.invalid/x.git"),
            ),
        ))
        .unwrap();
        assert!(!marker.exists(), "discovery must never run repository text");
        let repo = &discovery.repositories[0];
        assert_eq!(repo.profiles, vec!["node", "typescript", "react"]);
        let test = repo
            .proposed_checks
            .iter()
            .find(|c| c.check.id == "npm-test")
            .unwrap();
        assert_eq!(test.check.executable, "npm");
        assert_eq!(test.check.args, vec!["test"]);
        assert!(test.check.required);
        assert_eq!(test.confidence, Confidence::Observed);
        assert!(test.evidence[0].contains("scripts.test = touch"));
        let typecheck = repo
            .proposed_checks
            .iter()
            .find(|c| c.check.id == "npm-typecheck")
            .unwrap();
        assert_eq!(typecheck.check.args, vec!["run", "typecheck"]);
        assert!(!typecheck.check.required);
        assert!(
            discovery.manifest_problems.is_empty(),
            "{:?}",
            discovery.manifest_problems
        );
        assert_eq!(
            discovery.proposed_manifest.repositories[0].remote,
            "https://example.invalid/x.git"
        );
        assert_eq!(
            discovery.proposed_manifest.repositories[0].default_branch,
            "main"
        );
        assert!(discovery.questions.is_empty(), "{:?}", discovery.questions);
    }

    #[test]
    fn unknown_stacks_and_missing_facts_become_questions_and_an_invalid_proposal() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("notes.txt"), "nothing to discover").unwrap();
        let mut detached = observation(dir.path(), None, None);
        detached.dirty.untracked = 1;
        detached.dirty.paths.push("notes.txt".into());
        let discovery = discover(request(dir.path(), detached)).unwrap();
        let topics: Vec<&str> = discovery
            .questions
            .iter()
            .map(|q| q.topic.as_str())
            .collect();
        for topic in [
            "dirty-checkout",
            "remote",
            "default-branch",
            "stack",
            "checks",
        ] {
            assert!(topics.contains(&topic), "{topics:?}");
        }
        assert_eq!(
            discovery.proposed_manifest.repositories[0].remote,
            "local:app"
        );
        assert_eq!(
            discovery.proposed_manifest.repositories[0].profiles,
            vec!["unrecognized"]
        );
        assert!(!discovery.manifest_problems.is_empty());
    }

    #[test]
    fn declared_package_manager_wins_and_conflicts_are_questions() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("package.json"),
            r#"{"packageManager":"pnpm@9.1.0","scripts":{"test":"vitest run"}}"#,
        )
        .unwrap();
        fs::write(dir.path().join("package-lock.json"), "{}").unwrap();
        let discovery = discover(request(
            dir.path(),
            observation(dir.path(), Some("main"), None),
        ))
        .unwrap();
        let test = discovery.repositories[0]
            .proposed_checks
            .iter()
            .find(|c| c.check.id == "pnpm-test")
            .unwrap();
        assert_eq!(test.check.executable, "pnpm");
        assert!(discovery
            .questions
            .iter()
            .any(|q| q.topic == "node-package-manager" && q.detail.contains("npm lockfile")));
        let both = tempfile::tempdir().unwrap();
        fs::write(
            both.path().join("package.json"),
            r#"{"scripts":{"test":"vitest run"}}"#,
        )
        .unwrap();
        fs::write(both.path().join("pnpm-lock.yaml"), "").unwrap();
        fs::write(both.path().join("package-lock.json"), "{}").unwrap();
        let discovery = discover(request(
            both.path(),
            observation(both.path(), Some("main"), None),
        ))
        .unwrap();
        assert!(discovery
            .questions
            .iter()
            .any(|q| q.topic == "node-package-manager" && q.detail.contains("coexist")));
    }

    #[test]
    fn gradle_without_an_android_plugin_is_a_jvm_project_and_symlinks_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("build.gradle.kts"), "plugins { java }\n").unwrap();
        fs::write(dir.path().join("gradlew"), "#!/bin/sh\n").unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(
            outside.path().join("package.json"),
            r#"{"scripts":{"test":"leak"}}"#,
        )
        .unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            outside.path().join("package.json"),
            dir.path().join("package.json"),
        )
        .unwrap();
        let discovery = discover(request(
            dir.path(),
            observation(dir.path(), Some("main"), None),
        ))
        .unwrap();
        let repo = &discovery.repositories[0];
        assert_eq!(repo.profiles, vec!["gradle"]);
        let gradle = repo
            .proposed_checks
            .iter()
            .find(|c| c.check.id == "gradle-test")
            .unwrap();
        assert_eq!(gradle.check.capabilities, vec!["jdk"]);
        assert!(
            !repo.evidence.iter().any(|e| e.contains("package.json")),
            "{:?}",
            repo.evidence
        );
        let android = tempfile::tempdir().unwrap();
        fs::write(
            android.path().join("build.gradle"),
            "plugins { id 'com.android.application' }\n",
        )
        .unwrap();
        let discovery = discover(request(
            android.path(),
            observation(android.path(), Some("main"), None),
        ))
        .unwrap();
        assert_eq!(discovery.repositories[0].profiles, vec!["android"]);
    }

    #[test]
    fn a_checked_out_feature_branch_is_never_a_silent_default() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("go.mod"), "module example.invalid/x\n").unwrap();
        let mut feature = observation(dir.path(), Some("feature/login"), None);
        feature.local_branches = vec!["feature/login".into(), "main".into()];
        let discovery = discover(request(dir.path(), feature)).unwrap();
        assert_eq!(
            discovery.proposed_manifest.repositories[0].default_branch,
            "main"
        );
        assert!(discovery
            .questions
            .iter()
            .any(|q| q.topic == "default-branch" && q.detail.contains("feature/login")));
        let mut only_feature = observation(dir.path(), Some("feature/login"), None);
        only_feature.local_branches = vec!["feature/login".into()];
        let discovery = discover(request(dir.path(), only_feature)).unwrap();
        assert_eq!(
            discovery.proposed_manifest.repositories[0].default_branch,
            "feature/login"
        );
        assert!(discovery
            .questions
            .iter()
            .any(|q| q.topic == "default-branch"));
    }

    #[test]
    fn evidence_read_from_uncommitted_files_is_inferred_and_questioned() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"vitest run"}}"#,
        )
        .unwrap();
        fs::write(dir.path().join("package-lock.json"), "{}").unwrap();
        fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        let mut dirty = observation(dir.path(), Some("main"), None);
        dirty.dirty.unstaged = 1;
        dirty.dirty.paths = vec!["package.json".into()];
        let discovery = discover(request(dir.path(), dirty)).unwrap();
        let checks = &discovery.repositories[0].proposed_checks;
        let npm = checks.iter().find(|c| c.check.id == "npm-test").unwrap();
        assert_eq!(npm.confidence, Confidence::Inferred);
        let cargo = checks.iter().find(|c| c.check.id == "cargo-test").unwrap();
        assert_eq!(cargo.confidence, Confidence::Observed);
        let question = discovery
            .questions
            .iter()
            .find(|q| q.topic == "uncommitted-evidence")
            .expect("uncommitted evidence is questioned");
        assert!(
            question.detail.contains("package.json"),
            "{}",
            question.detail
        );
        assert!(question.detail.contains("npm-test"), "{}", question.detail);
        assert!(
            !question.detail.contains("cargo-test"),
            "{}",
            question.detail
        );
        let mut clean = observation(dir.path(), Some("main"), None);
        clean.dirty.untracked = 1;
        clean.dirty.paths = vec!["notes.txt".into()];
        let discovery = discover(request(dir.path(), clean)).unwrap();
        assert!(discovery.repositories[0]
            .proposed_checks
            .iter()
            .filter(|c| c.check.id == "npm-test" || c.check.id == "cargo-test")
            .all(|c| c.confidence == Confidence::Observed));
        assert!(!discovery
            .questions
            .iter()
            .any(|q| q.topic == "uncommitted-evidence"));
    }

    #[test]
    fn questions_name_recoveries_that_exist() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("package.json"), r#"{"name":"x"}"#).unwrap();
        let discovery = discover(request(
            dir.path(),
            observation(dir.path(), Some("main"), None),
        ))
        .unwrap();
        let detail = |topic: &str| {
            discovery
                .questions
                .iter()
                .find(|q| q.topic == topic)
                .map(|q| q.detail.clone())
                .unwrap_or_else(|| panic!("{topic}: {:?}", discovery.questions))
        };
        let remote = detail("remote");
        assert!(
            remote.contains("POST /api/v1/projects/fixture/repositories/app/rebind"),
            "{remote}"
        );
        assert!(!remote.contains("re-register"), "{remote}");
        for topic in ["checks", "node-tests"] {
            let text = detail(topic);
            assert!(!text.contains("will be required"), "{text}");
            assert!(
                text.contains("does not create a testing-prerequisite task"),
                "{text}"
            );
            assert!(text.contains("run discovery again"), "{text}");
        }
    }

    #[test]
    fn rust_workspace_with_lockfile_is_pinned_and_bun_uses_run() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Cargo.toml"), "[workspace]\nmembers=[]\n").unwrap();
        fs::write(dir.path().join("Cargo.lock"), "").unwrap();
        fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"bun test"}}"#,
        )
        .unwrap();
        fs::write(dir.path().join("bun.lock"), "").unwrap();
        let discovery = discover(request(
            dir.path(),
            observation(dir.path(), Some("main"), None),
        ))
        .unwrap();
        let checks = &discovery.repositories[0].proposed_checks;
        let cargo = checks.iter().find(|c| c.check.id == "cargo-test").unwrap();
        assert_eq!(cargo.check.args, vec!["test", "--locked", "--workspace"]);
        let bun = checks.iter().find(|c| c.check.id == "bun-test").unwrap();
        assert_eq!(bun.check.args, vec!["run", "test"]);
        assert_eq!(discovery.repositories[0].profiles, vec!["rust", "node"]);
    }
}
