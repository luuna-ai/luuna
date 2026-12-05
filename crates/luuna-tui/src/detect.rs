//! Proposes test commands from a repository's own files, so the manifest step can offer
//! choices instead of asking for a command (owner feedback C2). Only fixed, top-level file
//! names are read, each bounded; nothing is executed.
//!
//! `package.json` scripts, Makefile targets and justfile recipes follow the rules of the
//! runtime's discovery (`luuna-discovery`, ADR 0081), kept here as a copy because this crate
//! does not depend on that one.
use std::path::Path;

/// One proposed command and the file that suggested it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub command: String,
    pub because: String,
}

const LIMIT: u64 = 1024 * 1024;

fn read(root: &Path, name: &str) -> Option<String> {
    let path = root.join(name);
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > LIMIT {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn exists(root: &Path, name: &str) -> bool {
    std::fs::symlink_metadata(root.join(name)).is_ok_and(|m| m.is_file())
}

/// At most this many `check:*` scripts are offered.
const MAX_CHECK_SCRIPTS: usize = 8;
/// At most this many targets or recipes are offered from one Makefile or justfile.
const MAX_RECIPES_PER_FILE: usize = 8;
/// Longest Makefile target or justfile recipe name offered.
const MAX_RECIPE_NAME_BYTES: usize = 48;
/// The Makefile names make reads, in its order.
const MAKE_FILES: [&str; 3] = ["GNUmakefile", "makefile", "Makefile"];
/// The justfile names this guide reads; just itself reads the only one a root has.
const JUST_FILES: [&str; 3] = ["justfile", "Justfile", ".justfile"];

fn add(out: &mut Vec<Suggestion>, command: String, because: String) {
    if !out.iter().any(|s| s.command == command) {
        out.push(Suggestion { command, because });
    }
}

/// The manager that runs `package.json` scripts: a supported `packageManager`
/// declaration, then the lockfile, then `pnpm-workspace.yaml`, then npm.
fn node_manager(root: &Path, package: &serde_json::Value) -> &'static str {
    let declared = package["packageManager"].as_str().and_then(|value| {
        let name = value.split('@').next().unwrap_or_default();
        ["npm", "pnpm", "yarn", "bun"]
            .into_iter()
            .find(|known| *known == name)
    });
    declared.unwrap_or_else(|| {
        [
            ("bun.lock", "bun"),
            ("bun.lockb", "bun"),
            ("pnpm-lock.yaml", "pnpm"),
            ("yarn.lock", "yarn"),
            ("package-lock.json", "npm"),
            ("pnpm-workspace.yaml", "pnpm"),
        ]
        .into_iter()
        .find(|(file, _)| exists(root, file))
        .map_or("npm", |(_, manager)| manager)
    })
}

/// A `check:<suffix>` script name that is safe to offer as a command argument.
fn check_script_name(name: &str) -> bool {
    name.len() <= 56
        && name.strip_prefix("check:").is_some_and(|suffix| {
            !suffix.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.'))
        })
}

/// The scripts offered as checks with their bodies, in the order `test`, `typecheck`,
/// `check`, `check:*` (sorted, bounded), `lint`, `build`. Empty bodies and npm's
/// placeholder test are skipped.
fn node_scripts(package: &serde_json::Value) -> Vec<(String, String)> {
    let Some(scripts) = package["scripts"].as_object() else {
        return Vec::new();
    };
    let body = |name: &str| {
        scripts
            .get(name)
            .and_then(|value| value.as_str())
            .filter(|body| !body.trim().is_empty() && !body.contains("no test specified"))
            .map(str::to_owned)
    };
    let mut check_scripts: Vec<&str> = scripts
        .keys()
        .map(String::as_str)
        .filter(|name| check_script_name(name) && body(name).is_some())
        .collect();
    check_scripts.sort_unstable();
    check_scripts.truncate(MAX_CHECK_SCRIPTS);
    ["test", "typecheck", "check"]
        .into_iter()
        .chain(check_scripts)
        .chain(["lint", "build"])
        .filter_map(|name| body(name).map(|body| (name.to_owned(), body)))
        .collect()
}

/// 1-48 bytes of ASCII alphanumerics, `-`, `_` and `.`, starting with an alphanumeric
/// (not a just-private `_x` recipe or a make special `.X` target).
fn valid_recipe_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_RECIPE_NAME_BYTES
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// How strongly a target or recipe name says it checks the repository.
fn recipe_rank(name: &str) -> Option<u8> {
    if !valid_recipe_name(name) {
        return None;
    }
    match name {
        "test" => Some(0),
        "check" => Some(1),
        "verify" => Some(2),
        "lint" => Some(4),
        _ if name.strip_suffix("-check").is_some_and(|s| !s.is_empty())
            || name.strip_prefix("check-").is_some_and(|s| !s.is_empty()) =>
        {
            Some(3)
        }
        _ => None,
    }
}

/// Justfile recipe headers (`name:`, `name arg:`, `@name:`) with their line; comments,
/// attributes, indented bodies and assignments (`alias x := y`, `X := 1`) are skipped.
fn just_recipes(text: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for (line, raw) in text.lines().enumerate() {
        if raw.is_empty() || raw.starts_with(|c: char| c.is_whitespace() || c == '#' || c == '[') {
            continue;
        }
        let header = raw.strip_prefix('@').unwrap_or(raw);
        let end = header
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .unwrap_or(header.len());
        let (name, rest) = header.split_at(end);
        if name.is_empty() || !rest.starts_with([':', ' ', '\t']) {
            continue;
        }
        match rest.find(':') {
            Some(colon) if !rest[colon + 1..].starts_with('=') => out.push((name.to_owned(), line)),
            _ => {}
        }
    }
    out
}

/// Makefile rule targets with their line; recipe lines, comments, assignments,
/// target-specific variables, pattern rules and computed targets are skipped.
fn make_targets(text: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for (line, raw) in text.lines().enumerate() {
        if raw.is_empty() || raw.starts_with(['\t', ' ', '#']) {
            continue;
        }
        let Some(colon) = raw.find(':') else {
            continue;
        };
        let from = &raw[colon..];
        if from.starts_with(":=") || from.starts_with("::=") || from.starts_with(":::=") {
            continue;
        }
        let head = &raw[..colon];
        if head.contains(['=', '$', '%', '(']) {
            continue;
        }
        if raw[colon + 1..]
            .split(';')
            .next()
            .unwrap_or_default()
            .contains('=')
        {
            continue;
        }
        out.extend(
            head.split_whitespace()
                .filter(|word| valid_recipe_name(word))
                .map(|word| (word.to_owned(), line)),
        );
    }
    out
}

/// The check-like names of one file, deduplicated, sorted by rank and then line, bounded.
fn check_recipes(names: Vec<(String, usize)>) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    let mut ranked: Vec<(u8, usize, String)> = names
        .into_iter()
        .filter_map(|(name, line)| {
            let rank = recipe_rank(&name)?;
            seen.insert(name.clone()).then_some((rank, line, name))
        })
        .collect();
    ranked.sort();
    ranked.truncate(MAX_RECIPES_PER_FILE);
    ranked.into_iter().map(|(_, _, name)| name).collect()
}

