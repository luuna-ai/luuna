//! The command map (ADR 0076): every `lu <group> <verb>` and the one thing it runs.
//!
//! A verb runs either a runtime command from the catalog (commands.json), which goes through
//! the runtime with its approvals and provenance, or a component command (Missions, Atlas,
//! Beacon), which runs in process on the current folder's `.luuna/` store with its own flags
//! and data formats unchanged. Each word maps to exactly one target. Where the runtime and a
//! component share a word, the runtime command owns it and the component's command gets its own
//! word (`tickets new-issue` is Missions `create`, `prompts resolve` is Beacon `render`, ADR 0078).
//! The help, the dispatch and the tests all read this table, so it is the only place a verb
//! is added, renamed or moved.

/// What a verb runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A runtime command, by its flat catalog name.
    Runtime(&'static str),
    /// A component command: the component, the words that replace the verb, and words added
    /// after the user's own arguments.
    Component {
        component: &'static str,
        head: &'static [&'static str],
        tail: &'static [&'static str],
    },
}

/// One `lu <group> <verb>`.
#[derive(Debug)]
pub struct Verb {
    pub word: &'static str,
    pub target: Target,
    /// Arguments as shown in help (component verbs only; runtime verbs read the catalog).
    pub args: &'static str,
    /// One line on what it does (component verbs only; runtime verbs read the catalog).
    pub summary: &'static str,
}

/// One group of verbs.
#[derive(Debug)]
pub struct Group {
    pub word: &'static str,
    pub title: &'static str,
    pub blurb: &'static str,
    /// Other words that open this group (older names). Never shown in help.
    pub aliases: &'static [&'static str],
    /// A note printed under the group's verbs in its help page.
    pub note: &'static str,
    pub verbs: &'static [Verb],
}

const fn rt(word: &'static str, flat: &'static str) -> Verb {
    Verb {
        word,
        target: Target::Runtime(flat),
        args: "",
        summary: "",
    }
}

const fn missions(
    word: &'static str,
    command: &'static [&'static str],
    args: &'static str,
    summary: &'static str,
) -> Verb {
    component(word, "missions", command, args, summary)
}
const fn atlas(
    word: &'static str,
    command: &'static [&'static str],
    args: &'static str,
    summary: &'static str,
) -> Verb {
    component(word, "atlas", command, args, summary)
}
const fn beacon(
    word: &'static str,
    command: &'static [&'static str],
    args: &'static str,
    summary: &'static str,
) -> Verb {
    component(word, "beacon", command, args, summary)
}
const fn intent(
    word: &'static str,
    command: &'static [&'static str],
    args: &'static str,
    summary: &'static str,
) -> Verb {
    component(word, "intent", command, args, summary)
}
const fn boards(
    word: &'static str,
    command: &'static [&'static str],
    args: &'static str,
    summary: &'static str,
) -> Verb {
    component(word, "boards", command, args, summary)
}
const fn links(
    word: &'static str,
    command: &'static [&'static str],
    args: &'static str,
    summary: &'static str,
) -> Verb {
    component(word, "links", command, args, summary)
}
const fn component(
    word: &'static str,
    component: &'static str,
    command: &'static [&'static str],
    args: &'static str,
    summary: &'static str,
) -> Verb {
    Verb {
        word,
        target: Target::Component {
            component,
            head: command,
            tail: &[],
        },
        args,
        summary,
    }
}

