//! The terminal help: the command list for `--help` and one page per command for
//! `<command> --help`. The Go reference printed only a usage line, which left
//! `luuna-beacon --help` (and `lu prompts --help`) without a single command. Help is
//! presentation only; no store format or command behaviour depends on it.

/// One command: its word, its arguments, one line on what it does, and its options.
pub struct Topic {
    pub name: &'static str,
    pub args: &'static str,
    pub summary: &'static str,
    pub options: &'static [(&'static str, &'static str)],
}

const SECTION: (&str, &str) = (
    "--section <name>=<body>",
    "a section (repeatable; --section <name> --body <text> also works)",
);

/// Every command the terminal dispatches, in the order `--help` lists them.
pub const TOPICS: &[Topic] = &[
    Topic {
        name: "init",
        args: "",
        summary: "Initialize .luuna/beacon/ in the current directory",
        options: &[],
    },
    Topic {
        name: "create",
        args: "",
        summary: "Create a new prompt",
        options: &[
            ("--name <name>", "prompt name (required)"),
            ("--description <text>", "one-line description"),
            ("--extends <prompt>", "inherit sections from another prompt"),
            (
                "--mixin <prompt>",
                "compose another prompt's sections (repeatable)",
            ),
            ("--tag <tag>", "tag (repeatable)"),
            ("--schema <schema>", "validate against a schema"),
            ("--emit-as <path>", "file the prompt emits to"),
            ("--emit-dir <dir>", "directory the prompt emits into"),
            ("--status <status>", "draft or active (default active)"),
            SECTION,
            ("--fm <key>=<value>", "frontmatter entry (repeatable)"),
        ],
    },
    Topic {
        name: "update",
        args: " <name>",
        summary: "Update a prompt; every change records a new version",
        options: &[
            ("--name <name>", "rename the prompt"),
            ("--description <text>", "replace the description"),
            ("--status <status>", "draft, active or archived"),
            ("--extends <prompt>", "change the parent prompt"),
            ("--schema <schema>", "change the schema"),
            ("--emit-as <path>", "change the emit file"),
            ("--emit-dir <dir>", "change the emit directory"),
            ("--tag <tag>", "add a tag (repeatable)"),
            ("--untag <tag>", "remove a tag (repeatable)"),
            SECTION,
            ("--add-section <name>=<body>", "add a section (repeatable)"),
            ("--remove-section <name>", "remove a section (repeatable)"),
            ("--mixin <prompt>", "add a mixin (repeatable)"),
            ("--remove-mixin <prompt>", "remove a mixin (repeatable)"),
            ("--fm <key>=<value>", "set a frontmatter entry (repeatable)"),
            (
                "--remove-fm <key>",
                "remove a frontmatter entry (repeatable)",
            ),
        ],
    },
    Topic {
        name: "archive",
        args: " <name>",
        summary: "Archive a prompt (a new version with status archived)",
        options: &[],
    },
    Topic {
        name: "list",
        args: "",
        summary: "List prompts",
        options: &[
            ("--status <status>", "only prompts with this status"),
            ("--tag <tag>", "only prompts with this tag"),
            ("--extends <prompt>", "only prompts that extend this prompt"),
            ("--mixin <prompt>", "only prompts that use this mixin"),
        ],
    },
    Topic {
        name: "show",
        args: " <name>[@version]",
        summary: "Show a prompt's latest version",
        options: &[],
    },
    Topic {
        name: "render",
        args: " <name>[@version]",
        summary: "Render a prompt with inheritance and mixins resolved",
        options: &[("--format json", "print the resolved prompt as JSON")],
    },
    Topic {
        name: "history",
        args: " <name>",
        summary: "List a prompt's versions, newest first",
        options: &[("--limit <n>", "versions to show (default 20)")],
    },
    Topic {
        name: "diff",
        args: " <name> <from> <to>",
        summary: "Show the sections changed between two versions",
        options: &[],
    },
    Topic {
        name: "tree",
        args: " <name>",
        summary: "Show a prompt's ancestors, mixins and children",
        options: &[],
    },
    Topic {
        name: "pin",
        args: " <name>@<version>",
        summary: "Pin a prompt to the version given",
        options: &[],
    },
    Topic {
        name: "unpin",
        args: " <name>",
        summary: "Unpin a prompt",
        options: &[],
    },
    Topic {
        name: "stats",
        args: "",
        summary: "Count prompts by status and tag",
        options: &[],
    },
    Topic {
        name: "validate",
        args: " <name>",
        summary: "Validate a prompt against its schema",
        options: &[("--all", "validate every prompt that names a schema")],
    },
    Topic {
        name: "schema",
        args: " <create|list|show|rule add>",
        summary: "Manage validation schemas",
        options: &[
            ("create --name <name>", "create a schema"),
            ("  --required <a,b>", "sections the schema requires"),
            (
                "  --optional <a,b>",
                "sections the schema lists as optional",
            ),
            ("list", "list schemas"),
            ("show <schema>", "show one schema"),
            ("rule add <schema>", "add a rule"),
            ("  --section <name>", "the section the rule checks"),
            ("  --pattern <regex>", "the pattern the section must match"),
            ("  --message <text>", "the message when it does not"),
        ],
    },
    Topic {
        name: "emit",
        args: " [name]",
        summary: "Write rendered prompts to their emit files",
        options: &[
            ("--all", "emit every active prompt"),
            (
                "--check",
                "report emit files that are out of date (implies --all)",
            ),
            ("--dry-run", "show what would be written"),
            (
                "--force",
                "rewrite files even when they are already up to date",
            ),
            ("--out <path>", "write this prompt to a different file"),
            ("--out-dir <dir>", "write into a different directory"),
        ],
    },
    Topic {
        name: "import",
        args: " <markdown-file>",
        summary: "Import a Markdown file as a prompt, one section per `## ` heading",
        options: &[
            ("--name <name>", "prompt name (required)"),
            ("--tag <tag>", "tag (repeatable)"),
            ("--no-split", "keep the whole file as one section"),
        ],
    },
    Topic {
        name: "config",
        args: " <schema|show|set|unset>",
        summary: "Read and write .luuna/beacon/config.yaml",
        options: &[
            ("schema", "print the configuration schema"),
            (
                "show [--path <key>]",
                "print the configuration or one value",
            ),
            ("set <key> <value>", "set a value"),
            ("unset <key>", "remove a value"),
        ],
    },
    Topic {
        name: "skill",
        args: " <subcommand>",
        summary: "Store and export agent skills",
        options: ARTIFACT_OPTIONS,
    },
    Topic {
        name: "agent",
        args: " <subcommand>",
        summary: "Store and export agent definitions",
        options: ARTIFACT_OPTIONS,
    },
    Topic {
        name: "bundle",
        args: " <subcommand>",
        summary: "Store and export plugin bundles",
        options: ARTIFACT_OPTIONS,
    },
    Topic {
        name: "prime",
        args: "",
        summary: "Print Beacon workflow context (or .luuna/beacon/PRIME.md)",
        options: &[
            ("--compact", "a shorter summary"),
            ("--export", "print the built-in context, ignoring PRIME.md"),
        ],
    },
    Topic {
        name: "onboard",
        args: "",
        summary: "Add the Beacon section to CLAUDE.md or AGENTS.md",
        options: &[
            ("--stdout", "print the section instead of writing it"),
            ("--check", "report whether the section is current"),
        ],
    },
    Topic {
        name: "doctor",
        args: "",
        summary: "Check the prompt store's health",
        options: &[("--fix", "remove stale lock files")],
    },
    Topic {
        name: "sync",
        args: "",
        summary: "Stage and commit .luuna/beacon/ changes",
        options: &[("--status", "show uncommitted files without committing")],
    },
    Topic {
        name: "upgrade",
        args: "",
        summary: "Update Luuna Beacon through a reviewed Luuna checkout",
        options: &[],
    },
    Topic {
        name: "completions",
        args: " <bash|zsh|fish>",
        summary: "Print a shell completion script",
        options: &[],
    },
];