/// A name just would read as its justfile: `justfile` or `.justfile`, in any letter case.
fn is_just_candidate(name: &str) -> bool {
    name.eq_ignore_ascii_case("justfile") || name.eq_ignore_ascii_case(".justfile")
}

/// The Makefile make reads: the first of [`MAKE_FILES`] the root lists under exactly that
/// name, whatever that entry is (the listing keeps a case-insensitive file system from
/// matching `Makefile` to a file called `makefile`).
fn make_file(listed: &[String]) -> Option<&'static str> {
    MAKE_FILES
        .into_iter()
        .find(|file| listed.iter().any(|name| name == file))
}

/// The justfile just reads: the one entry named `justfile` or `.justfile` in any letter
/// case, when it is one of [`JUST_FILES`]; just refuses a root with several.
fn just_file(listed: &[String]) -> Option<&'static str> {
    let mut candidates = listed.iter().filter(|name| is_just_candidate(name));
    let only = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    JUST_FILES.into_iter().find(|file| file == only)
}

/// The Python interpreter this host runs, chosen as the runtime's discovery
/// chooses it: `python` first on Windows, otherwise `python3` when it is on
/// PATH, then `python`; `python3` (Unix) or `python` (Windows) when neither is.
/// The executor runs the exact name, with no fallback between the two.
pub fn python_executable() -> &'static str {
    let on_path = |name: &str| {
        std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path).any(|dir| {
                let file = dir.join(name);
                file.is_file() || (cfg!(windows) && file.with_extension("exe").is_file())
            })
        })
    };
    match (on_path("python3"), on_path("python")) {
        (_, true) if cfg!(windows) => "python",
        (true, _) => "python3",
        (_, true) => "python",
        _ if cfg!(windows) => "python",
        _ => "python3",
    }
}