/// Every group, in the order `lu --help` lists them.
pub const GROUPS: &[Group] = &[
    Group {
        word: "tickets",
        title: "Tickets",
        blurb: "Work items in the project's ticket source (Missions), with their dependencies and breakdowns.",
        aliases: &["ticket"],
        note: "<ticket> is a Luuna ticket id (lu tickets list). <issue> is the Missions id of its \
               record in .luuna/missions/ (lu tickets ready, lu tickets show-issue, or lu tickets source <ticket>). \
               close-ticket and reopen-ticket change a <ticket> through the runtime from any folder, while close \
               closes an <issue> in the current folder's store; reconcile-all then brings a project's tickets up to date.",
        verbs: &[
            rt("list", "tickets"),
            rt("create", "create-ticket"),
            rt("show", "show-ticket"),
            rt("edit", "edit-ticket"),
            rt("close-ticket", "close-ticket"),
            rt("reopen-ticket", "reopen-ticket"),
            rt("source", "ticket-source"),
            rt("reconcile", "reconcile-ticket"),
            rt("reconcile-all", "reconcile-tickets"),
            rt("adopt", "adopt-issue"),
            missions("query", &["list"], "", "List issues with filters: status, type, label, priority, assignee"),
            missions("new-issue", &["create"], "", "Create an issue directly in the store (agents; lu tickets create goes through the runtime)"),
            missions("show-issue", &["show"], " <issue> [issues...]", "Show Missions issues by their store id"),
            missions("ready", &["ready"], "", "Open issues with no unresolved blockers"),
            missions("blocked", &["blocked"], "", "Issues waiting on a blocker"),
            missions("search", &["search"], " <query>", "Search issue titles and descriptions"),
            missions("stats", &["stats"], "", "Issue counts by status, type and priority"),
            Verb {
                word: "claim",
                target: Target::Component {
                    component: "missions",
                    head: &["update"],
                    tail: &["--claim"],
                },
                args: " <issue>",
                summary: "Claim an issue: open to in progress, assigned to you (fails if taken)",
            },
            missions("update", &["update"],
                " <issue>",
                "Change an issue's status, assignee, description or extensions in the store",
            ),
            missions("close", &["close"], " <issue> [issues...]", "Close one or more issues"),
            missions("block", &["block"], " <issue>", "Add a blocker to an issue"),
            missions("unblock", &["unblock"], " <issue>", "Remove blockers from an issue"),
            missions("dep", &["dep"], " <add|remove|list>", "Manage issue dependencies"),
            missions("label", &["label"], " <add|remove|list|list-all>", "Manage issue labels"),
            missions("breakdown", &["plan"],
                " <subcommand>",
                "Break an issue into child issues from a plan template (Missions plans)",
            ),
            missions("issue-templates", &["tpl"], " <subcommand>", "Issue templates you pour into several issues at once"),
            missions("prime", &["prime"], "", "Print agent context: the workflow and live ready work"),
            missions("sync", &["sync"], "", "Stage and commit .luuna/missions/ changes"),
            missions("doctor", &["doctor"], "", "Check the ticket store's health and data integrity"),
            missions("init", &["init"], "", "Create .luuna/missions/ in the current folder"),
            missions("config", &["config"], " <subcommand>", "Read and write .luuna/missions/config.yaml"),
            missions("onboard", &["onboard"], "", "Add the tickets section to CLAUDE.md or AGENTS.md"),
            missions("setup", &["setup"], " <target>", "Install agent hooks (prime at session start, guard the store)"),
            missions("guard", &["guard"], "", "Agent hook: refuse direct edits to .luuna/missions/ (reads the hook's JSON on stdin)"),
            missions("import-beads", &["migrate-from-beads"], "", "Import issues from a Beads store"),
        ],
    },
    Group {
        word: "memory",
        title: "Expert memory",
        blurb: "Project knowledge (Atlas): scoped memories with provenance and typed expertise records.",
        aliases: &[],
        note: "add, correct, promote and forget work on scoped memories through the runtime, \
               bound to exact hashes. record, edit and delete work on every Atlas record type \
               (convention, pattern, failure, decision, reference, guide) in .luuna/atlas/.",
        verbs: &[
            rt("list", "memory"),
            rt("add", "remember"),
            rt("correct", "correct-memory"),
            rt("promote", "promote"),
            rt("forget", "forget"),
            rt("retention", "retention"),
            rt("set-retention", "set-retention"),
            rt("apply-retention", "apply-retention"),
            rt("starter", "memory-starter"),
            rt("export", "export-user-memory"),
            atlas("record", &["record"], " <domain> [content]", "Record a typed expertise record"),
            atlas("edit", &["edit"], " <domain> <id>", "Edit an expertise record"),
            atlas("outcome", &["outcome"], " <domain> <id>", "Append an outcome to a record"),
            atlas("query", &["query"], " [domain]", "List a domain's records with filters"),
            atlas("search", &["search"], " [query]", "Search records across domains"),
            atlas("show", &["show"], " <ids...>", "Show full records by id"),
            atlas("prime", &["prime"], " [domains...]", "Print agent context: a budget-capped record index"),
            atlas("recent", &["ready"], "", "Records added or updated recently"),
            atlas("status", &["status"], "", "Domain health and record counts"),
            atlas("stale", &["stale"], " [domains...]", "Records whose anchors changed or that passed their shelf life"),
            atlas("rank", &["rank"], " [domain]", "Rank records by confirmation score"),
            atlas("learn", &["learn"], "", "Changed files and the domains to record learnings in"),
            atlas("diff", &["diff"], "", "Record changes since a git ref"),
            atlas("audit", &["audit"], "", "Corpus health: evidence coverage, rule density, domain mix"),
            atlas("validate", &["validate"], "", "Validate records against their schemas"),
            atlas("doctor", &["doctor"], "", "Check record integrity (--fix strips broken anchors)"),
            atlas("compact", &["compact"], " [domain]", "Find and apply record compactions"),
            atlas("prune", &["prune"], "", "Archive stale records and demote superseded ones"),
            atlas("archive", &["archive"], " <domain> [id]", "Archive live records"),
            atlas("restore", &["restore"], " <id>", "Restore an archived record"),
            atlas("delete", &["delete"], " <domain> [id]", "Delete records"),
            atlas("move", &["move"], " <source-domain> <id> <target-domain>", "Move a record to another domain"),
            atlas("add-domain", &["add"], " <domain>", "Add an expertise domain"),
            atlas("delete-domain", &["delete-domain"], " <domain>", "Delete a domain and its records"),
            atlas("sync", &["sync"], "", "Validate, stage and commit .luuna/atlas/ changes"),
            atlas("init", &["init"], "", "Create .luuna/atlas/ in the current project"),
            atlas("config", &["config"], " <subcommand>", "Read and write .luuna/atlas/config.yaml"),
            atlas("onboard", &["onboard"], "", "Add the memory section to CLAUDE.md or AGENTS.md"),
            atlas("setup", &["setup"], " [provider]", "Install the integration for an agent provider"),
            atlas("hook", &["hook"], "", "Agent hook handler that setup installs (reads the hook's JSON on stdin)"),
        ],
    },
    Group {
        word: "prompts",
        title: "Prompts",
        blurb: "Versioned prompts (Beacon), selected into plans.",
        aliases: &["prompt"],
        note: "save stores a plain prompt body through the runtime. create and update build \
               structured prompts (sections, inheritance, mixins) in .luuna/beacon/.",
        verbs: &[
            rt("list", "prompts"),
            rt("save", "save-prompt"),
            rt("render", "render-prompt"),
            beacon("query", &["list"], "", "List prompts with filters: status, tag, extends, mixin"),
            beacon("create", &["create"], "", "Create a structured prompt (sections, inheritance, mixins)"),
            beacon("update", &["update"], " <name>", "Change a structured prompt; records a new version"),
            beacon("show", &["show"], " <name>[@version]", "Show a prompt"),
            beacon("resolve", &["render"], " <name>[@version]", "Print a structured prompt with its inheritance and mixins applied"),
            beacon("history", &["history"], " <name>", "A prompt's versions, newest first"),
            beacon("diff", &["diff"], " <name> <from> <to>", "Sections changed between two versions"),
            beacon("tree", &["tree"], " <name>", "A prompt's ancestors, mixins and children"),
            beacon("pin", &["pin"], " <name>@<version>", "Pin a prompt to a version"),
            beacon("unpin", &["unpin"], " <name>", "Unpin a prompt"),
            beacon("archive", &["archive"], " <name>", "Archive a prompt"),
            beacon("stats", &["stats"], "", "Prompt counts by status and tag"),
            beacon("validate", &["validate"], " <name>", "Validate a prompt against its schema"),
            beacon("schema", &["schema"], " <create|list|show|rule add>", "Manage validation schemas"),
            beacon("emit", &["emit"], " [name]", "Write rendered prompts to their emit files"),
            beacon("import", &["import"], " <markdown-file>", "Import a Markdown file as a prompt"),
            beacon("skill", &["skill"], " <subcommand>", "Store and export agent skills"),
            beacon("agent", &["agent"], " <subcommand>", "Store and export agent definitions"),
            beacon("bundle", &["bundle"], " <subcommand>", "Store and export plugin bundles"),
            beacon("prime", &["prime"], "", "Print agent context for prompts"),
            beacon("sync", &["sync"], "", "Stage and commit .luuna/beacon/ changes"),
            beacon("doctor", &["doctor"], "", "Check the prompt store's health"),
            beacon("init", &["init"], "", "Create .luuna/beacon/ in the current folder"),
            beacon("config", &["config"], " <subcommand>", "Read and write .luuna/beacon/config.yaml"),
            beacon("onboard", &["onboard"], "", "Add the prompts section to CLAUDE.md or AGENTS.md"),
            component("library", "library", &["library"], " <list|show|add|install|export>", "Starter prompts: add them here, install them in claude, codex, pi or opencode, or export them to git"),
        ],
    },
    Group {
        word: "intent",
        title: "Intent",
        blurb: "Why the project exists and where you want it to go, in your own words. Agents may ask, \
                note and propose; only a person accepts.",
        aliases: &[],
        note: "Intent lives in .luuna/roots/, a name kept so existing projects need no migration. \
               plant, think, flow, adopt and tend open your editor or an interactive session, so they \
               need a terminal. Agent verbs take --as agent:<name>. accept and reject decide proposals \
               through the runtime; adopt and reject-sprout decide sprouts.",
        verbs: &[
            rt("show", "intent-show"),
            rt("proposals", "intent-proposals"),
            rt("questions", "intent-questions"),
            rt("sprouts", "intent-sprouts"),
            rt("accept", "intent-accept"),
            rt("reject", "intent-reject"),
            rt("reject-sprout", "intent-reject-sprout"),
            intent("init", &["init"], "", "Create .luuna/roots/ in the current folder"),
            intent("setup", &["setup"], " claude [--project|--user] [--remove]", "Install the agent hooks: prime on start, guard on edits"),
            intent("guard", &["guard"], "", "Agent hook handler that setup installs: refuses agent edits to .luuna/roots/human/"),
            intent("plant", &["plant"], " [statement]", "Write down a new idea. With no statement, opens $EDITOR"),
            intent("think", &["think"], " [id]", "Think an idea through, answering the open questions"),
            intent("flow", &["flow"], " [id]", "Think, review and plant in one session while an agent works alongside"),
            intent("adopt", &["adopt"], " <sprout-id>", "Turn an agent's sprout into your own idea"),
            intent("mv", &["mv"], " <id> <new-slug>", "Rename an idea or sprout (the id stays)"),
            intent("tend", &["tend"], "", "Review proposals, sprouts and expiring items interactively"),
            intent("link", &["link"], " <a> <b> <rel>", "Link two ideas directly"),
            intent("scan", &["scan"], " [id]", "Find mentions in edits made outside a session"),
            intent("unlink", &["unlink"], " <edge-id>", "Remove a link"),
            intent("commit", &["commit"], " <id>", "Mark an idea committed"),
            intent("status", &["status"], " <id> <status>", "Change an idea's status"),
            intent("compost", &["compost"], " <id>", "Retire an idea"),
            intent("tier", &["tier"], " <id> [0-3|default]", "Set how much agents may do on one idea"),
            intent("context", &["context"], " <id>", "One idea in full for an agent: prose, neighbors, history"),
            intent("prime", &["prime"], "", "Accepted intent as agent context"),
            intent("drift", &["drift"], "", "Ideas a repository change touches (the Stop hook at tier 3)"),
            intent("ask", &["ask"], " <id> <question>", "An agent asks you a question about an idea"),
            intent("note", &["note"], " <id> --file <path>", "An agent attaches research or a diagram to an idea"),
            intent("propose", &["propose"], " edge|split|merge|compost …", "An agent proposes a link, split, merge or retirement"),
            intent("sprout", &["sprout"], " <statement>", "An agent proposes a new idea for you to adopt or reject"),
            intent("heading", &["heading"], " <text> --cite <id>:<quote>", "An agent says where a flow session is going"),
            intent("show-idea", &["show-idea"], " <id>", "One idea or sprout with its links, questions and history"),
            intent("blame", &["blame"], " <id>", "Which question each line of an idea answered"),
            intent("list", &["list"], "", "List ideas and sprouts"),
            intent("queue", &["queue"], "", "What needs you: open questions, pending proposals, sprouts"),
            intent("log", &["log"], " [id]", "Event history, for everything or one idea"),
            intent("view", &["view"], "", "The whole picture: anchors, what serves them, tensions, questions"),
            intent("verify", &["verify"], "", "Check the human/agent boundary and the graph"),
        ],
    },
    Group {
        word: "boards",
        title: "Board",
        blurb: "The project's tickets as a kanban board, and as a markdown board file you can edit in \
                your notes (ADR 0101).",
        aliases: &[],
        note: "The board file is .luuna/board/board.md (git-ignored): move a card under another heading, \
               tick it, retitle it or add a \"- [ ] new card\" line, then boards sync. Deleting a line \
               changes nothing. lu links project links the file into your notes vault.",
        verbs: &[
            boards("show", &["show"], " [--all] [--json]", "Open, In progress and Closed tickets"),
            boards("sync", &["sync"], " [--json]", "Apply the board file's edits to the tickets, then write it again"),
            boards("path", &["path"], " [--json]", "The board file's path"),
            boards("move", &["move"], " <ticket> <column> [--json]", "Move a ticket to Open, In progress or Closed"),
            boards("add", &["add"], " <column> <title…> [--json]", "File a ticket in a column"),
            boards("rename", &["rename"], " <ticket> <title…> [--json]", "Retitle a ticket"),
            boards("done", &["done"], " <ticket> [--json]", "Close a ticket"),
            boards("reopen", &["reopen"], " <ticket> [--json]", "Reopen a ticket"),
        ],
    },
    Group {
        word: "links",
        title: "Notes vault",
        blurb: "Your notes folder, and this project's board linked into it, kept per person in \
                ~/.config/luuna/links.toml (ADR 0101).",
        aliases: &[],
        note: "project puts a symbolic link at <vault>/Projects/<project>/board.md to the project's \
               .luuna/board/board.md. Nothing in the vault is replaced or deleted except a link lu links made.",
        verbs: &[
            links("vault", &["vault"], " [<folder>] [--dir <folder>] [--json]", "Name your notes folder (no folder: show it)"),
            links("project", &["project"], " [--name <n>] [--remove] [--json]", "Link this project's board into the vault"),
            links("list", &["list"], " [--json]", "The vault and the project boards linked into it"),
        ],
    },
    Group {
        word: "repos",
        title: "Repositories",
        blurb: "Every repository of a project at once, and a shell that reaches only them (ADR 0036).",
        aliases: &["orbit"],
        note: "repos sandbox takes the project from the current folder only when nothing follows \
               it; with a command after it, name the project first: repos sandbox <project> <command…>. \
               repos tidy shows what blocks a run; --stash, --ignore-untracked and --restore clear it \
               without discarding anything (ADR 0079). repos git shows a checkout's changes, branches, \
               log and stashes; repos git-do stages, commits, switches or creates branches, fetches, \
               pulls (fast-forward only), pushes (never forced) and stashes, for you or an agent (ADR 0096).",
        verbs: &[
            rt("list", "orbit"),
            rt("exec", "orbit-exec"),
            rt("run", "orbit-run"),
            rt("sync", "orbit-sync"),
            rt("tidy", "orbit-tidy"),
            rt("git", "git"),
            rt("git-diff", "git-diff"),
            rt("git-do", "git-do"),
            rt("sandbox", "sbx"),
        ],
    },
    Group {
        word: "explore",
        title: "Exploration",
        blurb: "Opt-in, read-only agents explore a project and propose checks, memory and tickets (ADR 0088).",
        aliases: &[],
        note: "explore followed by anything that is not a verb starts an exploration: explore [project] \
               --area testing,config. Each proposal is accepted or rejected one by one with --by <your name>; \
               nothing is recorded, run or confirmed before that.",
        verbs: &[
            rt("start", "explore"),
            rt("list", "explorations"),
            rt("show", "explore-show"),
            rt("proposals", "explore-proposals"),
            rt("accept", "explore-accept"),
            rt("reject", "explore-reject"),
            rt("cancel", "explore-cancel"),
        ],
    },
    Group {
        word: "plan",
        title: "Plans and approval",
        blurb: "Immutable plan revisions; approval binds to one exact hash.",
        aliases: &[],
        note: "",
        verbs: &[
            rt("create", "plan"),
            rt("list", "plans"),
            rt("show", "show-plan"),
            rt("approve", "approve"),
            rt("approve-policy", "approve-policy"),
            rt("scout", "scout"),
            rt("scouting", "scouting"),
            rt("scouting-cancel", "scouting-cancel"),
            rt("policy", "approval-policy"),
            rt("set-policy", "set-approval-policy"),
            rt("autonomy", "autonomy"),
            rt("set-autonomy", "set-autonomy"),
            rt("autonomy-pause", "autonomy-pause"),
            rt("autonomy-resume", "autonomy-resume"),
            rt("autonomy-return", "autonomy-return"),
        ],
    },
    Group {
        word: "run",
        title: "Runs and candidates",
        blurb: "Implement, follow, validate and review a candidate.",
        aliases: &[],
        note: "",
        verbs: &[
            rt("list", "runs"),
            rt("show", "run"),
            rt("events", "events"),
            rt("audit", "audit"),
            rt("follow", "follow"),
            rt("implement", "implement"),
            rt("candidate", "candidate"),
            rt("diff", "diff"),
            rt("validate", "validate"),
            rt("repair", "repair"),
            rt("hands-off", "hands-off"),
            rt("tasks", "tasks"),
            rt("attempts", "attempts"),
            rt("worktrees", "worktrees"),
            rt("artifact", "artifact"),
            rt("cancel", "cancel"),
            rt("dismiss", "dismiss"),
        ],
    },
];