const ARTIFACT_OPTIONS: &[(&str, &str)] = &[
    (
        "import <path> --name <name>",
        "store a new artifact from a file or folder",
    ),
    ("update <ref> <path>", "store a new version"),
    ("list", "list stored artifacts"),
    ("show <ref>", "show one artifact"),
    ("verify [ref]", "check stored content against its digests"),
    ("history <ref>", "list an artifact's versions"),
    ("read <ref> <file>", "print a stored file"),
    (
        "export <ref> --target claude|codex",
        "write an artifact where that agent reads it",
    ),
    (
        "  --out <path>",
        "write here instead (required for bundles)",
    ),
    (
        "  --force",
        "replace an existing export (a folder only if Beacon wrote it)",
    ),
];

const GLOBAL: &[(&str, &str)] = &[
    ("-h, --help", "show help"),
    ("-v, --version", "print the version"),
    ("--json", "output as JSON"),
    ("-q, --quiet", "suppress non-error output"),
    ("--timing", "print execution time to stderr"),
];

fn table(rows: &[(String, &str)]) -> String {
    let width = rows.iter().map(|(left, _)| left.len()).max().unwrap_or(0);
    rows.iter()
        .map(|(left, right)| format!("  {left:width$}  {right}\n"))
        .collect()
}

/// The topic a command word names.
pub fn topic(name: &str) -> Option<&'static Topic> {
    TOPICS.iter().find(|t| t.name == name)
}

