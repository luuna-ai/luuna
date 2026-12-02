//! Task-runner recipes (ADR 0081): `make` targets and `just` recipes whose
//! names say they check the repository (`test`, `check`, `verify`, `*-check`,
//! `check-*`, `lint`).
//!
//! Only the root's own `Makefile` and `justfile` are read: the one file the
//! runner itself would read there, bounded and with symlinks refused. When
//! that file cannot be read, nothing is proposed for its runner. `include`,
//! `import` and `mod` are not followed, and no recipe is run. Each qualifying
//! name becomes a proposed `make <name>` or `just <name>` recipe with its file
//! and name as evidence. One of them is required only when no stack recipe is.
use super::{read_bounded, Facts, Recipe};
use luuna_domain::Confidence;
use std::{collections::BTreeSet, path::Path};

/// At most this many recipes are proposed from one file.
const MAX_RECIPES_PER_FILE: usize = 8;
/// Longest recipe or target name proposed.
const MAX_NAME_BYTES: usize = 48;

/// Ordered `make` before `just`: the tie-break when choosing the required recipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Runner {
    Make,
    Just,
}

impl Runner {
    fn executable(self) -> &'static str {
        match self {
            Runner::Make => "make",
            Runner::Just => "just",
        }
    }

    /// The file names discovery reads for each runner, in the runner's order.
    fn files(self) -> [&'static str; 3] {
        match self {
            Runner::Make => ["GNUmakefile", "makefile", "Makefile"],
            Runner::Just => ["justfile", "Justfile", ".justfile"],
        }
    }

    /// The file this runner would read in a root that lists `listed`, when it
    /// is one discovery reads. GNU make reads the first of its names that the
    /// directory lists, whatever that entry is, so a linked, oversized or
    /// non-file `GNUmakefile` still hides the `Makefile` behind it. just reads
    /// the one entry named `justfile` or `.justfile` in any letter case and
    /// refuses a directory with several, so several mean no file.
    fn file(self, listed: &[String]) -> Option<&'static str> {
        match self {
            Runner::Make => self
                .files()
                .into_iter()
                .find(|file| listed.iter().any(|name| name == file)),
            Runner::Just => {
                let mut candidates = listed.iter().filter(|name| is_just_candidate(name));
                let only = candidates.next()?;
                if candidates.next().is_some() {
                    return None;
                }
                self.files().into_iter().find(|file| file == only)
            }
        }
    }

    /// Every defined name with its 0-based line.
    fn names(self, text: &str) -> Vec<(String, usize)> {
        match self {
            Runner::Make => make_targets(text),
            Runner::Just => just_recipes(text),
        }
    }
}

/// A proposed task-runner recipe that may still become the required check.
struct Candidate {
    rank: u8,
    runner: Runner,
    line: usize,
    id: String,
    name: String,
    file: &'static str,
}

pub(super) fn inspect(root: &Path, id: &str, facts: &mut Facts) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    // The names exactly as the directory lists them, so a case-insensitive
    // file system cannot make `Makefile` match a file called `makefile`.
    let present: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| Runner::Make.files().contains(&name.as_str()) || is_just_candidate(name))
        .collect();
    let mut candidates = Vec::new();
    for runner in [Runner::Make, Runner::Just] {
        let Some(file) = runner.file(&present) else {
            continue;
        };
        // Only the file the runner reads: when it cannot be read here, a file
        // behind it would be evidence for a command that never reads it.
        let Some(text) = read_bounded(root, file) else {
            continue;
        };
        let recipes = qualifying(runner.names(&text));
        if recipes.is_empty() {
            continue;
        }
        let executable = runner.executable();
        facts.profile(executable, format!("{id}:{file}"));
        for (rank, line, name) in recipes {
            let check_id = format!("{executable}-{name}");
            let tag = match name.as_str() {
                "test" => "test",
                "lint" => "lint",
                _ => "check",
            };
            facts.check(
                Recipe {
                    id: &check_id,
                    executable,
                    args: &[name.as_str()],
                    required: false,
                    timeout_seconds: 1800,
                    capabilities: &[executable, tag],
                },
                vec![format!("{id}:{file}#{name}")],
                Confidence::Observed,
            );
            candidates.push(Candidate {
                rank,
                runner,
                line,
                id: check_id,
                name,
                file,
            });
        }
    }
    if facts.checks.iter().any(|c| c.check.required) {
        return;
    }
    let Some(best) = candidates.iter().min_by_key(|c| (c.rank, c.runner, c.line)) else {
        return;
    };
    let Some(proposed) = facts.checks.iter_mut().find(|c| c.check.id == best.id) else {
        return;
    };
    proposed.check.required = true;
    if best.name != "test" {
        proposed.confidence = Confidence::Inferred;
    }
    facts.question(
        id,
        "task-recipe",
        format!(
            "no stack recipe could be required, so `{runner} {name}` ({file} recipe `{name}`) was proposed as the required check; discovery read the recipe but did not run it: confirm it is the command that proves a change, or add a test command, commit it and run discovery again; Luuna does not create a testing-prerequisite task",
            runner = best.runner.executable(),
            name = best.name,
            file = best.file,
        ),
    );
}

