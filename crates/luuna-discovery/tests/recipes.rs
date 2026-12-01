//! ADR 0081: discovery proposes a required check from `package.json` scripts
//! (`test`, `typecheck`, `check`, `check:*`, `lint`, `build`) under the manager
//! the repository names, and from `justfile` and `Makefile` recipes named like
//! checks. Every fixture is synthetic; script and recipe bodies touch a marker
//! file, and the marker must not appear, because discovery reads files and
//! never runs them.
use luuna_discovery::{
    capabilities::probe_host_cached, discover, DiscoveryRequest, RepositoryInput,
};
use luuna_domain::{
    CapabilityStatus, Confidence, DirtyState, Discovery, HostCapabilities, ProposedCheck,
    RepositoryIdentity, RepositoryObservation,
};
use std::{fs, path::Path};

fn observation(path: &Path) -> RepositoryObservation {
    RepositoryObservation {
        local_path: path.display().to_string(),
        identity: RepositoryIdentity {
            remote: Some("https://example.invalid/fixture.git".into()),
            push_remote: None,
            root_commits: vec!["c".repeat(40)],
            shallow: false,
        },
        head_commit: "d".repeat(40),
        branch: Some("main".into()),
        remote_default_branch: None,
        local_branches: vec!["main".into()],
        dirty: DirtyState::default(),
        git_version: "git version 2.55.0".into(),
        observed_at: "2026-12-01T00:00:00.000Z".into(),
    }
}

fn discover_in(root: &Path, host: Option<HostCapabilities>) -> Discovery {
    discover(DiscoveryRequest {
        id: "discovery-1".into(),
        project_id: "fixture".into(),
        project_name: "Fixture".into(),
        manifest_revision: 1,
        created_at: "2026-12-01T00:00:00.000Z".into(),
        repositories: vec![RepositoryInput {
            repository_id: "app".into(),
            root: root.to_path_buf(),
            observation: observation(root),
        }],
        host_capabilities: host,
    })
    .unwrap()
}

fn ids(discovery: &Discovery) -> Vec<&str> {
    discovery.repositories[0]
        .proposed_checks
        .iter()
        .map(|c| c.check.id.as_str())
        .collect()
}

fn required(discovery: &Discovery) -> Vec<&str> {
    discovery.repositories[0]
        .proposed_checks
        .iter()
        .filter(|c| c.check.required)
        .map(|c| c.check.id.as_str())
        .collect()
}

fn check<'a>(discovery: &'a Discovery, id: &str) -> &'a ProposedCheck {
    discovery.repositories[0]
        .proposed_checks
        .iter()
        .find(|c| c.check.id == id)
        .unwrap_or_else(|| panic!("{id} not proposed; proposed: {:?}", ids(discovery)))
}

fn question<'a>(discovery: &'a Discovery, topic: &str) -> Option<&'a str> {
    discovery
        .questions
        .iter()
        .find(|q| q.topic == topic)
        .map(|q| q.detail.as_str())
}

fn write(root: &Path, name: &str, text: &str) {
    fs::write(root.join(name), text).unwrap();
}

/// A `package.json` with these scripts, serialized through serde_json so
/// Windows path separators in marker commands stay valid JSON.
fn package(root: &Path, scripts: serde_json::Value) {
    let package = serde_json::json!({"name": "fixture", "private": true, "scripts": scripts});
    write(root, "package.json", &package.to_string());
}