/// `luuna-beacon --help`: every command, then the options every command takes.
pub fn overview(version: &str) -> String {
    let commands: Vec<(String, &str)> = TOPICS
        .iter()
        .map(|t| (format!("{}{}", t.name, t.args), t.summary))
        .collect();
    let global: Vec<(String, &str)> = GLOBAL.iter().map(|(l, r)| (l.to_string(), *r)).collect();
    format!(
        "Luuna Beacon v{version} — Prompt management & composition\n\n\
         Usage: luuna-beacon <command> [options]\n\n\
         Commands:\n{}\nOptions:\n{}\n\
         Run 'luuna-beacon <command> --help' for command-specific help.\n",
        table(&commands),
        table(&global)
    )
}

/// `luuna-beacon <command> --help`, or None for a word that is not a command.
pub fn page(name: &str) -> Option<String> {
    let t = topic(name)?;
    let mut text = format!(
        "Usage: luuna-beacon {}{} [options]\n\n{}\n",
        t.name, t.args, t.summary
    );
    if !t.options.is_empty() {
        let rows: Vec<(String, &str)> =
            t.options.iter().map(|(l, r)| (l.to_string(), *r)).collect();
        text.push_str(&format!("\nOptions:\n{}", table(&rows)));
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_dispatched_command_has_a_page() {
        // The words `dispatch` in mod.rs routes, and the completion list.
        for name in "init create update archive list show render emit stats tree pin unpin config \
                     schema skill agent bundle prime onboard doctor validate import diff sync \
                     upgrade history completions"
            .split_whitespace()
        {
            assert!(page(name).is_some(), "{name} has no help page");
            assert!(
                overview("0").contains(&format!("\n  {name}")),
                "{name} missing"
            );
        }
        assert_eq!(TOPICS.len(), 27);
    }

    #[test]
    fn pages_name_their_options() {
        let create = page("create").unwrap();
        assert!(create.starts_with("Usage: luuna-beacon create [options]\n"));
        assert!(create.contains("--name <name>"));
        assert!(page("nope").is_none());
    }
}
