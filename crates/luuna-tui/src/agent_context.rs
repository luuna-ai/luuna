//! `lu prime` (ADR 0086): the agent context of every Luuna store in the current folder, in one
//! budgeted text. It runs each present store's own prime (`lu tickets prime --compact`,
//! `lu memory prime`, `lu prompts prime --compact`) in process, as the component verbs do: no
//! runtime, no saved credentials, no stdin. The session-start hooks that both `setup claude`
//! commands and `lu memory setup codex` install run it.
use crate::components::{Runner, COMPONENTS};
use std::path::Path;

/// What `lu prime` prints and its exit code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

impl Report {
    fn usage(message: String) -> Report {
        Report {
            stdout: String::new(),
            stderr: format!("lu prime: {message}\nRun `lu prime --help` for its options.\n"),
            code: 2,
        }
    }
}

/// The `lu` group of a component, for messages.
fn group(component: &str) -> &'static str {
    match component {
        "missions" => "tickets",
        "atlas" => "memory",
        _ => "prompts",
    }
}

/// The `lu prime --help` page.
pub fn page(program: &str) -> String {
    format!(
        "{program} prime [--budget <tokens>]\n\n\
         Print agent context: the tickets, memory and prompts of every Luuna store in the\n\
         current folder. Each store that exists adds its part, in this order: open work from\n\
         Missions ({program} tickets prime --compact), the budget-capped index of project\n\
         expertise from Atlas ({program} memory prime), with any session-close reminder the\n\
         project configures, and the prompt workflow from Beacon ({program} prompts prime\n\
         --compact). A store that fails is named on stderr and the others still print.\n\n\
         OPTIONS\n\
         \x20 --budget <tokens>  Token budget of the memory index (default 4000)\n\
         \x20 -h, --help         Show this help\n\n\
         {program} tickets setup claude, {program} memory setup claude and {program} memory setup\n\
         codex install a session-start hook that runs it. It works on the current folder's\n\
         .luuna/ stores. No runtime needed.\n"
    )
}

enum Parsed {
    Help,
    Run { budget: Option<String> },
}

fn parse(args: &[String]) -> Result<Parsed, String> {
    let mut budget = None;
    let mut words = args.iter();
    while let Some(word) = words.next() {
        let value = match word.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "--budget" => words
                .next()
                .ok_or("--budget needs a number of tokens")?
                .clone(),
            other => match other.strip_prefix("--budget=") {
                Some(value) => value.to_string(),
                None if other.starts_with('-') => return Err(format!("unknown option {other}")),
                None => return Err(format!("unexpected argument {other}")),
            },
        };
        if !value.parse::<u64>().is_ok_and(|n| n > 0) {
            return Err(format!("--budget must be a positive integer (got {value})"));
        }
        budget = Some(value);
    }
    Ok(Parsed::Run { budget })
}

/// `lu prime <args>` in `cwd`, running each present store's prime through `runner`.
pub async fn run(runner: &dyn Runner, cwd: &Path, args: &[String], program: &str) -> Report {
    let budget = match parse(args) {
        Ok(Parsed::Help) => {
            return Report {
                stdout: page(program),
                stderr: String::new(),
                code: 0,
            }
        }
        Ok(Parsed::Run { budget }) => budget,
        Err(message) => return Report::usage(message),
    };
    let Some(folder) = cwd.to_str() else {
        return Report {
            stdout: String::new(),
            stderr: "lu prime: the current folder's path is not valid UTF-8\n".into(),
            code: 1,
        };
    };
    let mut parts = Vec::new();
    let mut stderr = String::new();
    let (mut present, mut failed) = (0, 0);
    for component in &COMPONENTS {
        if !cwd.join(component.store).join("config.yaml").is_file() {
            continue;
        }
        present += 1;
        let mut args: Vec<String> = component.prime.iter().map(|a| a.to_string()).collect();
        if let (Some(budget), "atlas") = (&budget, component.name) {
            args.extend(["--budget".to_string(), budget.clone()]);
        }
        let outcome = runner.run(component.name, args, folder).await;
        if outcome.code != 0 {
            failed += 1;
            let last = [&outcome.stderr, &outcome.stdout]
                .iter()
                .find_map(|text| text.lines().rev().find(|l| !l.trim().is_empty()))
                .map(str::trim)
                .map(str::to_string)
                .unwrap_or_else(|| format!("exit status {}", outcome.code));
            stderr.push_str(&format!("lu prime: {}: {last}\n", group(component.name)));
            continue;
        }
        let text = outcome.stdout.trim_end();
        if !text.is_empty() {
            parts.push(text.to_string());
        }
    }
    if present == 0 {
        stderr.push_str(
            "lu prime: no Luuna store in this folder. Create one with lu tickets init, lu memory init or lu prompts init.\n",
        );
    }
    Report {
        stdout: if parts.is_empty() {
            String::new()
        } else {
            format!("{}\n", parts.join("\n\n"))
        },
        stderr,
        code: if present > 0 && failed == present {
            1
        } else {
            0
        },
    }
}

