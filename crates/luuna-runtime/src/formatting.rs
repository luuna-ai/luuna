//! Runtime-run formatters (amends ADR 0105). After a writer attempt settles and
//! before its candidate is judged and committed, the runtime runs the write
//! mode of each formatter the repository's required checks run in check mode
//! (`cargo fmt -- --check` → `cargo fmt`), inside the Luuna-owned worktree,
//! under the same executor supervision as checks. Only formatters: any other
//! recipe is never run here. Changes a formatter makes to a path the writer
//! did not change are reverted to `HEAD`, so formatting never widens the
//! candidate beyond what the writer touched (the scope judgement that follows
//! still decides). A failing formatter is recorded and skipped: validation
//! remains the authority on whether the candidate is formatted.
use crate::{
    baselines::{artifact_dir, recipe_spec},
    AppState,
};
use luuna_domain::{ChangedPath, ManifestCheck};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};
use tokio::sync::watch;

/// The write-mode form of a check-mode formatter recipe, or `None` when the
/// recipe is not a recognised formatter check.
pub(crate) fn write_mode(check: &ManifestCheck) -> Option<ManifestCheck> {
    let program = Path::new(&check.executable)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(&check.executable);
    let args = &check.args;
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    let replace = |from: &[&str], to: &str| -> Vec<String> {
        args.iter()
            .map(|arg| {
                if from.contains(&arg.as_str()) {
                    to.to_owned()
                } else {
                    arg.clone()
                }
            })
            .collect()
    };
    let strip = |flags: &[&str]| -> Vec<String> {
        let mut out: Vec<String> = args
            .iter()
            .filter(|arg| !flags.contains(&arg.as_str()))
            .cloned()
            .collect();
        if out.last().is_some_and(|arg| arg == "--") {
            out.pop();
        }
        out
    };
    let is_prettier = |name: &str| name == "prettier" || name.starts_with("prettier@");
    let new_args = match program {
        "cargo" if args.first().is_some_and(|a| a == "fmt") && has("--check") => {
            strip(&["--check"])
        }
        "rustfmt" if has("--check") => strip(&["--check"]),
        "black" if has("--check") => strip(&["--check", "--diff"]),
        "ruff" if args.first().is_some_and(|a| a == "format") && has("--check") => {
            strip(&["--check", "--diff"])
        }
        "gofmt" if has("-l") || has("-d") => {
            let mut out = replace(&["-l", "-d"], "-w");
            out.dedup();
            out
        }
        "prettier" if has("--check") || has("-c") || has("--list-different") || has("-l") => {
            replace(&["--check", "-c", "--list-different", "-l"], "--write")
        }
        "npx" | "pnpm" | "yarn" | "bunx"
            if args.iter().any(|a| is_prettier(a))
                && (has("--check") || has("--list-different")) =>
        {
            replace(&["--check", "--list-different"], "--write")
        }
        // `swift format lint …` / `swift format --lint …` → `swift format format --in-place …`.
        "swift" if args.first().is_some_and(|a| a == "format") => swift_format_write(&args[1..])
            .map(|rest| std::iter::once("format".to_owned()).chain(rest).collect())?,
        // `swift-format lint …` / `swift-format --lint …` → `swift-format format --in-place …`.
        "swift-format" => swift_format_write(args)?,
        // `swiftlint lint --strict …` / `swiftlint --strict …` → `swiftlint --fix …`.
        "swiftlint"
            if args.first().is_some_and(|a| a == "lint")
                || (has("--strict") && !has("analyze")) =>
        {
            let mut out = vec!["--fix".to_owned()];
            out.extend(
                args.iter()
                    .enumerate()
                    .filter(|(i, a)| !(*i == 0 && *a == "lint") && *a != "--strict")
                    .map(|(_, a)| a.clone()),
            );
            out
        }
        _ => return None,
    };
    Some(ManifestCheck {
        id: format!("{}:write", check.id),
        args: new_args,
        ..check.clone()
    })
}

/// Rewrites swift-format check-mode arguments (after any `swift format`
/// prefix) into `format --in-place …`, keeping paths and options such as
/// `--recursive` and `--configuration`; `None` when they are not a lint run.
fn swift_format_write(args: &[String]) -> Option<Vec<String>> {
    let lint_subcommand = args.first().is_some_and(|a| a == "lint");
    let lint_flag = args.iter().any(|a| a == "--lint");
    if !lint_subcommand && !lint_flag {
        return None;
    }
    let mut out = vec!["format".to_owned(), "--in-place".to_owned()];
    out.extend(
        args.iter()
            .enumerate()
            .filter(|(i, a)| {
                !(*i == 0 && (*a == "lint" || *a == "format"))
                    && !matches!(a.as_str(), "--lint" | "--strict" | "--in-place" | "-i")
            })
            .map(|(_, a)| a.clone()),
    );
    Some(out)
}