#[test]
fn pnpm_monorepo_without_a_test_script_requires_its_typecheck() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("executed");
    package(
        dir.path(),
        serde_json::json!({
            "typecheck": format!("touch {} && tsc -b", marker.display()),
            "build": "pnpm -r build",
            "check:product-content": "node scripts/check-product-content.mjs",
            "dev": "pnpm -r dev",
        }),
    );
    write(dir.path(), "pnpm-lock.yaml", "lockfileVersion: '9.0'\n");
    write(
        dir.path(),
        "pnpm-workspace.yaml",
        "packages:\n  - 'apps/*'\n",
    );
    write(dir.path(), "tsconfig.json", "{}");
    write(
        dir.path(),
        "pyproject.toml",
        "[project]\nname = \"tools\"\n",
    );
    let discovery = discover_in(dir.path(), None);
    assert!(!marker.exists(), "discovery must never run repository text");
    assert_eq!(required(&discovery), vec!["pnpm-typecheck"]);
    let typecheck = check(&discovery, "pnpm-typecheck");
    assert_eq!(typecheck.check.executable, "pnpm");
    assert_eq!(typecheck.check.args, vec!["run", "typecheck"]);
    assert_eq!(typecheck.confidence, Confidence::Inferred);
    assert!(
        typecheck.evidence[0].starts_with("app:package.json#scripts.typecheck = "),
        "{:?}",
        typecheck.evidence
    );
    let content = check(&discovery, "pnpm-check-product-content");
    assert_eq!(content.check.args, vec!["run", "check:product-content"]);
    assert_eq!(content.check.capabilities, vec!["node", "pnpm", "check"]);
    assert!(!content.check.required);
    assert_eq!(content.confidence, Confidence::Observed);
    assert!(!check(&discovery, "pnpm-build").check.required);
    assert!(discovery.repositories[0]
        .evidence
        .iter()
        .any(|e| e == "app:pnpm-workspace.yaml"));
    assert!(
        discovery.repositories[0].proposed_checks.iter().all(|c| !c
            .check
            .capabilities
            .iter()
            .any(|cap| cap == "python")
            && !c.check.executable.starts_with("python")),
        "{:?}",
        ids(&discovery)
    );
    let tests = question(&discovery, "node-tests").expect("node-tests question");
    assert!(tests.contains("pnpm run typecheck"), "{tests}");
    assert!(
        tests.contains("does not create a testing-prerequisite task"),
        "{tests}"
    );
    assert!(question(&discovery, "checks").is_none());
    assert!(
        discovery.manifest_problems.is_empty(),
        "{:?}",
        discovery.manifest_problems
    );
}

#[test]
fn a_test_script_stays_the_only_required_node_check() {
    let dir = tempfile::tempdir().unwrap();
    package(
        dir.path(),
        serde_json::json!({
            "test": "vitest run",
            "typecheck": "tsc --noEmit",
            "check": "biome check .",
            "lint": "eslint .",
            "build": "vite build",
        }),
    );
    write(dir.path(), "package-lock.json", "{}");
    let discovery = discover_in(dir.path(), None);
    assert_eq!(required(&discovery), vec!["npm-test"]);
    assert_eq!(
        check(&discovery, "npm-test").confidence,
        Confidence::Observed
    );
    let plain = check(&discovery, "npm-check");
    assert!(!plain.check.required);
    assert_eq!(plain.check.args, vec!["run", "check"]);
    assert_eq!(plain.check.capabilities, vec!["node", "npm", "check"]);
    assert_eq!(
        ids(&discovery),
        vec![
            "npm-test",
            "npm-typecheck",
            "npm-check",
            "npm-lint",
            "npm-build"
        ]
    );
    assert!(question(&discovery, "node-tests").is_none());
}

