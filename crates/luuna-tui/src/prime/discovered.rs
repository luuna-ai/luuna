//! The guide's Discovery step, shown so anyone can read it: one card per repository (what kind
//! of project it looks like, which test commands were found, its branch, remote and working
//! tree), then the runtime's questions grouped under "Worth a look", each turned into a short
//! headline and what to do about it. The runtime's own wording stays available as a dim line
//! where it carries specifics (counts, file names, branch names). Display only: the proposal,
//! its manifest and every rule stay the runtime's.
use super::explore::{clean, count};
use super::style as s;
use super::{Guide, WIDTH};
use crate::js::{self, J};
use crate::text::truncate;

/// A profile name as a person would say it.
fn stack_name(profile: &str) -> String {
    match profile {
        "node" => "Node.js".into(),
        "typescript" => "TypeScript".into(),
        "react" => "React".into(),
        "nextjs" => "Next.js".into(),
        "python" => "Python".into(),
        "rust" => "Rust".into(),
        "go" => "Go".into(),
        "gradle" => "Gradle (JVM)".into(),
        "android" => "Android".into(),
        "ios" => "iOS".into(),
        "dart" => "Dart".into(),
        "flutter" => "Flutter".into(),
        other => clean(other),
    }
}

/// A discovery question in plain words: a headline, what to do about it, and whether the
/// runtime's own detail adds specifics worth showing under it.
pub(super) fn plain(topic: &str, repository: &str) -> (String, String, bool) {
    let r = if repository.is_empty() {
        "this repository".to_string()
    } else {
        repository.to_string()
    };
    let (headline, fix, detail) = match topic {
        "stack" => (
            "No language or build tool recognized".to_string(),
            format!("Normal for dotfiles, config or docs repositories. Luuna still works with {r}; you choose its check command yourself in the next step."),
            false,
        ),
        "checks" => (
            "No test command found".to_string(),
            "Every repository needs one required check: a command that proves a change didn't break anything. You pick or type one in the next step (Add a required check). For a dotfiles or scripts repository, a syntax check such as bash -n install.sh is enough to start.".to_string(),
            false,
        ),
        "remote" => (
            "No shareable remote (origin)".to_string(),
            format!("Fine for local work: Luuna names it local:{r} for now. If you add a GitHub remote later, rebind the repository before publishing pull requests."),
            false,
        ),
        "default-branch" => (
            "The default branch is a guess".to_string(),
            "Check the branch shown in the manifest before you confirm it; plans start from that branch.".to_string(),
            true,
        ),
        "dirty-checkout" => (
            "You have uncommitted changes".to_string(),
            "Luuna never touches them. Agents work from your last commit, so commit anything they should see.".to_string(),
            true,
        ),
        "uncommitted-evidence" => (
            "Some checks were read from uncommitted files".to_string(),
            "Commit those files and run discovery again, or confirm the checks only if your last commit already supports them.".to_string(),
            true,
        ),
        "node-lockfile" | "rust-lockfile" => (
            "No lockfile committed".to_string(),
            "Checks install dependencies from the lockfile; commit one so every run uses the same versions.".to_string(),
            true,
        ),
        "node-manifest" => (
            "package.json could not be read".to_string(),
            "Fix the JSON in package.json, commit it and run discovery again.".to_string(),
            true,
        ),
        "node-package-manager" => (
            "Package manager is ambiguous".to_string(),
            "Declare one with packageManager in package.json, or keep a single lockfile.".to_string(),
            true,
        ),
        "node-tests" | "python-tests" => (
            "Test command needs a decision".to_string(),
            "Pick the command that really runs the tests when you add a required check.".to_string(),
            true,
        ),
        _ => (
            topic.replace('-', " "),
            String::new(),
            true,
        ),
    };
    (headline, fix, detail)
}