fn touched(changes: &[ChangedPath]) -> BTreeSet<String> {
    changes
        .iter()
        .flat_map(|change| std::iter::once(change.path.clone()).chain(change.original_path.clone()))
        .collect()
}

/// Run the write mode of every formatter among `checks` in `worktree`, then
/// revert what they changed outside the paths the writer changed. Returns the
/// `candidate.formatted` event payload, or `None` when no check is a formatter
/// or the writer changed nothing.
pub(crate) async fn format_worktree(
    state: &AppState,
    run_id: &str,
    worktree: &Path,
    checks: &[ManifestCheck],
    environment: Vec<(String, String)>,
    cancel: watch::Receiver<bool>,
) -> Option<Value> {
    let formatters: Vec<ManifestCheck> = checks.iter().filter_map(write_mode).collect();
    if formatters.is_empty() {
        return None;
    }
    let before = state.git.changed_paths(worktree).await.ok()?;
    if before.is_empty() {
        return None;
    }
    let writer_paths = touched(&before);
    let digests: Vec<(String, Option<String>)> = writer_paths
        .iter()
        .map(|path| (path.clone(), digest(worktree, path)))
        .collect();
    let artifacts: PathBuf = artifact_dir(state, run_id).join("formatting");
    let _ = std::fs::create_dir_all(&artifacts);
    let mut commands = Vec::new();
    for formatter in &formatters {
        let mut spec = recipe_spec(&worktree.to_string_lossy(), formatter, &artifacts);
        spec.environment = environment.clone();
        let command: Vec<String> = std::iter::once(formatter.executable.clone())
            .chain(formatter.args.iter().cloned())
            .collect();
        let result = match state.executor.execute(&spec, cancel.clone(), None).await {
            Ok(execution) if execution.exit_code == Some(0) => json!({"status": "succeeded"}),
            Ok(execution) => json!({
                "status": "failed",
                "exit_code": execution.exit_code,
                "reason": execution.reason,
                "stderr_excerpt": execution.stderr_excerpt,
            }),
            Err(error) => json!({"status": "failed", "reason": error.to_string()}),
        };
        commands.push(json!({"recipe_id": formatter.id, "command": command, "result": result}));
    }
    let after = state.git.changed_paths(worktree).await.unwrap_or_default();
    let mut reverted = Vec::new();
    let mut revert_failures = Vec::new();
    for change in &after {
        if writer_paths.contains(&change.path) {
            continue;
        }
        match revert(worktree, change).await {
            Ok(()) => reverted.push(change.path.clone()),
            Err(error) => revert_failures.push(json!({"path": change.path, "reason": error})),
        }
    }
    // Paths the writer changed whose content the formatters rewrote.
    let formatted: Vec<String> = digests
        .into_iter()
        .filter(|(path, old)| digest(worktree, path) != *old)
        .map(|(path, _)| path)
        .collect();
    Some(json!({
        "commands": commands,
        "changed_paths": formatted,
        "reverted_paths": reverted,
        "revert_failures": revert_failures,
    }))
}

fn digest(worktree: &Path, path: &str) -> Option<String> {
    std::fs::read(worktree.join(path))
        .ok()
        .map(|bytes| luuna_executor::sha256_hex(&bytes))
}