/// The group a word opens: its own word or one of its aliases.
pub fn group(word: &str) -> Option<&'static Group> {
    GROUPS
        .iter()
        .find(|g| g.word == word || g.aliases.contains(&word))
}

impl Group {
    pub fn verb(&self, word: &str) -> Option<&'static Verb> {
        // GROUPS is 'static, so every Group reached through `group` is too.
        let verbs: &'static [Verb] = self.verbs;
        verbs.iter().find(|v| v.word == word)
    }
}

/// The verb a group runs when the word after it is not one of its verbs (a project, a flag):
/// `lu explore app --area testing` is `lu explore start app --area testing` (ADR 0088). A bare
/// group word still prints its page.
pub fn default_verb(group: &str) -> Option<&'static str> {
    match group {
        "explore" => Some("start"),
        _ => None,
    }
}

/// The group and verb a runtime command is listed under, if any.
pub fn home_of(flat: &str) -> Option<(&'static Group, &'static Verb)> {
    GROUPS.iter().find_map(|g| {
        g.verbs
            .iter()
            .find(|v| matches!(v.target, Target::Runtime(f) if f == flat))
            .map(|v| (g, v))
    })
}

/// The program name a component's own help and messages use.
pub fn component_program(component: &str) -> &'static str {
    match component {
        "missions" => "luuna-missions",
        "atlas" => "luuna-atlas",
        // Intent's help names `lu intent` itself (ADR 0080); this is the name it used before.
        "intent" => "luuna-roots",
        _ => "luuna-beacon",
    }
}

