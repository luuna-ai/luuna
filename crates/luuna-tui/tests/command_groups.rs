//! Migration step 6: `<group> <verb>` is the same command as its flat name. The client
//! runs only against a loopback mock, with a private temporary HOME, config and cwd.
mod support;
use serde_json::{json, Value};
use std::{
    path::Path,
    process::{Command, Output, Stdio},
};
const TOKEN: &str = "synthetic-groups-token-at-least-32-bytes";
use luuna_tui::map::{self, Target};
/// Every `<group> <verb>` of the command map that runs a runtime command, with that command.
fn runtime_verbs() -> Vec<(&'static str, &'static str, &'static str)> {
    map::GROUPS
        .iter()
        .flat_map(|g| {
            g.verbs.iter().filter_map(move |v| match v.target {
                Target::Runtime(flat) => Some((g.word, v.word, flat)),
                Target::Component { .. } => None,
            })
        })
        .collect()
}
fn run(cwd: &Path, args: &[&str], url: &str, token: &str) -> Output {
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_luuna-tui"));
    command
        .env_clear()
        .current_dir(cwd)
        .args(args)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("NO_COLOR", "1")
        .env("LUUNA_URL", url)
        .env("LUUNA_API_TOKEN", token)
        .stdin(Stdio::null());
    for name in ["PATH", "SystemRoot", "WINDIR", "PATHEXT"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command.output().unwrap()
}
fn example(name: &str) -> Vec<String> {
    let commands: Value = serde_json::from_str(include_str!("../commands.json")).unwrap();
    let spec = commands["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("{name} is not a command"));
    spec["example"]["args"]
        .as_array()
        .map(|args| {
            args.iter()
                .map(|a| a.as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}
fn strs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}
#[test]
fn every_group_verb_sends_exactly_what_its_flat_command_sends() {
    let cwd = tempfile::tempdir().unwrap();
    let mock = support::serve(|_| support::json(json!({})));
    for (group, verb, flat) in runtime_verbs() {
        {
            // `follow` streams until the run ends; its page is compared below.
            if verb == "follow" {
                continue;
            }
            let args = example(flat);
            let mut flat_argv = vec![flat.to_string()];
            flat_argv.extend(args.iter().cloned());
            flat_argv.push("--json".into());
            let mut grouped_argv = vec![group.to_string(), verb.to_string()];
            grouped_argv.extend(args.iter().cloned());
            grouped_argv.push("--json".into());
            let expected = run(cwd.path(), &strs(&flat_argv), &mock.url(), TOKEN);
            let sent = mock.take();
            let out = run(cwd.path(), &strs(&grouped_argv), &mock.url(), TOKEN);
            let grouped = mock.take();
            assert_eq!(
                out.status.code(),
                expected.status.code(),
                "{grouped_argv:?}"
            );
            assert_eq!(out.stdout, expected.stdout, "{grouped_argv:?}");
            assert_eq!(grouped.len(), sent.len(), "{grouped_argv:?}");
            for (a, b) in grouped.iter().zip(&sent) {
                assert_eq!(
                    (&a.method, &a.path, &a.query),
                    (&b.method, &b.path, &b.query),
                    "{grouped_argv:?}"
                );
            }
        }
    }
    assert_eq!(std::fs::read_dir(cwd.path()).unwrap().count(), 0);
}
#[test]
fn command_help_is_identical_for_flat_and_grouped_names_without_a_token() {
    let cwd = tempfile::tempdir().unwrap();
    let mock = support::serve(|_| support::json(json!({})));
    for (group, verb, flat) in runtime_verbs() {
        {
            // A flat name that is also a group word (tickets, memory, plan…) opens the group's
            // page with --help; its own page is `help <group> <verb>`.
            let expected = run(cwd.path(), &["help", flat], &mock.url(), "");
            assert!(expected.status.success(), "{flat}");
            if map::group(flat).is_none() {
                assert_eq!(
                    expected.stdout,
                    run(cwd.path(), &[flat, "--help"], &mock.url(), "").stdout
                );
                assert!(String::from_utf8_lossy(&expected.stdout)
                    .starts_with(&format!("luuna-tui {flat}")));
            }
            // The grouped page is the flat page with the group's own usage line and example.
            let expected = run(cwd.path(), &["help", group, verb], &mock.url(), "");
            let page = String::from_utf8_lossy(&expected.stdout).into_owned();
            assert!(
                page.starts_with(&format!("luuna-tui {group} {verb}")),
                "{page}"
            );
            assert!(
                page.contains(&format!("\n  luuna-tui {group} {verb}")),
                "example: {page}"
            );
            for args in [vec!["help", group, verb], vec![group, verb, "--help"]] {
                let out = run(cwd.path(), &args, &mock.url(), "");
                assert!(out.status.success(), "{args:?}");
                assert_eq!(out.stdout, expected.stdout, "{args:?}");
            }
        }
    }
    assert!(mock.take().is_empty());
}
#[test]
fn group_pages_are_local_and_unknown_verbs_are_usage_errors() {
    let cwd = tempfile::tempdir().unwrap();
    let mock = support::serve(|_| support::json(json!({})));
    for group in map::GROUPS {
        let bare = run(cwd.path(), &[group.word], &mock.url(), "");
        assert_eq!(bare.status.code(), Some(0), "{}", group.word);
        let page = String::from_utf8(bare.stdout).unwrap();
        for verb in group.verbs {
            assert!(
                page.contains(&format!("luuna-tui {} {}", group.word, verb.word)),
                "{page}"
            );
        }
        for args in [vec![group.word, "--help"], vec!["help", group.word]] {
            let out = run(cwd.path(), &args, &mock.url(), "");
            assert_eq!(out.status.code(), Some(0), "{args:?}");
            assert_eq!(String::from_utf8(out.stdout).unwrap(), page);
        }
        // An alias opens the same page.
        for alias in group.aliases {
            let out = run(cwd.path(), &[alias], &mock.url(), "");
            assert_eq!(String::from_utf8(out.stdout).unwrap(), page, "{alias}");
        }
        let unknown_help = run(cwd.path(), &["help", group.word, "bogus"], &mock.url(), "");
        assert_eq!(unknown_help.status.code(), Some(2));
    }
    // A group with no flat command of its own refuses a word that is not a verb.
    for group in ["ticket", "prompt", "repos"] {
        let unknown = run(cwd.path(), &[group, "bogus"], &mock.url(), "");
        assert_eq!(unknown.status.code(), Some(2), "{group}");
        assert!(String::from_utf8_lossy(&unknown.stderr).contains("bogus"));
    }
    assert!(mock.take().is_empty());
}
#[test]
fn group_words_that_are_flat_commands_still_reach_them() {
    let cwd = tempfile::tempdir().unwrap();
    let mock = support::serve(|_| support::json(json!({})));
    for flat in ["plan", "run", "memory", "tickets", "prompts", "orbit"] {
        let mut argv = vec![flat.to_string()];
        argv.extend(example(flat));
        argv.push("--json".into());
        let argv = argv.iter().map(String::as_str).collect::<Vec<_>>();
        let first = run(cwd.path(), &argv, &mock.url(), TOKEN);
        let sent = mock.take();
        assert!(
            !sent.is_empty(),
            "{argv:?} sent nothing: {}",
            String::from_utf8_lossy(&first.stderr)
        );
        // The flat command's own page is `help <group> <verb>` now; `<word> --help` is the group's.
        let (group, verb) = map::home_of(flat).unwrap();
        let help = run(
            cwd.path(),
            &["help", group.word, verb.word],
            &mock.url(),
            "",
        );
        let page = String::from_utf8(help.stdout).unwrap();
        assert!(
            page.starts_with(&format!("luuna-tui {} {} ", group.word, verb.word)),
            "{page}"
        );
    }
}
#[test]
fn a_missing_project_is_the_current_folders_project() {
    let cwd = tempfile::tempdir().unwrap();
    let folder = cwd.path().canonicalize().unwrap();
    let nested = folder.join("src");
    std::fs::create_dir(&nested).unwrap();
    let checkout = folder.to_string_lossy().into_owned();
    let mock = support::serve(move |request| {
        match request
            .path
            .rsplit_once("/api/v1")
            .map(|(_, p)| p)
            .unwrap_or(&request.path)
        {
            "/projects" => support::json(json!([{"id":"here"},{"id":"elsewhere"}])),
            "/projects/here" => support::json(
                json!({"project":{"id":"here"},"repositories":[{"repository_id":"app","local_path":checkout}]}),
            ),
            "/projects/elsewhere" => support::json(
                json!({"project":{"id":"elsewhere"},"repositories":[{"repository_id":"app","local_path":"/nowhere/else"}]}),
            ),
            _ => support::json(json!([])),
        }
    });
    let lookup = |r: &support::Request| {
        r.path.ends_with("/projects")
            || r.path.ends_with("/projects/here")
            || r.path.ends_with("/projects/elsewhere")
    };
    let named = run(
        &nested,
        &["tickets", "list", "here", "--json"],
        &mock.url(),
        TOKEN,
    );
    assert!(
        named.status.success(),
        "{}",
        String::from_utf8_lossy(&named.stderr)
    );
    let expected = mock.take();
    assert!(expected.iter().all(|r| !lookup(r)), "{expected:?}");
    let out = run(&nested, &["tickets", "list", "--json"], &mock.url(), TOKEN);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, named.stdout);
    let sent: Vec<_> = mock.take().into_iter().skip_while(&lookup).collect();
    assert_eq!(
        sent.iter()
            .map(|r| (&r.method, &r.path, &r.query))
            .collect::<Vec<_>>(),
        expected
            .iter()
            .map(|r| (&r.method, &r.path, &r.query))
            .collect::<Vec<_>>()
    );
    // Another registered project named explicitly is used as given, never replaced.
    let other = run(
        &nested,
        &["tickets", "list", "elsewhere", "--json"],
        &mock.url(),
        TOKEN,
    );
    assert!(other.status.success());
    assert!(mock.take().iter().any(|r| r.path.contains("elsewhere")));
    // Outside every project the command says how to fix it and sends nothing else.
    let outside = tempfile::tempdir().unwrap();
    let refused = run(outside.path(), &["tickets", "list"], &mock.url(), TOKEN);
    assert_eq!(refused.status.code(), Some(2));
    let message = String::from_utf8_lossy(&refused.stderr);
    assert!(
        message.contains("not inside a registered project")
            && message.contains("name the project: luuna-tui tickets list [project]"),
        "{message}"
    );
    assert!(mock.take().iter().all(lookup));
    // A project is added in front of the other words of a longer command, and a registered
    // project typed first is used as given (so the count stays short and the usage error shows).
    let hash = format!("sha256:{}", "a".repeat(64));
    let forget = run(
        &nested,
        &["memory", "forget", "memory-record-1", &hash, "--json"],
        &mock.url(),
        TOKEN,
    );
    assert!(
        forget.status.success(),
        "{}",
        String::from_utf8_lossy(&forget.stderr)
    );
    assert!(mock
        .take()
        .iter()
        .any(|r| r.method == "DELETE" && r.path.contains("/projects/here/memory/memory-record-1")));
    let named_short = run(
        &nested,
        &["memory", "forget", "elsewhere", "memory-record-1"],
        &mock.url(),
        TOKEN,
    );
    assert_eq!(named_short.status.code(), Some(2));
    // The usage error names the grouped verb as typed, never the hidden flat name.
    let short = String::from_utf8_lossy(&named_short.stderr);
    assert!(
        short.contains("luuna-tui memory forget is missing <hash>")
            && short.contains("Usage: luuna-tui memory forget [project] <memory-id> <hash>")
            && !short.contains("forget <project>"),
        "{short}"
    );
    assert!(mock
        .take()
        .iter()
        .all(|r| !r.path.contains("/projects/here/memory")));
    // A folder above a checkout is not inside it: nothing is guessed.
    let above = run(
        folder.parent().unwrap(),
        &["tickets", "list", "--json"],
        &mock.url(),
        TOKEN,
    );
    assert_eq!(above.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&above.stdout).unwrap();
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("not inside a registered project"),
        "{error}"
    );
    mock.take();
    // Flat names never infer: a shell command names its project (ADR 0074).
    let flat = run(&nested, &["tickets", "--json"], &mock.url(), TOKEN);
    assert_eq!(flat.status.code(), Some(2));
}