/// Restore one path the writer never changed to its `HEAD` content, or remove
/// it when `HEAD` does not have it. `git cat-file blob` runs no filters.
async fn revert(worktree: &Path, change: &ChangedPath) -> Result<(), String> {
    let target = worktree.join(&change.path);
    if std::fs::symlink_metadata(&target).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err("refusing to rewrite a symbolic link".into());
    }
    if change.status.starts_with('?') || change.status.starts_with('A') {
        return std::fs::remove_file(&target).map_err(|e| e.to_string());
    }
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["--no-optional-locks", "cat-file", "blob"])
        .arg(format!("HEAD:{}", change.path))
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    std::fs::write(&target, output.stdout).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(executable: &str, args: &[&str]) -> ManifestCheck {
        ManifestCheck {
            id: "fmt".into(),
            executable: executable.into(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            required: true,
            timeout_seconds: 60,
            capabilities: Vec::new(),
            cwd: ".".into(),
        }
    }

    fn args(c: Option<ManifestCheck>) -> Option<Vec<String>> {
        c.map(|c| c.args)
    }

    #[test]
    fn maps_check_mode_formatters_to_write_mode() {
        assert_eq!(
            args(write_mode(&check(
                "cargo",
                &["fmt", "--all", "--", "--check"]
            ))),
            Some(vec!["fmt".into(), "--all".into()])
        );
        assert_eq!(
            args(write_mode(&check("cargo", &["fmt", "--check"]))),
            Some(vec!["fmt".into()])
        );
        assert_eq!(
            args(write_mode(&check("prettier", &["--check", "src"]))),
            Some(vec!["--write".into(), "src".into()])
        );
        assert_eq!(
            args(write_mode(&check("npx", &["prettier", "--check", "."]))),
            Some(vec!["prettier".into(), "--write".into(), ".".into()])
        );
        assert_eq!(
            args(write_mode(&check("black", &["--check", "."]))),
            Some(vec![".".into()])
        );
        assert_eq!(
            args(write_mode(&check("gofmt", &["-l", "."]))),
            Some(vec!["-w".into(), ".".into()])
        );
        assert_eq!(
            args(write_mode(&check("rustfmt", &["--check", "src/lib.rs"]))),
            Some(vec!["src/lib.rs".into()])
        );
    }

    #[test]
    fn never_runs_anything_but_formatters() {
        assert!(write_mode(&check("cargo", &["test", "--locked"])).is_none());
        assert!(write_mode(&check("cargo", &["fmt"])).is_none());
        assert!(write_mode(&check("cargo", &["clippy", "--", "--check"])).is_none());
        assert!(write_mode(&check("npm", &["test"])).is_none());
        assert!(write_mode(&check("npx", &["eslint", "--check"])).is_none());
    }

    fn strs(v: &[&str]) -> Option<Vec<String>> {
        Some(v.iter().map(|a| (*a).to_owned()).collect())
    }

    #[test]
    fn maps_swift_formatters_to_write_mode() {
        assert_eq!(
            args(write_mode(&check(
                "swift",
                &[
                    "format",
                    "lint",
                    "--strict",
                    "--recursive",
                    "--configuration",
                    ".swift-format",
                    "Sources"
                ]
            ))),
            strs(&[
                "format",
                "format",
                "--in-place",
                "--recursive",
                "--configuration",
                ".swift-format",
                "Sources"
            ])
        );
        assert_eq!(
            args(write_mode(&check(
                "swift",
                &["format", "--lint", "-r", "."]
            ))),
            strs(&["format", "format", "--in-place", "-r", "."])
        );
        assert_eq!(
            args(write_mode(&check(
                "/usr/bin/swift-format",
                &["lint", "-r", "Sources"]
            ))),
            strs(&["format", "--in-place", "-r", "Sources"])
        );
        assert_eq!(
            args(write_mode(&check("swift-format", &["--lint", "Sources"]))),
            strs(&["format", "--in-place", "Sources"])
        );
        assert_eq!(
            args(write_mode(&check(
                "swiftlint",
                &["lint", "--strict", "--config", ".swiftlint.yml"]
            ))),
            strs(&["--fix", "--config", ".swiftlint.yml"])
        );
        assert_eq!(
            args(write_mode(&check("swiftlint", &["--strict"]))),
            strs(&["--fix"])
        );
        assert_eq!(
            write_mode(&check("swiftlint", &["--strict"])).unwrap().id,
            "fmt:write"
        );
    }

    #[test]
    fn refuses_swift_non_formatters_and_aggregates() {
        assert!(write_mode(&check("swift", &["test"])).is_none());
        assert!(write_mode(&check("swift", &["build", "--lint"])).is_none());
        assert!(write_mode(&check("swift", &["format", "Sources"])).is_none());
        assert!(write_mode(&check("swift-format", &["format", "-i", "Sources"])).is_none());
        assert!(write_mode(&check("swiftlint", &["analyze", "--strict"])).is_none());
        assert!(write_mode(&check("swiftlint", &["--fix"])).is_none());
        assert!(write_mode(&check("just", &["check"])).is_none());
        assert!(write_mode(&check("just", &["lint"])).is_none());
        assert!(write_mode(&check("make", &["format-check"])).is_none());
    }
}