/// A name just would read as its justfile: `justfile` or `.justfile`, in any
/// letter case.
fn is_just_candidate(name: &str) -> bool {
    name.eq_ignore_ascii_case("justfile") || name.eq_ignore_ascii_case(".justfile")
}

/// The qualifying names of one file: deduplicated, sorted by rank and then
/// line, and bounded.
fn qualifying(names: Vec<(String, usize)>) -> Vec<(u8, usize, String)> {
    let mut seen = BTreeSet::new();
    let mut ranked: Vec<(u8, usize, String)> = names
        .into_iter()
        .filter_map(|(name, line)| {
            let rank = rank(&name)?;
            seen.insert(name.clone()).then_some((rank, line, name))
        })
        .collect();
    ranked.sort();
    ranked.truncate(MAX_RECIPES_PER_FILE);
    ranked
}

/// How strongly a name says it checks the repository; `None` for any other
/// name and for names unsafe as an argument or check id.
fn rank(name: &str) -> Option<u8> {
    if !valid_name(name) {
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

/// 1-48 bytes of ASCII alphanumerics, `-`, `_` and `.`, starting with an
/// alphanumeric: this leaves out just's private `_x` recipes and make's
/// special `.X` targets.
fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_NAME_BYTES
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Recipe header lines of a justfile (`name:`, `name arg *rest:`, `@name:`).
/// Indented body lines, comments, attributes and assignments
/// (`alias x := y`, `set … := …`, `export X := …`, `X := …`) are not recipes.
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
        // The first colon ends the header; `:=` makes the line an assignment.
        match rest.find(':') {
            Some(colon) if !rest[colon + 1..].starts_with('=') => {
                out.push((name.to_owned(), line));
            }
            _ => {}
        }
    }
    out
}