/// `lu prime` for the binary: the current folder, the real component runner.
pub async fn main(args: &[String], program: &str) -> Report {
    match std::env::current_dir() {
        Ok(cwd) => run(&crate::components::ComponentRunner, &cwd, args, program).await,
        Err(error) => Report {
            stdout: String::new(),
            stderr: format!("lu prime: {error}\n"),
            code: 1,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{Component, Outcome};
    use std::sync::Mutex;

    /// A runner that answers each component from a script and records every call.
    struct Fake {
        answers: Vec<(&'static str, Outcome)>,
        calls: Mutex<Vec<(String, Vec<String>)>>,
    }
    impl Fake {
        fn new(answers: Vec<(&'static str, i32, &str, &str)>) -> Fake {
            Fake {
                answers: answers
                    .into_iter()
                    .map(|(name, code, stdout, stderr)| {
                        (
                            name,
                            Outcome {
                                code,
                                stdout: stdout.into(),
                                stderr: stderr.into(),
                            },
                        )
                    })
                    .collect(),
                calls: Mutex::new(Vec::new()),
            }
        }
        fn calls(&self) -> Vec<(String, Vec<String>)> {
            self.calls.lock().unwrap().clone()
        }
    }
    impl Runner for Fake {
        fn available(&self) -> Vec<Component> {
            COMPONENTS.to_vec()
        }
        fn run<'a>(
            &'a self,
            name: &'a str,
            args: Vec<String>,
            _cwd: &'a str,
        ) -> crate::commands::Fut<'a, Outcome> {
            self.calls.lock().unwrap().push((name.to_string(), args));
            let answer = self
                .answers
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, o)| o.clone())
                .unwrap();
            Box::pin(async move { answer })
        }
    }

    fn stores(names: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for name in names {
            let store = dir.path().join(".luuna").join(name);
            std::fs::create_dir_all(&store).unwrap();
            std::fs::write(store.join("config.yaml"), "x: 1\n").unwrap();
        }
        dir
    }
    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }
    fn every() -> Fake {
        Fake::new(vec![
            ("missions", 0, "# Missions\n\n", ""),
            ("atlas", 0, "# Atlas\n", ""),
            ("beacon", 0, "# Beacon\n", ""),
        ])
    }

    #[tokio::test]
    async fn every_store_prints_in_order() {
        let dir = stores(&["missions", "atlas", "beacon"]);
        let fake = every();
        let report = run(&fake, dir.path(), &[], "lu").await;
        assert_eq!(report.stdout, "# Missions\n\n# Atlas\n\n# Beacon\n");
        assert_eq!((report.stderr.as_str(), report.code), ("", 0));
        assert_eq!(
            fake.calls(),
            vec![
                ("missions".into(), words("prime --compact")),
                ("atlas".into(), words("prime")),
                ("beacon".into(), words("prime --compact")),
            ]
        );
    }

    #[tokio::test]
    async fn absent_stores_are_skipped_and_the_budget_goes_to_memory_only() {
        let dir = stores(&["atlas", "beacon"]);
        // A folder without config.yaml is not a store.
        std::fs::create_dir_all(dir.path().join(".luuna/missions")).unwrap();
        for args in [words("--budget 7"), words("--budget=7")] {
            let fake = every();
            let report = run(&fake, dir.path(), &args, "lu").await;
            assert_eq!(report.stdout, "# Atlas\n\n# Beacon\n");
            assert_eq!(
                fake.calls(),
                vec![
                    ("atlas".into(), words("prime --budget 7")),
                    ("beacon".into(), words("prime --compact")),
                ]
            );
        }
    }

    #[tokio::test]
    async fn a_failed_store_is_named_and_the_others_still_print() {
        let dir = stores(&["missions", "atlas", "beacon"]);
        let fake = Fake::new(vec![
            ("missions", 0, "# Missions\n", ""),
            ("atlas", 1, "partial\n", "warning\nError: broken config\n\n"),
            ("beacon", 0, "", ""),
        ]);
        let report = run(&fake, dir.path(), &[], "lu").await;
        assert_eq!(report.stdout, "# Missions\n");
        assert_eq!(report.stderr, "lu prime: memory: Error: broken config\n");
        assert_eq!(report.code, 0);
    }

    #[tokio::test]
    async fn every_store_failed_exits_1() {
        let dir = stores(&["missions", "beacon"]);
        let fake = Fake::new(vec![("missions", 1, "", "bad\n"), ("beacon", 3, "", "")]);
        let report = run(&fake, dir.path(), &[], "lu").await;
        assert_eq!(report.stdout, "");
        assert_eq!(
            report.stderr,
            "lu prime: tickets: bad\nlu prime: prompts: exit status 3\n"
        );
        assert_eq!(report.code, 1);
    }

    #[tokio::test]
    async fn no_store_prints_nothing_and_exits_0() {
        let dir = stores(&[]);
        let fake = every();
        let report = run(&fake, dir.path(), &[], "lu").await;
        assert_eq!(report.stdout, "");
        assert!(
            report.stderr.contains("lu tickets init"),
            "{}",
            report.stderr
        );
        assert_eq!(report.code, 0);
        assert!(fake.calls().is_empty());
    }

    #[tokio::test]
    async fn bad_arguments_exit_2_and_help_prints_the_page() {
        let dir = stores(&["atlas"]);
        for args in [
            "--budget 0",
            "--budget -3",
            "--budget x",
            "--budget",
            "--budget=",
            "--json",
            "extra",
        ] {
            let fake = every();
            let report = run(&fake, dir.path(), &words(args), "lu").await;
            assert_eq!(report.code, 2, "{args}");
            assert!(report.stdout.is_empty() && report.stderr.starts_with("lu prime: "));
            assert!(fake.calls().is_empty());
        }
        for args in ["--help", "-h", "--budget 5 --help"] {
            let report = run(&every(), dir.path(), &words(args), "lu").await;
            assert_eq!(report.code, 0);
            assert!(report.stdout.starts_with("lu prime [--budget <tokens>]\n"));
            assert_eq!(report.stdout, page("lu"));
        }
    }
}