#[test]
fn without_a_test_script_the_first_of_typecheck_check_lint_build_is_required() {
    for (scripts, expected) in [
        (
            serde_json::json!({"check": "a", "lint": "b", "build": "c"}),
            "npm-check",
        ),
        (
            serde_json::json!({"check:b": "a", "check:a": "b", "build": "c"}),
            "npm-check-a",
        ),
        (serde_json::json!({"lint": "b", "build": "c"}), "npm-lint"),
        (serde_json::json!({"build": "c"}), "npm-build"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        package(dir.path(), scripts.clone());
        write(dir.path(), "package-lock.json", "{}");
        let discovery = discover_in(dir.path(), None);
        assert_eq!(required(&discovery), vec![expected], "{scripts}");
        assert_eq!(
            check(&discovery, expected).confidence,
            Confidence::Inferred,
            "{scripts}"
        );
        assert!(
            question(&discovery, "node-tests").is_some_and(|q| q.contains("proves that step")),
            "{scripts}"
        );
        assert!(
            discovery.manifest_problems.is_empty(),
            "{scripts}: {:?}",
            discovery.manifest_problems
        );
    }
}

#[test]
fn unsafe_or_excess_check_script_names_are_not_proposed() {
    let dir = tempfile::tempdir().unwrap();
    let long = format!("check:{}", "x".repeat(60));
    let mut scripts = serde_json::Map::new();
    for name in ["check:ok", "check:a/b", "check:bad\u{7}", "check:", &long] {
        scripts.insert(name.to_owned(), "true".into());
    }
    package(dir.path(), serde_json::Value::Object(scripts));
    write(dir.path(), "package-lock.json", "{}");
    let discovery = discover_in(dir.path(), None);
    assert_eq!(ids(&discovery), vec!["npm-check-ok"]);
    assert_eq!(required(&discovery), vec!["npm-check-ok"]);
    assert!(
        discovery.manifest_problems.is_empty(),
        "{:?}",
        discovery.manifest_problems
    );

    let many = tempfile::tempdir().unwrap();
    let scripts: serde_json::Map<String, serde_json::Value> = (0..12)
        .map(|n| (format!("check:c{n:02}"), "true".into()))
        .collect();
    package(many.path(), serde_json::Value::Object(scripts));
    write(many.path(), "package-lock.json", "{}");
    let discovery = discover_in(many.path(), None);
    let expected: Vec<String> = (0..8).map(|n| format!("npm-check-c{n:02}")).collect();
    assert_eq!(ids(&discovery), expected);
    assert!(
        discovery.manifest_problems.is_empty(),
        "{:?}",
        discovery.manifest_problems
    );
}

#[test]
fn the_script_runner_follows_the_declared_manager_or_lockfile() {
    let yarn = tempfile::tempdir().unwrap();
    package(
        yarn.path(),
        serde_json::json!({"typecheck": "tsc --noEmit"}),
    );
    write(yarn.path(), "yarn.lock", "");
    let discovery = discover_in(yarn.path(), None);
    let typecheck = check(&discovery, "yarn-typecheck");
    assert_eq!(typecheck.check.executable, "yarn");
    assert_eq!(typecheck.check.args, vec!["run", "typecheck"]);
    assert!(typecheck.check.required);

    let bun = tempfile::tempdir().unwrap();
    package(bun.path(), serde_json::json!({"test": "bun test"}));
    write(bun.path(), "bun.lock", "");
    let discovery = discover_in(bun.path(), None);
    assert_eq!(
        check(&discovery, "bun-test").check.args,
        vec!["run", "test"]
    );

    let npm = tempfile::tempdir().unwrap();
    package(npm.path(), serde_json::json!({"lint": "eslint ."}));
    write(npm.path(), "package-lock.json", "{}");
    let discovery = discover_in(npm.path(), None);
    assert_eq!(required(&discovery), vec!["npm-lint"]);

    let declared = tempfile::tempdir().unwrap();
    write(
        declared.path(),
        "package.json",
        r#"{"packageManager":"yarn@4.5.0","scripts":{"check":"biome check ."}}"#,
    );
    write(declared.path(), "pnpm-lock.yaml", "");
    let discovery = discover_in(declared.path(), None);
    assert_eq!(required(&discovery), vec!["yarn-check"]);

    let workspace = tempfile::tempdir().unwrap();
    package(
        workspace.path(),
        serde_json::json!({"build": "pnpm -r build"}),
    );
    write(workspace.path(), "pnpm-workspace.yaml", "packages: []\n");
    let discovery = discover_in(workspace.path(), None);
    let build = check(&discovery, "pnpm-build");
    assert_eq!(build.check.executable, "pnpm");
    assert!(build.check.required);
    let lockfile = question(&discovery, "node-lockfile").expect("node-lockfile question");
    assert!(lockfile.contains("pnpm-workspace.yaml"), "{lockfile}");
    assert!(discovery.repositories[0]
        .evidence
        .iter()
        .any(|e| e == "app:pnpm-workspace.yaml"));
}

#[test]
fn a_notes_vault_with_only_a_just_recipe_requires_it() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("executed");
    fs::create_dir(dir.path().join("notes")).unwrap();
    write(dir.path(), "notes/index.md", "# Notes\n");
    write(
        dir.path(),
        "justfile",
        &format!(
            "set shell := [\"bash\", \"-uc\"]\n\
             alias vc := vault-check\n\
             export VAULT := \"notes\"\n\
             \n\
             # Validate links and front matter.\n\
             vault-check:\n    touch {}\n    ./scripts/check-links notes\n\
             \n\
             _private-check:\n    echo private\n\
             \n\
             [private]\n\
             format:\n    prettier --write notes\n",
            marker.display()
        ),
    );
    let discovery = discover_in(dir.path(), None);
    assert!(!marker.exists(), "discovery must never run repository text");
    assert_eq!(discovery.repositories[0].profiles, vec!["just"]);
    assert_eq!(ids(&discovery), vec!["just-vault-check"]);
    let vault = check(&discovery, "just-vault-check");
    assert_eq!(vault.check.executable, "just");
    assert_eq!(vault.check.args, vec!["vault-check"]);
    assert_eq!(vault.check.capabilities, vec!["just", "check"]);
    assert!(vault.check.required);
    assert_eq!(vault.confidence, Confidence::Inferred);
    assert_eq!(vault.evidence, vec!["app:justfile#vault-check"]);
    let recipe = question(&discovery, "task-recipe").expect("task-recipe question");
    assert!(recipe.contains("just vault-check"), "{recipe}");
    assert!(
        recipe.contains("does not create a testing-prerequisite task"),
        "{recipe}"
    );
    assert!(question(&discovery, "stack").is_none());
    assert!(question(&discovery, "checks").is_none());
    assert!(
        discovery.manifest_problems.is_empty(),
        "{:?}",
        discovery.manifest_problems
    );
}