/// The component argv a component verb runs with the user's arguments.
pub fn component_argv(head: &[&str], tail: &[&str], args: &[String]) -> Vec<String> {
    // The tail is an option, so it goes before a `--` the user typed, never after it.
    let split = args.iter().position(|a| a == "--").unwrap_or(args.len());
    head.iter()
        .map(|s| s.to_string())
        .chain(args[..split].iter().cloned())
        .chain(tail.iter().map(|s| s.to_string()))
        .chain(args[split..].iter().cloned())
        .collect()
}

/// `lu <group> <verb> …` for a component verb: the component and its argv, or None when the
/// words are not a component verb (a runtime verb, a group page, or not a group at all).
pub fn component_call(
    argv: &[String],
) -> Option<(&'static str, Vec<String>, &'static Group, &'static Verb)> {
    let group = group(argv.first()?)?;
    let verb = group.verb(argv.get(1)?)?;
    match verb.target {
        Target::Component {
            component,
            head,
            tail,
        } => Some((
            component,
            component_argv(head, tail, &argv[2..]),
            group,
            verb,
        )),
        Target::Runtime(_) => None,
    }
}

/// Top-level local words beside the groups (ADR 0086): each runs in the client on the current
/// folder, with no runtime and no saved credentials, like a component verb. Word, arguments as
/// shown in help, summary.
pub const LOCAL: &[(&str, &str, &str)] = &[
    (
        "prime",
        " [--budget <tokens>]",
        "Print agent context: the tickets, memory and prompts of every Luuna store in the current folder",
    ),
    (
        "watch",
        " [--name <n>] [--debug] [--dry-run] -- <command…>",
        "Run your app with its logs captured; jev files a ticket per new warning, error or crash (ADR 0099)",
    ),
    (
        "jev",
        " status|scan|sweep|always|brief",
        "Triage logs into tickets: scan a log, sweep Luuna's own log, always-on mode, an agent brief (ADR 0099)",
    ),
];