/// The step's findings, one card per repository and then what is worth a look.
pub(super) fn show(g: &Guide<'_>, d: &J) {
    let repositories = d.get("repositories").items();
    let manifest = d.get("proposed_manifest").get("repositories");
    for repository in repositories {
        let id = repository.get("repository_id").js();
        let planned = manifest
            .items()
            .iter()
            .find(|m| m.get("id").js() == id)
            .cloned();
        let observation = repository.get("observation");
        g.face.print("");
        g.face.print(&format!(
            "  {}  {}",
            s::bold(&s::cyan(&clean(&id))),
            s::dim(&clean(&observation.get("local_path").js_or_empty()))
        ));
        let row = |label: &str, value: String| {
            g.face.print(&truncate(
                &format!("    {}  {value}", s::dim(&js::pad_end(label, 12))),
                WIDTH - 1,
            ));
        };
        let profiles: Vec<String> = repository
            .get("profiles")
            .items()
            .iter()
            .map(J::js)
            .filter(|p| p != "unrecognized")
            .collect();
        row(
            "Looks like",
            if profiles.is_empty() {
                format!(
                    "{} {}",
                    s::yellow("nothing recognized"),
                    s::dim("(normal for dotfiles, config or docs)")
                )
            } else {
                profiles
                    .iter()
                    .map(|p| stack_name(p))
                    .collect::<Vec<_>>()
                    .join(", ")
            },
        );
        let checks = repository.get("proposed_checks").items();
        if checks.is_empty() {
            row(
                "Tests",
                format!(
                    "{} {}",
                    s::yellow("none found"),
                    s::dim("(you pick one in the next step)")
                ),
            );
        }
        for (index, proposed) in checks.iter().enumerate() {
            let check = proposed.get("check");
            let mut parts = vec![check.get("executable").js_or_empty()];
            parts.extend(check.get("args").items().iter().map(J::js_or_empty));
            let required = check.get("required").truthy();
            let how = if proposed.get("confidence").as_str() == Some("observed") {
                "found in the repository"
            } else {
                "usual for this stack"
            };
            let missing = proposed.get("missing_tools");
            let warning = if proposed.get("capability").as_str() == Some("missing") {
                let tools = if missing.nullish() || missing.items().is_empty() {
                    "a tool".to_string()
                } else {
                    missing
                        .items()
                        .iter()
                        .map(J::js_or_empty)
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                format!(
                    "  {}",
                    s::yellow(&format!("needs {tools}, not installed here"))
                )
            } else {
                String::new()
            };
            row(
                if index == 0 { "Tests" } else { "" },
                format!(
                    "{} {}  {}{}",
                    if required {
                        s::green("■")
                    } else {
                        s::dim("□")
                    },
                    clean(&parts.join(" ")),
                    s::dim(&format!(
                        "{} · {how}",
                        if required { "required" } else { "optional" }
                    )),
                    warning
                ),
            );
        }
        let branch = planned
            .as_ref()
            .map(|m| m.get("default_branch").js_or_empty())
            .unwrap_or_default();
        if !branch.is_empty() {
            row("Base branch", clean(&branch));
        }
        let remote = observation.get("identity").get("remote");
        row(
            "Remote",
            if remote.truthy() {
                clean(&remote.js())
            } else {
                s::dim("none (local only)")
            },
        );
        let dirty = observation.get("dirty");
        let changed: usize = ["staged", "unstaged", "untracked", "conflicted"]
            .iter()
            .map(|k| dirty.get(k).as_f64().unwrap_or(0.0) as usize)
            .sum();
        row(
            "Working tree",
            if changed == 0 {
                "clean".into()
            } else {
                format!(
                    "{} {}",
                    count(changed, "changed path", "changed paths"),
                    s::dim("(left alone; agents use your last commit)")
                )
            },
        );
    }
    let questions = d.get("questions").items();
    if questions.is_empty() {
        g.ok("Nothing needs your attention.");
        return;
    }
    g.face.print("");
    g.face.print(&format!(
        "  {}",
        s::bold(&format!("Worth a look ({})", questions.len()))
    ));
    for asked in questions {
        let repository = asked.get("repository_id").js_or_empty();
        let (headline, fix, detail) = plain(&asked.get("topic").js_or_empty(), &repository);
        let several = repositories.len() > 1 && !repository.is_empty();
        g.warn(&format!(
            "{}{headline}",
            if several {
                format!("{} · ", clean(&repository))
            } else {
                String::new()
            }
        ));
        if !fix.is_empty() {
            g.note(&fix);
        }
        if detail || fix.is_empty() {
            g.note(&format!(
                "Discovery said: {}",
                clean(&asked.get("detail").js())
            ));
        }
    }
}

/// A manifest problem in plain words, with the choice that fixes it when there is one.
pub(super) fn manifest_problem(problem: &str) -> String {
    let lower = problem.to_lowercase();
    if lower.contains("at least one required check") {
        "A repository has no required check yet. Choose Add a required check below: it is the command that proves a change didn't break anything.".into()
    } else if lower.contains("default branch") {
        format!("The base branch is not a valid branch name ({problem}). Choose Edit it first and fix default_branch.")
    } else if lower.contains("remote identity") {
        format!("The remote is not in a form Luuna accepts ({problem}). Choose Edit it first and fix remote.")
    } else {
        format!("Needs an edit: {problem}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_questions_read_as_a_headline_and_a_next_step() {
        let (headline, fix, detail) = plain("checks", "dotfiles");
        assert_eq!(headline, "No test command found");
        assert!(fix.contains("Add a required check"));
        assert!(!detail);
        let (headline, fix, _) = plain("stack", "dotfiles");
        assert!(headline.contains("No language"));
        assert!(fix.contains("dotfiles"));
        let (headline, fix, detail) = plain("ios-scheme", "app");
        assert_eq!(headline, "ios scheme");
        assert!(fix.is_empty() && detail);
    }

    #[test]
    fn a_missing_required_check_points_at_the_choice_that_adds_one() {
        assert!(
            manifest_problem("each repository needs at least one required check recipe")
                .starts_with("A repository has no required check yet")
        );
        assert_eq!(manifest_problem("odd"), "Needs an edit: odd");
    }
}