/// Likely test commands for the repository at `root`, most specific first.
pub fn test_commands(root: &Path) -> Vec<Suggestion> {
    test_commands_with(root, python_executable())
}

/// [`test_commands`] with the Python interpreter given.
fn test_commands_with(root: &Path, python: &str) -> Vec<Suggestion> {
    let mut out: Vec<Suggestion> = Vec::new();
    let package = read(root, "package.json")
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    if let Some(package) = package {
        let manager = node_manager(root, &package);
        for (name, body) in node_scripts(&package) {
            if name == "test" {
                let command = if manager == "bun" {
                    "bun run test".to_owned()
                } else {
                    format!("{manager} test")
                };
                add(&mut out, command, format!("package.json runs `{body}`"));
            } else {
                add(
                    &mut out,
                    format!("{manager} run {name}"),
                    format!("package.json scripts.{name} runs `{body}`"),
                );
            }
        }
    }
    // A repository whose package.json scripts offer a check is primarily JS/TS: the
    // standard-library Python fallback would be a wrong first suggestion there.
    let scripts_offered = !out.is_empty();
    if let Some(text) = read(root, "Cargo.toml") {
        if text.lines().any(|line| line.trim() == "[workspace]") {
            add(
                &mut out,
                "cargo test --workspace".into(),
                "Cargo.toml declares a workspace".into(),
            );
        } else {
            add(&mut out, "cargo test".into(), "Cargo.toml (Rust)".into());
        }
    }
    if exists(root, "go.mod") {
        add(&mut out, "go test ./...".into(), "go.mod (Go)".into());
    }
    let pyproject = read(root, "pyproject.toml");
    let pytest = exists(root, "pytest.ini")
        || exists(root, "conftest.py")
        || pyproject
            .as_deref()
            .is_some_and(|t| t.contains("[tool.pytest") || t.contains("pytest"))
        || read(root, "setup.cfg").is_some_and(|t| t.contains("[tool:pytest]"))
        || read(root, "tox.ini").is_some_and(|t| t.contains("[pytest]"));
    if pytest {
        add(
            &mut out,
            format!("{python} -m pytest"),
            "pytest is configured".into(),
        );
    } else if (pyproject.is_some() || exists(root, "setup.py")) && !scripts_offered {
        add(
            &mut out,
            format!("{python} -m unittest -v"),
            "a Python project without pytest".into(),
        );
    }
    if exists(root, "pom.xml") {
        add(&mut out, "mvn test".into(), "pom.xml (Maven)".into());
    }
    if exists(root, "gradlew") {
        add(
            &mut out,
            "./gradlew test".into(),
            "the Gradle wrapper".into(),
        );
    } else if exists(root, "build.gradle") || exists(root, "build.gradle.kts") {
        add(
            &mut out,
            "gradle test".into(),
            "build.gradle (Gradle)".into(),
        );
    }
    let dotnet = std::fs::read_dir(root).ok().is_some_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            (name.ends_with(".sln") || name.ends_with(".csproj") || name.ends_with(".fsproj"))
                && entry.file_type().is_ok_and(|t| t.is_file())
        })
    });
    if dotnet {
        add(
            &mut out,
            "dotnet test".into(),
            "a .NET solution or project".into(),
        );
    }
    let listed: Vec<String> = std::fs::read_dir(root)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| MAKE_FILES.contains(&name.as_str()) || is_just_candidate(name))
                .collect()
        })
        .unwrap_or_default();
    // Only the file the runner itself reads: one this guide cannot read hides the files
    // behind it, because the runner would never read those.
    if let Some(text) = make_file(&listed).and_then(|file| read(root, file)) {
        for name in check_recipes(make_targets(&text)) {
            let because = if name == "test" {
                "the Makefile has a test target".to_owned()
            } else {
                format!("the Makefile has a `{name}` target")
            };
            add(&mut out, format!("make {name}"), because);
        }
    }
    if let Some(text) = just_file(&listed).and_then(|file| read(root, file)) {
        for name in check_recipes(just_recipes(&text)) {
            let because = if name == "test" {
                "the justfile has a test recipe".to_owned()
            } else {
                format!("the justfile has a `{name}` recipe")
            };
            add(&mut out, format!("just {name}"), because);
        }
    }
    // Dotfiles, config and script repositories have no test suite; a hook runner they already
    // configure, or a syntax check of their top-level setup script, is a fair first check.
    if exists(root, ".pre-commit-config.yaml") {
        add(
            &mut out,
            "pre-commit run --all-files".into(),
            ".pre-commit-config.yaml".into(),
        );
    }
    if out.is_empty() {
        for script in SETUP_SCRIPTS {
            if exists(root, script) {
                add(
                    &mut out,
                    format!("bash -n {script}"),
                    format!("a syntax check of {script} (no test suite found)"),
                );
            }
        }
    }
    out
}