/// The local word `word` is, if any.
pub fn local(word: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    LOCAL.iter().find(|(w, _, _)| *w == word)
}

/// The component's help text rewritten as a `lu` page: the usage line names the lu verb, and
/// every `luuna-<component> <command>` the map knows becomes `lu <group> <verb>`.
pub fn component_page(
    program: &str,
    group: &Group,
    verb: &Verb,
    sub: &[String],
    component_help: &str,
) -> String {
    let mut out = if sub.is_empty() {
        format!(
            "{program} {} {}{} [options]\n\n  {}\n",
            group.word, verb.word, verb.args, verb.summary
        )
    } else {
        // A subcommand's page (`lu tickets dep add --help`): the component's own usage line with
        // its program and command words replaced, and its own description.
        let lu = format!("{program} {} {} {}", group.word, verb.word, sub.join(" "));
        let lines: Vec<&str> = component_help.lines().collect();
        let usage = lines.iter().find_map(|l| l.strip_prefix("Usage: "));
        let rest = usage
            .and_then(|u| {
                let words = u.split_whitespace().collect::<Vec<_>>();
                let skip = words
                    .iter()
                    .position(|w| sub.last().is_some_and(|s| s == w))?;
                Some(words[skip + 1..].join(" "))
            })
            .unwrap_or_else(|| "[options]".into());
        let described = lines
            .iter()
            .skip_while(|l| !l.starts_with("Usage: "))
            .skip(1)
            .find(|l| !l.trim().is_empty() && !l.trim_end().ends_with(':'))
            .map(|l| l.trim())
            .unwrap_or(verb.summary);
        format!("{lu} {rest}\n\n  {described}\n")
    };
    // Keep the component's own sections (options, subcommands, notes) from its first
    // "Options:" or "Commands:" line on; the usage and description above it are replaced.
    let lines: Vec<&str> = component_help.lines().collect();
    let start = lines
        .iter()
        .position(|l| matches!(l.trim_end(), "Arguments:" | "Options:" | "Commands:"));
    if let Some(start) = start {
        let component = match verb.target {
            Target::Component { component, .. } => component,
            Target::Runtime(_) => "",
        };
        let own = component_program(component);
        out.push('\n');
        for line in &lines[start..] {
            let trimmed = line.trim_start();
            // The component's help-for-help and "Run '… --help'" lines name its own program.
            if trimmed.starts_with("-h, --help")
                || trimmed.starts_with("help [command]")
                || trimmed.starts_with("Run '")
            {
                continue;
            }
            let line = match line.trim_end() {
                "Arguments:" => "ARGUMENTS".to_string(),
                "Options:" => "OPTIONS".to_string(),
                "Commands:" => "COMMANDS".to_string(),
                other => rename(other, own, program, component),
            };
            out.push_str(&line);
            out.push('\n');
        }
    }
    // A section the filtering emptied (only `-h, --help` was in it) is left out.
    let mut kept: Vec<&str> = Vec::new();
    let lines: Vec<&str> = out.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        let header = matches!(*line, "ARGUMENTS" | "OPTIONS" | "COMMANDS");
        let next = lines.get(i + 1).copied().unwrap_or("");
        if header
            && (next.trim().is_empty() || matches!(next, "ARGUMENTS" | "OPTIONS" | "COMMANDS"))
        {
            if kept.last().is_some_and(|l| l.is_empty()) {
                kept.pop();
            }
            continue;
        }
        if line.is_empty() && kept.last().is_some_and(|l| l.is_empty()) {
            continue;
        }
        kept.push(line);
    }
    let mut out = kept.join("\n");
    while out.ends_with('\n') {
        out.pop();
    }
    out.push('\n');
    out.push_str(&format!(
        "\nRuns {} {} on the current folder's .luuna/{component}/ store. No runtime needed.\n",
        own_name(verb),
        match verb.target {
            Target::Component { head, tail, .. } => {
                let mut words = head.join(" ");
                if !tail.is_empty() {
                    words.push_str(" … ");
                    words.push_str(&tail.join(" "));
                }
                words
            }
            Target::Runtime(_) => String::new(),
        },
        component = match verb.target {
            // Intent keeps the store name it had before ADR 0080.
            Target::Component {
                component: "intent",
                ..
            } => "roots",
            Target::Component { component, .. } => component,
            Target::Runtime(_) => "",
        }
    ));
    out
}

