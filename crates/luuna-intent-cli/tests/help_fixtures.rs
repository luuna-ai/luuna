//! Permanent, language-independent byte fixtures for the public help surface.
//!
//! These files were captured from the TypeScript implementation before the
//! native cutover.  This test runs the commands in process, as `lu intent` does.

mod support;

use std::fs;

const COMMANDS: &[&str] = &[
    "init",
    "setup",
    "guard",
    "plant",
    "think",
    "flow",
    "adopt",
    "mv",
    "tend",
    "accept",
    "reject",
    "link",
    "scan",
    "unlink",
    "commit",
    "status",
    "compost",
    "tier",
    "context",
    "prime",
    "drift",
    "ask",
    "note",
    "propose",
    "sprout",
    "heading",
    "show-idea",
    "blame",
    "list",
    "queue",
    "log",
    "view",
    "verify",
];

fn fixture(path: &str) -> Vec<u8> {
    fs::read(support::compat_root().join(path))
        .unwrap_or_else(|error| panic!("read fixture {path}: {error}"))
}

fn run(args: &[&str]) -> (i32, String, String) {
    support::run_in(&support::compat_root(), args, &[], None)
}

fn assert_help(args: &[&str], expected: &[u8]) {
    let (exit, stdout, stderr) = run(args);
    assert_eq!(exit, 0, "exit for {args:?}");
    assert!(stderr.is_empty(), "stderr for {args:?}: {stderr}");
    assert!(
        stdout.as_bytes() == expected,
        "help bytes for {args:?}\nactual:\n{stdout}\nexpected:\n{}",
        String::from_utf8_lossy(expected),
    );
}

#[test]
fn public_help_is_byte_stable_without_the_typescript_runtime() {
    let root = fixture("help/root.txt");
    for args in [["--help"].as_slice(), ["-h"].as_slice()] {
        assert_help(args, &root);
    }

    for command in COMMANDS {
        let expected = fixture(&format!("help/{command}.txt"));
        assert_help(&[*command, "--help"], &expected);
        assert_help(&["help", *command], &expected);
        // Help wins before output selection, so a trailing --json remains
        // plaintext help rather than becoming a JSON envelope.
        assert_help(&[*command, "--help", "--json"], &expected);
    }
}