#[test]
fn makefile_targets_named_like_checks_are_proposed_and_test_is_required() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("executed");
    write(
        dir.path(),
        "Makefile",
        &format!(
            ".PHONY: all build test lint check-format\n\
             \n\
             CC := cc\n\
             URL = http://example.invalid:8080/health\n\
             \n\
             all: build\n\
             \n\
             build:\n\ttouch {}\n\
             \n\
             test: build\n\t./run-tests\n\
             \n\
             lint:\n\t./lint\n\
             \n\
             check-format:\n\t./fmt --check\n\
             \n\
             %.o: %.c\n\t$(CC) -c $<\n\
             \n\
             $(OUT): build\n\tcp a b\n",
            marker.display()
        ),
    );
    let discovery = discover_in(dir.path(), None);
    assert!(!marker.exists(), "discovery must never run repository text");
    assert_eq!(
        ids(&discovery),
        vec!["make-test", "make-check-format", "make-lint"]
    );
    let test = check(&discovery, "make-test");
    assert!(test.check.required);
    assert_eq!(test.confidence, Confidence::Observed);
    assert_eq!(test.evidence, vec!["app:Makefile#test"]);
    assert_eq!(test.check.executable, "make");
    assert_eq!(test.check.args, vec!["test"]);
    assert_eq!(test.check.timeout_seconds, 1800);
    assert_eq!(test.check.capabilities, vec!["make", "test"]);
    assert_eq!(
        check(&discovery, "make-check-format").check.capabilities,
        vec!["make", "check"]
    );
    assert_eq!(
        check(&discovery, "make-lint").check.capabilities,
        vec!["make", "lint"]
    );
    assert_eq!(required(&discovery), vec!["make-test"]);
    assert_eq!(discovery.repositories[0].profiles, vec!["make"]);
    assert!(question(&discovery, "task-recipe").is_some_and(|q| q.contains("make test")));
    assert!(
        discovery.manifest_problems.is_empty(),
        "{:?}",
        discovery.manifest_problems
    );
}