fn own_name(verb: &Verb) -> &'static str {
    match verb.target {
        Target::Component {
            component: "missions",
            ..
        } => "Missions",
        Target::Component {
            component: "atlas", ..
        } => "Atlas",
        Target::Component {
            component: "intent",
            ..
        } => "Intent",
        Target::Component { .. } => "Beacon",
        Target::Runtime(_) => "the runtime",
    }
}

/// `luuna-atlas record` → `lu memory record`, for every command word the map gives a verb.
fn rename(line: &str, own: &str, program: &str, component: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    let needle = format!("{own} ");
    while let Some(at) = rest.find(&needle) {
        out.push_str(&rest[..at]);
        let after = &rest[at + needle.len()..];
        let word: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        let mapped = GROUPS.iter().find_map(|g| {
            g.verbs.iter().find_map(|v| match v.target {
                Target::Component {
                    component: c,
                    head,
                    tail: &[],
                } if c == component && head == [word.as_str()] => Some((g.word, v.word)),
                _ => None,
            })
        });
        match mapped {
            Some((group, verb)) => {
                out.push_str(&format!("{program} {group} {verb}"));
                rest = &after[word.len()..];
            }
            None => {
                out.push_str(&needle);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_word_is_used_twice() {
        let mut words = std::collections::HashSet::new();
        for g in GROUPS {
            for w in std::iter::once(g.word).chain(g.aliases.iter().copied()) {
                assert!(words.insert(w), "group word {w} is used twice");
            }
            let mut verbs = std::collections::HashSet::new();
            for v in g.verbs {
                assert!(
                    verbs.insert(v.word),
                    "{} {} is mapped twice",
                    g.word,
                    v.word
                );
            }
        }
    }

    #[test]
    fn every_runtime_target_is_a_catalog_command_and_mapped_once() {
        let mut seen = std::collections::HashSet::new();
        for g in GROUPS {
            for v in g.verbs {
                if let Target::Runtime(flat) = v.target {
                    assert!(
                        crate::commands::by_name(flat).is_some(),
                        "{flat} is not a command"
                    );
                    assert!(seen.insert(flat), "{flat} has two verbs");
                    assert!(v.summary.is_empty() && v.args.is_empty());
                } else {
                    assert!(
                        !v.summary.is_empty(),
                        "{} {} has no summary",
                        g.word,
                        v.word
                    );
                }
            }
        }
    }

    #[test]
    fn a_component_command_has_one_verb_and_overlaps_go_to_the_runtime() {
        let mut seen = std::collections::HashSet::new();
        for g in GROUPS {
            for v in g.verbs {
                if let Target::Component {
                    component,
                    head,
                    tail,
                } = v.target
                {
                    if tail.is_empty() {
                        assert!(
                            seen.insert((component, head[0])),
                            "{component} {} twice",
                            head[0]
                        );
                    }
                }
            }
        }
        // The component commands whose word a runtime verb owns have their own word (ADR 0078).
        for (group, word, command) in [
            ("tickets", "new-issue", "create"),
            ("prompts", "resolve", "render"),
            ("tickets", "import-beads", "migrate-from-beads"),
        ] {
            let verb = super::group(group).unwrap().verb(word).unwrap();
            assert!(
                matches!(verb.target, Target::Component { head, .. } if head == [command]),
                "{group} {word}"
            );
        }
        // The agent hooks setup installs are lu verbs (ADR 0078).
        for (group, word) in [
            ("tickets", "guard"),
            ("tickets", "prime"),
            ("memory", "hook"),
            ("memory", "prime"),
        ] {
            assert!(
                super::group(group).unwrap().verb(word).is_some(),
                "{group} {word}"
            );
        }
        // A filtered listing is its own job: the runtime keeps `list`, the store's filters
        // are `query`, as in `memory query` (ADR 0077).
        for group in ["tickets", "memory", "prompts"] {
            let verb = super::group(group).unwrap().verb("query").unwrap();
            assert!(matches!(verb.target, Target::Component { .. }));
            assert!(matches!(
                super::group(group).unwrap().verb("list").unwrap().target,
                Target::Runtime(_)
            ));
        }
    }

    /// ADR 0082: the runtime's close takes a Luuna ticket id and works from any folder; Missions
    /// `close` keeps its word and takes an issue id in the current folder's store (ADR 0078 put
    /// `lu tickets close <id>` into every Missions prime and onboarding text).
    #[test]
    fn closing_a_ticket_and_closing_an_issue_are_different_verbs() {
        let tickets = super::group("tickets").unwrap();
        for (word, flat) in [
            ("close-ticket", "close-ticket"),
            ("reopen-ticket", "reopen-ticket"),
            ("reconcile-all", "reconcile-tickets"),
        ] {
            assert_eq!(
                tickets.verb(word).unwrap().target,
                Target::Runtime(flat),
                "{word}"
            );
            let command = crate::commands::by_name(flat).unwrap();
            assert_eq!(
                command.args.first().map(|arg| arg.name.as_str()),
                Some(if word == "reconcile-all" {
                    "project"
                } else {
                    "ticket"
                })
            );
        }
        assert!(matches!(
            tickets.verb("close").unwrap().target,
            Target::Component { component: "missions", head, tail: &[] } if head == ["close"]
        ));
        assert!(tickets.verb("reopen").is_none());
        for name in ["close-ticket", "<ticket>", "<issue>", "reconcile-all"] {
            assert!(tickets.note.contains(name), "{name}");
        }
        assert!(crate::commands::by_name("close-ticket")
            .and_then(|command| command.detail.as_deref())
            .is_some_and(|detail| detail.contains("lu tickets close closes an <issue>")));
    }

    #[test]
    fn a_default_verb_is_one_of_its_groups_runtime_verbs() {
        for g in GROUPS {
            if let Some(word) = default_verb(g.word) {
                assert!(matches!(g.verb(word).unwrap().target, Target::Runtime(_)));
            }
        }
        assert_eq!(default_verb("explore"), Some("start"));
        assert_eq!(default_verb("tickets"), None);
    }

    #[test]
    fn component_calls_put_the_users_words_between_head_and_tail() {
        let argv = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        let (component, args, _, _) = component_call(&argv("tickets claim lu-12 --json")).unwrap();
        assert_eq!(component, "missions");
        assert_eq!(args, argv("update lu-12 --json --claim"));
        let (component, args, _, _) = component_call(&argv("memory recent")).unwrap();
        assert_eq!((component, args), ("atlas", argv("ready")));
        let (_, args, _, _) = component_call(&argv("ticket breakdown show lu-1")).unwrap();
        assert_eq!(args, argv("plan show lu-1"));
        // A `--` the user typed stays last, so the tail is still read as an option.
        let (_, args, _, _) = component_call(&argv("tickets claim -- lu-12")).unwrap();
        assert_eq!(args, argv("update --claim -- lu-12"));
        assert!(component_call(&argv("tickets list")).is_none());
        assert!(component_call(&argv("tickets")).is_none());
        assert!(component_call(&argv("missions ready")).is_none());
    }

    #[test]
    fn prime_is_a_local_word_and_nothing_else() {
        assert_eq!(local("prime").map(|l| l.1), Some(" [--budget <tokens>]"));
        assert!(local("tickets").is_none() && local("primes").is_none());
        for (word, _, summary) in LOCAL {
            assert!(group(word).is_none(), "{word} is also a group");
            assert!(!summary.is_empty());
        }
        let argv = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        assert!(component_call(&argv("prime")).is_none());
        assert!(component_call(&argv("prime --budget 5")).is_none());
    }

    #[test]
    fn component_pages_name_the_lu_verbs() {
        let group = group("memory").unwrap();
        let verb = group.verb("record").unwrap();
        let help = "record v0.11.0 — x\n\nUsage: record <command> [options]\n\nOptions:\n  --type <type>  record type\n  -h, --help  display help\n\nRun 'record <command> --help' for help.\n\nBatch:\n  luuna-atlas record cli --batch r.json\n  luuna-atlas upgrade\n";
        let page = component_page("lu", group, verb, &[], help);
        assert!(
            page.starts_with("lu memory record <domain> [content] [options]\n"),
            "{page}"
        );
        assert!(page.contains("OPTIONS\n  --type <type>"));
        assert!(page.contains("lu memory record cli --batch r.json"));
        assert!(
            page.contains("luuna-atlas upgrade"),
            "unmapped words keep their name"
        );
        assert!(!page.contains("--help") && !page.contains("Run '"));
        assert!(page.ends_with("on the current folder's .luuna/atlas/ store. No runtime needed.\n"));
    }
}
