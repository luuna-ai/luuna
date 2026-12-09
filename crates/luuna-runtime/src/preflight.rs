//! The writer's "Before you finish" section (luuna-ac47): the cheap checks
//! the writer runs in its own worktree before it stops, so a candidate does
//! not reach validation failing a formatter, lint, contract test or the
//! touched packages' tests. Validation stays the authority; this section only
//! tells the writer which commands to run and fix first.

use std::{collections::BTreeSet, path::Path};

use luuna_domain::CheckRecipe;

/// Most commands listed; the rest are named as a count.
const MAX_COMMANDS: usize = 12;
/// Most characters in the section.
const MAX_CHARS: usize = 2_400;
/// A manifest recipe with a longer deadline is not cheap enough to repeat.
const CHEAP_TIMEOUT_SECONDS: u64 = 600;
const NODE_EXECUTABLES: [&str; 5] = ["npm", "npx", "node", "pnpm", "yarn"];

/// The Rust package a repository-relative path belongs to, read from the
/// `crates/<name>/` convention.
fn rust_crate(path: &str) -> Option<&str> {
    let mut parts = path.trim_start_matches("./").split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("crates"), Some(name), Some(_)) if !name.is_empty() && name != "*" => Some(name),
        _ => None,
    }
}

fn touches_rust(path: &str) -> bool {
    path.ends_with(".rs") || path.ends_with("Cargo.toml") || rust_crate(path).is_some()
}

fn swift_check(check: &CheckRecipe) -> bool {
    let program = Path::new(&check.executable)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(&check.executable);
    match program {
        "swift" => check.args.first().is_some_and(|arg| arg == "format"),
        "swift-format" | "swiftlint" => true,
        _ => false,
    }
}