#[test]
fn task_recipes_stay_optional_when_a_stack_check_is_required() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "Cargo.toml", "[package]\nname = \"x\"\n");
    write(dir.path(), "Cargo.lock", "");
    write(
        dir.path(),
        "justfile",
        "test:\n    cargo test\n\nlint:\n    cargo clippy\n",
    );
    let discovery = discover_in(dir.path(), None);
    assert_eq!(required(&discovery), vec!["cargo-test"]);
    assert!(!check(&discovery, "just-test").check.required);
    assert!(!check(&discovery, "just-lint").check.required);
    assert_eq!(discovery.repositories[0].profiles, vec!["rust", "just"]);
    assert!(question(&discovery, "task-recipe").is_none());

    let both = tempfile::tempdir().unwrap();
    write(both.path(), "Makefile", "test:\n\t./run-tests\n");
    write(both.path(), "justfile", "check:\n    ./check\n");
    let discovery = discover_in(both.path(), None);
    assert_eq!(required(&discovery), vec!["make-test"]);
    assert!(!check(&discovery, "just-check").check.required);
    assert_eq!(discovery.repositories[0].profiles, vec!["make", "just"]);
}

#[test]
fn a_required_node_script_makes_the_unittest_fallback_optional() {
    let dir = tempfile::tempdir().unwrap();
    package(dir.path(), serde_json::json!({"test": "node --test"}));
    write(dir.path(), "package-lock.json", "{}");
    write(dir.path(), "pyproject.toml", "[project]\nname = \"x\"\n");
    fs::create_dir(dir.path().join("tests")).unwrap();
    write(dir.path(), "tests/__init__.py", "");
    let discovery = discover_in(dir.path(), None);
    assert_eq!(required(&discovery), vec!["npm-test"]);
    assert!(!check(&discovery, "unittest").check.required);
    let python = question(&discovery, "python-tests").expect("python-tests question");
    assert!(python.contains("optional"), "{python}");

    let unscripted = tempfile::tempdir().unwrap();
    write(unscripted.path(), "package.json", r#"{"name":"x"}"#);
    write(
        unscripted.path(),
        "pyproject.toml",
        "[project]\nname = \"x\"\n",
    );
    fs::create_dir(unscripted.path().join("tests")).unwrap();
    write(unscripted.path(), "tests/__init__.py", "");
    let discovery = discover_in(unscripted.path(), None);
    assert_eq!(required(&discovery), vec!["unittest"]);
}

#[test]
fn task_recipe_annotation_follows_the_host_probe() {
    let host = probe_host_cached();
    assert!(host.tool("just").is_some(), "just is probed");
    assert!(host.tool("make").is_some(), "make is probed");
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "justfile", "test:\n    ./run-tests\n");
    write(dir.path(), "Makefile", "check:\n\t./check\n");
    let discovery = discover_in(dir.path(), Some(host.clone()));
    for (id, tool) in [("just-test", "just"), ("make-check", "make")] {
        let proposed = check(&discovery, id);
        if host.available(tool) {
            assert_eq!(
                proposed.capability,
                Some(CapabilityStatus::Available),
                "{id}"
            );
            assert!(proposed.missing_tools.is_empty(), "{id}");
        } else {
            assert_eq!(proposed.capability, Some(CapabilityStatus::Missing), "{id}");
            assert_eq!(proposed.missing_tools, vec![tool], "{id}");
            let missing = discovery
                .questions
                .iter()
                .find(|q| q.topic == "missing-tool" && q.detail.contains(&format!("`{tool}`")))
                .unwrap_or_else(|| panic!("no missing-tool question for {tool}"));
            assert!(missing.detail.contains(id), "{}", missing.detail);
        }
    }
}

#[cfg(unix)]
#[test]
fn linked_task_runner_files_are_not_read() {
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "justfile", "test:\n    ./run-tests\n");
    write(outside.path(), "Makefile", "check:\n\t./check\n");
    let dir = tempfile::tempdir().unwrap();
    for name in ["justfile", "Makefile"] {
        std::os::unix::fs::symlink(outside.path().join(name), dir.path().join(name)).unwrap();
    }
    let discovery = discover_in(dir.path(), None);
    assert_eq!(discovery.repositories[0].profiles, vec!["unrecognized"]);
    assert!(ids(&discovery).is_empty(), "{:?}", ids(&discovery));
}