/// Explicit rule targets of a Makefile (`a b: deps`). Recipe lines, comments,
/// variable assignments (`X := …`, `X = a:b`), target-specific variables
/// (`t: X = 1`), pattern rules (`%.o:`) and computed targets (`$(OUT):`) are
/// not targets.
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
        let prerequisites = raw[colon + 1..].split(';').next().unwrap_or_default();
        if prerequisites.contains('=') {
            continue;
        }
        out.extend(
            head.split_whitespace()
                .filter(|word| valid_name(word))
                .map(|word| (word.to_owned(), line)),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(found: Vec<(String, usize)>) -> Vec<String> {
        found.into_iter().map(|(name, _)| name).collect()
    }

    #[test]
    fn just_headers_are_recipes_and_assignments_are_not() {
        let text = "set shell := [\"bash\", \"-c\"]\n\
                    alias t := test\n\
                    export X := \"a:b\"\n\
                    lint := \"a:b\"\n\
                    X := 1\n\
                    # check:\n\
                    [private]\n\
                    test *args:\n    cargo test {{args}}\n\
                    @verify: test\n\
                    _hidden-check:\n\
                    vault-check:\n\techo\n\
                    build target=\"x:y\":\n\
                    mod tools\n\
                    import 'other.just'\n";
        assert_eq!(
            names(just_recipes(text)),
            ["test", "verify", "_hidden-check", "vault-check", "build"]
        );
        assert_eq!(just_recipes("test:\n")[0], ("test".to_owned(), 0));
        assert!(just_recipes("  test:\n\ttest:\n").is_empty());
    }

    #[test]
    fn make_targets_skip_assignments_patterns_and_special_targets() {
        let text = ".PHONY: test lint\n\
                    CC := cc\n\
                    X ::= 1\n\
                    Y :::= 2\n\
                    URL = http://example.invalid:8080\n\
                    all: build\n\
                    \ttest: not-a-target\n\
                    # check:\n\
                    test lint: build ; @echo inline\n\
                    check: CFLAGS = -O2\n\
                    verify:: build\n\
                    %.o: %.c\n\
                    $(OUT): build\n\
                    docs/check: x\n";
        assert_eq!(names(make_targets(text)), ["all", "test", "lint", "verify"]);
        let lines: Vec<usize> = make_targets(text).into_iter().map(|(_, l)| l).collect();
        assert_eq!(lines, [5, 8, 8, 10]);
    }

    #[test]
    fn only_check_like_names_are_ranked() {
        for (name, expected) in [
            ("test", Some(0)),
            ("check", Some(1)),
            ("verify", Some(2)),
            ("vault-check", Some(3)),
            ("check-links", Some(3)),
            ("lint", Some(4)),
            ("build", None),
            ("tests", None),
            ("check-", None),
            ("_private-check", None),
            (".check-x", None),
            ("checks", None),
            ("precheck", None),
        ] {
            assert_eq!(rank(name), expected, "{name}");
        }
        assert_eq!(rank(&format!("{}-check", "x".repeat(43))), None);
        assert_eq!(rank(&format!("{}-check", "x".repeat(42))), Some(3));
        let ranked = qualifying(vec![
            ("lint".into(), 0),
            ("build".into(), 1),
            ("test".into(), 9),
            ("x-check".into(), 2),
            ("test".into(), 12),
            ("check".into(), 5),
        ]);
        assert_eq!(
            ranked,
            [
                (0, 9, "test".to_owned()),
                (1, 5, "check".to_owned()),
                (3, 2, "x-check".to_owned()),
                (4, 0, "lint".to_owned()),
            ]
        );
        let many: Vec<(String, usize)> = (0..12).map(|n| (format!("c{n:02}-check"), n)).collect();
        assert_eq!(qualifying(many).len(), MAX_RECIPES_PER_FILE);
    }

    /// Listings a case-insensitive file system cannot hold are covered here
    /// rather than on disk.
    #[test]
    fn the_file_is_the_one_the_runner_reads() {
        let file = |runner: Runner, listed: &[&str]| {
            let listed: Vec<String> = listed.iter().map(|name| (*name).to_owned()).collect();
            runner.file(&listed)
        };
        assert_eq!(
            file(Runner::Make, &["Makefile", "makefile", "GNUmakefile"]),
            Some("GNUmakefile")
        );
        assert_eq!(
            file(Runner::Make, &["Makefile", "makefile"]),
            Some("makefile")
        );
        assert_eq!(file(Runner::Make, &["Makefile"]), Some("Makefile"));
        assert_eq!(file(Runner::Make, &["MAKEFILE", "justfile"]), None);
        assert_eq!(
            file(Runner::Just, &["Makefile", "Justfile"]),
            Some("Justfile")
        );
        assert_eq!(file(Runner::Just, &[".justfile"]), Some(".justfile"));
        assert_eq!(file(Runner::Just, &["justfile", "JUSTFILE"]), None);
        assert_eq!(file(Runner::Just, &["justfile", ".JustFile"]), None);
        assert_eq!(file(Runner::Just, &["JUSTFILE"]), None);
        assert_eq!(file(Runner::Just, &["GNUmakefile"]), None);
    }
}