/// Top-level setup scripts of dotfiles and config repositories, offered a syntax check.
const SETUP_SCRIPTS: [&str; 3] = ["install.sh", "bootstrap.sh", "setup.sh"];

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        dir
    }

    fn commands(files: &[(&str, &str)]) -> Vec<String> {
        test_commands_with(repo(files).path(), "python")
            .into_iter()
            .map(|s| s.command)
            .collect()
    }

    #[test]
    fn dotfiles_get_a_syntax_check_of_their_setup_script() {
        assert_eq!(
            commands(&[("install.sh", "echo hi\n")]),
            vec!["bash -n install.sh"]
        );
        assert_eq!(
            commands(&[
                (".pre-commit-config.yaml", "repos: []\n"),
                ("install.sh", "")
            ]),
            vec!["pre-commit run --all-files"]
        );
        assert!(commands(&[("README.md", "x")]).is_empty());
    }

    #[test]
    fn python_checks_name_the_host_interpreter() {
        let dir = repo(&[("pytest.ini", "")]);
        let command = &test_commands_with(dir.path(), "python3")[0].command;
        assert_eq!(command, "python3 -m pytest");
        assert!(["python", "python3"].contains(&python_executable()));
    }

    #[test]
    fn each_ecosystem_proposes_its_usual_command() {
        assert_eq!(commands(&[("Cargo.toml", "[package]")]), ["cargo test"]);
        assert_eq!(
            commands(&[("Cargo.toml", "[workspace]\nmembers = [\"a\"]")]),
            ["cargo test --workspace"]
        );
        assert_eq!(commands(&[("go.mod", "module x")]), ["go test ./..."]);
        assert_eq!(commands(&[("pom.xml", "<project/>")]), ["mvn test"]);
        assert_eq!(commands(&[("build.gradle", "")]), ["gradle test"]);
        assert_eq!(
            commands(&[("build.gradle", ""), ("gradlew", "")]),
            ["./gradlew test"]
        );
        assert_eq!(commands(&[("App.sln", "")]), ["dotnet test"]);
        assert_eq!(commands(&[("pytest.ini", "")]), ["python -m pytest"]);
        assert_eq!(
            commands(&[("pyproject.toml", "[tool.pytest.ini_options]")]),
            ["python -m pytest"]
        );
        assert_eq!(
            commands(&[("pyproject.toml", "[project]\nname = \"x\"")]),
            ["python -m unittest -v"]
        );
        assert_eq!(
            commands(&[("Makefile", "build:\n\ttrue\ntest: build\n\ttrue\n")]),
            ["make test"]
        );
        assert_eq!(
            commands(&[("justfile", "test *args:\n    cargo test")]),
            ["just test"]
        );
        assert!(commands(&[("Makefile", "TESTS := a\nbuild:\n")]).is_empty());
        assert!(commands(&[("README.md", "# x")]).is_empty());
    }

    #[test]
    fn node_uses_the_lockfiles_manager_and_skips_the_npm_placeholder() {
        let pkg = r#"{"scripts":{"test":"vitest run"}}"#;
        assert_eq!(commands(&[("package.json", pkg)]), ["npm test"]);
        assert_eq!(
            commands(&[("package.json", pkg), ("pnpm-lock.yaml", "")]),
            ["pnpm test"]
        );
        assert_eq!(
            commands(&[("package.json", pkg), ("yarn.lock", "")]),
            ["yarn test"]
        );
        let placeholder = r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#;
        assert!(commands(&[("package.json", placeholder)]).is_empty());
        assert!(commands(&[("package.json", "not json")]).is_empty());
        let found = test_commands(repo(&[("package.json", pkg)]).path());
        assert_eq!(found[0].because, "package.json runs `vitest run`");
    }

    #[test]
    fn several_ecosystems_are_all_offered_once() {
        let pkg = r#"{"scripts":{"test":"jest"}}"#;
        assert_eq!(
            commands(&[
                ("package.json", pkg),
                ("Cargo.toml", ""),
                ("justfile", "test:\n  cargo test")
            ]),
            ["npm test", "cargo test", "just test"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn linked_files_are_not_read() {
        let outside = repo(&[("Cargo.toml", "")]);
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("Cargo.toml"),
            dir.path().join("Cargo.toml"),
        )
        .unwrap();
        assert!(test_commands(dir.path()).is_empty());
    }

    #[test]
    fn a_pnpm_monorepo_offers_its_scripts_and_no_python_fallback() {
        let pkg = r#"{"scripts":{"typecheck":"tsc -b","build":"pnpm -r build","check:product-content":"node scripts/check-product-content.mjs","dev":"pnpm -r dev"}}"#;
        let files = [
            ("package.json", pkg),
            ("pnpm-lock.yaml", "lockfileVersion: '9.0'\n"),
            ("pnpm-workspace.yaml", "packages:\n  - 'apps/*'\n"),
            ("pyproject.toml", "[project]\nname = \"tools\"\n"),
        ];
        assert_eq!(
            commands(&files),
            [
                "pnpm run typecheck",
                "pnpm run check:product-content",
                "pnpm run build"
            ]
        );
        let found = test_commands_with(repo(&files).path(), "python");
        assert_eq!(
            found[1].because,
            "package.json scripts.check:product-content runs `node scripts/check-product-content.mjs`"
        );
    }

    #[test]
    fn every_check_script_follows_the_lockfile_manager() {
        let pkg = r#"{"scripts":{"build":"vite build","lint":"eslint .","check":"biome check .","typecheck":"tsc --noEmit","test":"vitest run"}}"#;
        for (lockfile, expected) in [
            (
                "package-lock.json",
                [
                    "npm test",
                    "npm run typecheck",
                    "npm run check",
                    "npm run lint",
                    "npm run build",
                ],
            ),
            (
                "yarn.lock",
                [
                    "yarn test",
                    "yarn run typecheck",
                    "yarn run check",
                    "yarn run lint",
                    "yarn run build",
                ],
            ),
            (
                "bun.lock",
                [
                    "bun run test",
                    "bun run typecheck",
                    "bun run check",
                    "bun run lint",
                    "bun run build",
                ],
            ),
        ] {
            assert_eq!(
                commands(&[("package.json", pkg), (lockfile, "")]),
                expected,
                "{lockfile}"
            );
        }
        let declared = r#"{"packageManager":"pnpm@9.15.0","scripts":{"test":"vitest run"}}"#;
        assert_eq!(
            commands(&[("package.json", declared), ("yarn.lock", "")]),
            ["pnpm test"]
        );
        let build = r#"{"scripts":{"build":"tsc -b"}}"#;
        assert_eq!(
            commands(&[
                ("package.json", build),
                ("pnpm-workspace.yaml", "packages: []\n")
            ]),
            ["pnpm run build"]
        );
    }

    #[test]
    fn just_and_make_recipes_named_like_checks_are_offered() {
        let vault = "set shell := [\"bash\", \"-uc\"]\nalias vc := vault-check\nexport VAULT := \"notes\"\n\nvault-check:\n    ./scripts/check-links notes\n\n_private-check:\n    echo private\n\n[private]\nformat:\n    prettier --write notes\n";
        assert_eq!(commands(&[("justfile", vault)]), ["just vault-check"]);
        let found = test_commands_with(repo(&[("justfile", vault)]).path(), "python");
        assert_eq!(found[0].because, "the justfile has a `vault-check` recipe");
        let makefile = ".PHONY: all lint check verify check-links\nCC := cc\nall: lint check\nlint:\n\t./lint\ncheck-links:\n\t./links\nverify: check\n\t./verify\ncheck:\n\t./check\n%.o: %.c\n\tcc -c $<\n";
        assert_eq!(
            commands(&[("Makefile", makefile)]),
            ["make check", "make verify", "make check-links", "make lint"]
        );
        let found = test_commands_with(repo(&[("Makefile", makefile)]).path(), "python");
        assert_eq!(found[0].because, "the Makefile has a `check` target");
        let assignments =
            "alias t := test\nset positional-arguments := true\nexport X := \"a:b\"\n";
        assert!(commands(&[("justfile", assignments)]).is_empty());
    }

    #[test]
    fn configured_pytest_is_still_offered_beside_node_scripts() {
        assert_eq!(
            commands(&[
                ("package.json", r#"{"scripts":{"test":"jest"}}"#),
                ("pytest.ini", "")
            ]),
            ["npm test", "python -m pytest"]
        );
        assert_eq!(
            commands(&[
                ("package.json", r#"{"scripts":{"dev":"vite"}}"#),
                ("pyproject.toml", "[project]\nname = \"x\"\n")
            ]),
            ["python -m unittest -v"]
        );
    }

    /// Mirrors the runtime fixture `recipes_come_only_from_the_file_the_runner_reads`:
    /// make reads the first of its file names the root lists, whatever that entry is, and
    /// just refuses a root with more than one justfile, so nothing is offered from a file
    /// behind one this guide cannot read.
    #[test]
    fn only_the_file_the_runner_reads_is_offered() {
        let oversized = format!("{}\nother:\n\ttrue\n", "#".repeat(1024 * 1024));
        assert!(commands(&[
            ("GNUmakefile", oversized.as_str()),
            ("Makefile", "test:\n\t./run-tests\n")
        ])
        .is_empty());
        let directory = repo(&[("Makefile", "test:\n\t./run-tests\n")]);
        std::fs::create_dir(directory.path().join("GNUmakefile")).unwrap();
        assert!(test_commands_with(directory.path(), "python").is_empty());
        assert!(commands(&[
            ("justfile", "test:\n    ./run-tests\n"),
            (".justfile", "check:\n    ./check\n")
        ])
        .is_empty());
        assert_eq!(
            commands(&[
                ("GNUmakefile", "check:\n\t./check\n"),
                ("Makefile", "test:\n\t./run-tests\n"),
                (".justfile", "lint:\n    ./lint\n")
            ]),
            ["make check", "just lint"]
        );
        #[cfg(unix)]
        {
            let outside = repo(&[
                ("GNUmakefile", "other:\n\ttrue\n"),
                ("justfile", "other:\n    true\n"),
            ]);
            let dir = repo(&[
                ("Makefile", "test:\n\t./run-tests\n"),
                (".justfile", "check:\n    ./check\n"),
            ]);
            for name in ["GNUmakefile", "justfile"] {
                std::os::unix::fs::symlink(outside.path().join(name), dir.path().join(name))
                    .unwrap();
            }
            assert!(test_commands_with(dir.path(), "python").is_empty());
        }
    }
}
