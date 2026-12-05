//! `lu links` and `lu boards` end to end on fixture folders: every shape is read, every write
//! changes only its card's lines, and a stale card is refused.
use luuna_boards::cli::{run, Output};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

const BOARD: &str = "---\nkanban-plugin: board\n---\n\n## Todo\n\n- [ ] Write the plan #work @{2026-12-24}\n  with notes under it\n- [ ] Second card\n\n## Doing\n\n- [ ] Third card\n\n## Done\n\n\n\n\n%% kanban:settings\n```\n{\"kanban-plugin\":\"board\"}\n```\n%%\n";

struct Fixture {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    env: BTreeMap<String, String>,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let notes = root.join("notes");
        fs::create_dir_all(notes.join("boards")).unwrap();
        fs::create_dir_all(notes.join("projects")).unwrap();
        fs::create_dir_all(notes.join(".obsidian")).unwrap();
        fs::write(notes.join("boards").join("work.md"), BOARD).unwrap();
        fs::write(
            notes.join("daily.md"),
            "# Today\n\n- [ ] Call the bank\n- [x] Gym\n\n```\n- [ ] not a task\n```\n",
        )
        .unwrap();
        fs::write(notes.join(".obsidian").join("hidden.md"), "- [ ] hidden\n").unwrap();
        fs::write(
            notes.join("projects").join("luuna.md"),
            "---\nstatus: doing\ntags: [rust, cli]\n---\n\n# Luuna\n",
        )
        .unwrap();
        fs::write(
            notes.join("projects").join("garden.md"),
            "---\nstatus: idea\n---\nPlant things\n",
        )
        .unwrap();
        let mut env = BTreeMap::new();
        env.insert(
            "LUUNA_LINKS_FILE".into(),
            root.join("cfg")
                .join("links.toml")
                .to_string_lossy()
                .into_owned(),
        );
        env.insert("PATH".into(), std::env::var("PATH").unwrap_or_default());
        Fixture {
            _dir: dir,
            root,
            env,
        }
    }

    fn lu(&self, group: &str, args: &[&str]) -> Output {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        run(group, &args, &self.root, &self.env)
    }

    fn json(&self, group: &str, args: &[&str]) -> Value {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.lu(group, &all);
        assert_eq!(
            out.code, 0,
            "lu {group} {args:?}: {}{}",
            out.stdout, out.stderr
        );
        serde_json::from_str(&out.stdout).unwrap()
    }

    fn board(&self, id: &str) -> Value {
        self.json("boards", &["show", id])["board"].clone()
    }

    fn card(&self, board: &str, column: &str, title: &str) -> String {
        let b = self.board(board);
        let col = b["columns"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == column)
            .unwrap_or_else(|| panic!("{column} in {b}"));
        col["cards"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["title"].as_str().unwrap().starts_with(title))
            .unwrap_or_else(|| panic!("{title} in {col}"))["id"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn a_notes_folder_shows_its_board_files_card_folders_and_tasks() {
    let f = Fixture::new();
    let added = f.json("links", &["add", "notes", "--cards", "projects"]);
    assert_eq!(added["name"], "notes");
    let boards = f.json("boards", &["list"]);
    let ids: Vec<&str> = boards["boards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["notes/boards/work.md", "notes/projects", "notes:tasks"]
    );

    let work = f.board("work");
    let cols: Vec<&str> = work["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(cols, ["Todo", "Doing", "Done"]);
    let first = &work["columns"][0]["cards"][0];
    assert_eq!(first["tags"][0], "work");
    assert_eq!(first["due"], "2026-12-24");
    assert_eq!(first["body"], "with notes under it");

    let projects = f.board("projects");
    let cols: Vec<&str> = projects["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(cols, ["doing", "idea"]);
    assert_eq!(projects["columns"][0]["cards"][0]["title"], "Luuna");
    assert_eq!(
        projects["columns"][0]["cards"][0]["tags"],
        serde_json::json!(["rust", "cli"])
    );
    assert_eq!(projects["columns"][1]["cards"][0]["title"], "garden");

    let tasks = f.board("notes:tasks");
    assert_eq!(
        tasks["columns"][0]["cards"].as_array().unwrap().len(),
        1,
        "{tasks}"
    );
    assert_eq!(tasks["columns"][0]["cards"][0]["title"], "Call the bank");
    assert_eq!(tasks["columns"][1]["cards"][0]["title"], "Gym");

    let found = f.json("boards", &["find", "card"]);
    assert_eq!(found["cards"].as_array().unwrap().len(), 2);
}

#[test]
fn moving_a_card_there_and_back_gives_back_the_same_bytes() {
    let f = Fixture::new();
    f.json("links", &["add", "notes"]);
    let path = f.root.join("notes/boards/work.md");
    let card = f.card("work", "Todo", "Write the plan");
    let moved = f.json("boards", &["move", &card, "Done"])["card"]
        .as_str()
        .unwrap()
        .to_string();
    let text = read(&path);
    let done_at = text.find("## Done").unwrap();
    assert!(
        text[done_at..]
            .contains("- [ ] Write the plan #work @{2026-12-24}\n  with notes under it\n"),
        "{text}"
    );
    assert!(!text[..done_at].contains("Write the plan"));
    assert!(text.ends_with("%% kanban:settings\n```\n{\"kanban-plugin\":\"board\"}\n```\n%%\n"));
    assert_eq!(f.card("work", "Done", "Write the plan"), moved);
    // Moved back to the top of an existing column, it lands after its last card.
    f.json("boards", &["move", &moved, "todo"]);
    let back = read(&path);
    assert!(
        back.contains("- [ ] Second card\n- [ ] Write the plan #work"),
        "{back}"
    );
}

#[test]
fn a_stale_card_is_refused_and_edits_touch_only_their_card() {
    let f = Fixture::new();
    f.json("links", &["add", "notes"]);
    let path = f.root.join("notes/boards/work.md");
    let card = f.card("work", "Todo", "Second card");
    // Someone edits that card in their editor.
    fs::write(
        &path,
        read(&path).replace("Second card", "Second card, edited"),
    )
    .unwrap();
    let out = f.lu("boards", &["done", &card]);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("changed since"), "{}", out.stderr);
    // An unrelated line moving does not make a card stale.
    let third = f.card("work", "Doing", "Third card");
    fs::write(
        &path,
        read(&path).replacen("## Todo\n", "## Todo\n\nA note above the cards.\n", 1),
    )
    .unwrap();
    let before = read(&path);
    f.json("boards", &["done", &third]);
    let after = read(&path);
    assert_eq!(
        after,
        before.replace("- [ ] Third card", "- [x] Third card")
    );
    let renamed = f.json(
        "boards",
        &[
            "rename",
            &f.card("work", "Doing", "Third card"),
            "Third,",
            "renamed",
        ],
    );
    assert!(read(&path).contains("- [x] Third, renamed\n"));
    assert!(renamed["card"]
        .as_str()
        .unwrap()
        .starts_with("notes/boards/work.md#L"));
    f.json("boards", &["add", "work", "Done", "Brand new"]);
    f.lu("boards", &["column-add", "work", "Later"]);
    f.lu("boards", &["column-rename", "work", "Later", "Someday"]);
    let text = read(&path);
    assert!(text.contains("## Done\n\n- [ ] Brand new\n"), "{text}");
    assert!(text.contains("- [ ] Brand new\n\n## Someday\n\n"), "{text}");
    assert!(text.ends_with("%%\n"));
    assert_eq!(f.board("work")["columns"].as_array().unwrap().len(), 4);
}

#[test]
fn tasks_and_card_notes_are_written_in_place() {
    let f = Fixture::new();
    f.json("links", &["add", "notes", "--cards", "projects"]);
    let daily = f.root.join("notes/daily.md");
    let call = f.card("notes:tasks", "Open", "Call the bank");
    f.json("boards", &["move", &call, "Done"]);
    assert_eq!(
        read(&daily),
        "# Today\n\n- [x] Call the bank\n- [x] Gym\n\n```\n- [ ] not a task\n```\n"
    );
    let added = f.json("boards", &["add", "notes:tasks", "Open", "Buy milk"]);
    assert!(added["card"]
        .as_str()
        .unwrap()
        .starts_with("notes:tasks#inbox.md:L1-"));
    assert_eq!(read(&f.root.join("notes/inbox.md")), "- [ ] Buy milk\n");

    let garden = f.card("projects", "idea", "garden");
    f.json("boards", &["move", &garden, "In progress"]);
    assert_eq!(
        read(&f.root.join("notes/projects/garden.md")),
        "---\nstatus: In progress\n---\nPlant things\n"
    );
    f.json("boards", &["rename", &garden, "Garden: spring"]);
    assert_eq!(
        read(&f.root.join("notes/projects/garden.md")),
        "---\nstatus: In progress\ntitle: \"Garden: spring\"\n---\nPlant things\n"
    );
    let new = f.json("boards", &["add", "projects", "idea", "Learn Zig!"]);
    assert_eq!(new["card"], "notes/projects#learn-zig.md");
    assert_eq!(
        read(&f.root.join("notes/projects/learn-zig.md")),
        "---\nstatus: idea\n---\n\n# Learn Zig!\n"
    );
    let out = f.lu("boards", &["done", "notes/projects#learn-zig.md"]);
    assert_eq!(out.code, 1, "no done column yet");
    let out = f.lu("boards", &["move", "notes/projects#../daily.md", "x"]);
    assert_eq!(out.code, 1);
}

#[test]
fn a_projects_tickets_are_a_board_changed_through_missions() {
    let f = Fixture::new();
    let project = f.root.join("app");
    fs::create_dir_all(&project).unwrap();
    let init = luuna_missions::command::run(
        &luuna_missions::command::Invocation::new(&project, ["init"]).with_env(f.env.clone()),
    )
    .unwrap();
    assert_eq!(
        init.exit_code,
        0,
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    // Inside the project, its tickets show without a link.
    let out = run(
        "boards",
        &["list".into(), "--json".into()],
        &project,
        &f.env,
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    let list: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(list["boards"][0]["id"], "app:tickets");
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let added = run(
        "boards",
        &args(&[
            "add",
            "app:tickets",
            "In progress",
            "Fix",
            "login",
            "--json",
        ]),
        &project,
        &f.env,
    );
    assert_eq!(added.code, 0, "{}", added.stderr);
    let card: Value = serde_json::from_str(&added.stdout).unwrap();
    let card = card["card"].as_str().unwrap().to_string();
    let shown = run(
        "boards",
        &args(&["show", "tickets", "--json"]),
        &project,
        &f.env,
    );
    let shown: Value = serde_json::from_str(&shown.stdout).unwrap();
    assert_eq!(
        shown["board"]["columns"][1]["cards"][0]["title"],
        "Fix login"
    );
    assert_eq!(shown["board"]["columns"][1]["cards"][0]["id"], card);
    let done = run("boards", &args(&["done", &card]), &project, &f.env);
    assert_eq!(done.code, 0, "{}", done.stderr);
    let shown = run(
        "boards",
        &args(&["show", "app:tickets", "--json"]),
        &project,
        &f.env,
    );
    let shown: Value = serde_json::from_str(&shown.stdout).unwrap();
    assert_eq!(
        shown["board"]["columns"][2]["cards"][0]["title"],
        "Fix login"
    );
    assert!(shown["board"]["columns"][2]["cards"][0]["done"]
        .as_bool()
        .unwrap());
}

#[test]
fn links_are_listed_and_removed_without_touching_files() {
    let f = Fixture::new();
    f.json("links", &["add", "notes", "--name", "brain"]);
    let list = f.json("links", &["list"]);
    assert_eq!(list["links"][0]["name"], "brain");
    assert_eq!(f.lu("links", &["add", "notes/boards"]).code, 1, "overlaps");
    f.json("links", &["remove", "brain"]);
    assert!(f.root.join("notes/boards/work.md").exists());
    assert!(f.json("links", &["list"])["links"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(f
        .lu("boards", &["--help"])
        .stdout
        .contains("lu boards move"));
}