/// The bounded section, or an empty string when nothing applies.
/// `checks` are the plan's manifest recipes; only `repository_id`'s required,
/// cheap Node and Swift formatter/lint recipes are listed, plus Rust formatting and the touched
/// crates' tests derived from `writer_paths`.
pub(crate) fn preflight_section(
    checks: &[CheckRecipe],
    repository_id: &str,
    writer_paths: &[String],
) -> String {
    let mut commands: Vec<String> = Vec::new();
    if writer_paths.iter().any(|path| touches_rust(path)) {
        commands.push("cargo fmt --all".into());
        commands.push("cargo fmt --all -- --check".into());
        let crates: BTreeSet<&str> = writer_paths.iter().filter_map(|p| rust_crate(p)).collect();
        if !crates.is_empty() {
            let packages: Vec<String> = crates.iter().map(|c| format!("-p {c}")).collect();
            commands.push(format!("cargo test --locked {}", packages.join(" ")));
        }
    }
    for check in checks.iter().filter(|check| {
        check.required
            && check.repository_id == repository_id
            && check.timeout_seconds <= CHEAP_TIMEOUT_SECONDS
            && (NODE_EXECUTABLES.contains(&check.executable.as_str()) || swift_check(check))
    }) {
        let mut command = format!("{} {}", check.executable, check.args.join(" "));
        command = command.trim_end().to_string();
        if !check.cwd.is_empty() && check.cwd != "." {
            command = format!("(cd {} && {command})", check.cwd);
        }
        if !commands.contains(&command) {
            commands.push(command);
        }
    }
    if commands.is_empty() {
        return String::new();
    }
    let mut section = String::from(
        "Before you finish, run these commands from the worktree root and fix every failure in this same attempt; never claim a check passed without running it. The runtime's validation still decides whether the candidate passes. SwiftLint file_length/type_body_length and non-autocorrectable violations require code changes, not just formatter completion:\n",
    );
    let total = commands.len();
    for command in commands.into_iter().take(MAX_COMMANDS) {
        let line = format!("- `{command}`\n");
        if section.len() + line.len() > MAX_CHARS {
            break;
        }
        section.push_str(&line);
    }
    let listed = section.lines().filter(|l| l.starts_with("- `")).count();
    if listed < total {
        section.push_str(&format!(
            "- and {} more required checks from the manifest\n",
            total - listed
        ));
    }
    section
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe(repo: &str, executable: &str, args: &[&str], timeout: u64) -> CheckRecipe {
        CheckRecipe {
            id: format!("{executable}-{}", args.join("-")),
            repository_id: repo.into(),
            executable: executable.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            cwd: ".".into(),
            timeout_seconds: timeout,
            required: true,
            capabilities: Vec::new(),
            execution_profile: String::new(),
        }
    }

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|p| p.to_string()).collect()
    }

    #[test]
    fn rust_paths_yield_fmt_and_touched_crate_tests() {
        let section = preflight_section(
            &[],
            "luuna",
            &paths(&[
                "crates/luuna-runtime/src/writer.rs",
                "crates/luuna-domain/src/lib.rs",
                "crates/luuna-runtime/Cargo.toml",
            ]),
        );
        assert!(section.contains("`cargo fmt --all`"));
        assert!(section.contains("`cargo fmt --all -- --check`"));
        assert!(section.contains("`cargo test --locked -p luuna-domain -p luuna-runtime`"));
        assert!(section.contains("validation still decides"));
    }

    #[test]
    fn node_recipes_are_cheap_required_and_of_this_repository() {
        let mut optional = recipe("luuna", "npm", &["run", "lint"], 60);
        optional.required = false;
        let checks = vec![
            recipe("luuna", "npm", &["run", "test:contracts"], 120),
            recipe("luuna", "npm", &["test"], 300),
            recipe("other", "npm", &["run", "other"], 60),
            recipe("luuna", "npm", &["run", "e2e"], 3_600),
            recipe("luuna", "cargo", &["test", "--workspace"], 60),
            optional,
        ];
        let section = preflight_section(&checks, "luuna", &paths(&["web/src/app.ts"]));
        assert!(section.contains("`npm run test:contracts`"));
        assert!(section.contains("`npm test`"));
        assert!(!section.contains("other"));
        assert!(!section.contains("e2e"));
        assert!(!section.contains("lint"));
        assert!(!section.contains("cargo"));
    }

    #[test]
    fn swift_recipes_keep_repository_cwd_and_strict_checks() {
        let mut format = recipe(
            "app",
            "/usr/bin/swift",
            &["format", "lint", "--strict", "."],
            60,
        );
        format.cwd = "Sources".into();
        let section = preflight_section(
            &[
                format,
                recipe("app", "swiftlint", &["lint", "--strict"], 60),
                recipe("app", "swift-format", &["lint", "--strict", "."], 60),
                recipe("other", "swiftlint", &["lint", "other"], 60),
                recipe("app", "swift", &["test"], 60),
                recipe("app", "swiftlint", &["lint", "slow"], 601),
            ],
            "app",
            &paths(&["Sources/Panel.swift"]),
        );
        assert!(section.contains("(cd Sources && /usr/bin/swift format lint --strict .)"));
        assert!(section.contains("`swiftlint lint --strict`"));
        assert!(section.contains("`swift-format lint --strict .`"));
        assert!(section.contains("non-autocorrectable"));
        assert!(!section.contains("other"));
        assert!(!section.contains("swift test"));
        assert!(!section.contains("slow"));
    }

    #[test]
    fn nothing_applicable_yields_an_empty_section() {
        assert_eq!(preflight_section(&[], "luuna", &paths(&["README.md"])), "");
    }

    #[test]
    fn the_section_is_bounded() {
        let checks: Vec<CheckRecipe> = (0..40)
            .map(|i| {
                recipe(
                    "luuna",
                    "npm",
                    &["run", &format!("check-{i}-{}", "x".repeat(80))],
                    60,
                )
            })
            .collect();
        let section = preflight_section(&checks, "luuna", &paths(&["crates/a/src/lib.rs"]));
        assert!(section.len() <= MAX_CHARS + 80);
        assert!(section.lines().filter(|l| l.starts_with("- `")).count() <= MAX_COMMANDS);
        assert!(section.contains("more required checks from the manifest"));
    }
}
