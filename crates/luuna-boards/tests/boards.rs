//! `lu boards` and `lu links` end to end on a fixture project and notes vault: the board file
//! follows the tickets, edits to it become ticket changes, and the vault gets a link to it.
use luuna_boards::cli::{run, Output};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    project: PathBuf,
    env: BTreeMap<String, String>,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let project = root.join("app");
        fs::create_dir_all(project.join("src")).unwrap();
        fs::create_dir_all(root.join("notes")).unwrap();
        let mut env = BTreeMap::new();
        env.insert(
            "LUUNA_LINKS_FILE".into(),
            root.join("cfg/links.toml").to_string_lossy().into_owned(),
        );
        env.insert("PATH".into(), std::env::var("PATH").unwrap_or_default());
        let init = luuna_missions::command::run(
            &luuna_missions::command::Invocation::new(&project, ["init"]).with_env(env.clone()),
        )
        .unwrap();
        assert_eq!(
            init.exit_code,
            0,
            "{}",
            String::from_utf8_lossy(&init.stderr)
        );
        Fixture {
            _dir: dir,
            root,
            project,
            env,
        }
    }

    fn lu(&self, group: &str, args: &[&str]) -> Output {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        run(group, &args, &self.project.join("src"), &self.env)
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

    fn column(&self, name: &str) -> Vec<(String, String)> {
        let board = self.json("boards", &["show"]);
        board["board"]["columns"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap()["cards"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["id"].as_str().unwrap().to_string(),
                    c["title"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    fn board_file(&self) -> PathBuf {
        self.project.join(".luuna/board/board.md")
    }

    fn add(&self, column: &str, title: &str) -> String {
        self.json("boards", &["add", column, title])["card"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn the_board_shows_tickets_and_its_verbs_change_them() {
    let f = Fixture::new();
    let a = f.json("boards", &["add", "Open", "Write", "the", "plan"])["card"]
        .as_str()
        .unwrap()
        .to_string();
    let b = f.add("in progress", "Fix login");
    assert_eq!(f.column("Open"), [(a.clone(), "Write the plan".into())]);
    assert_eq!(f.column("In progress"), [(b.clone(), "Fix login".into())]);
    f.json("boards", &["move", &a, "In progress"]);
    f.json("boards", &["done", &b]);
    f.json("boards", &["rename", &a, "Write the whole plan"]);
    assert_eq!(
        f.column("In progress"),
        [(a.clone(), "Write the whole plan".into())]
    );
    assert_eq!(f.column("Closed"), [(b.clone(), "Fix login".into())]);
    f.json("boards", &["reopen", &b]);
    assert_eq!(f.column("Open"), [(b, "Fix login".into())]);
    assert_eq!(f.lu("boards", &["move", &a, "Someday"]).code, 1);
    assert_eq!(f.lu("boards", &["move", "nope-0000", "Open"]).code, 1);
    // These verbs alone make no board file.
    assert!(!f.board_file().exists());
}

#[test]
fn editing_the_board_file_changes_the_tickets() {
    let f = Fixture::new();
    let a = f.add("Open", "Write the plan");
    let b = f.add("Open", "Fix login");
    let c = f.add("Open", "Old idea");
    assert_eq!(f.json("boards", &["sync"])["written"], true);
    let file = f.board_file();
    let text = read(&file);
    assert!(
        text.starts_with("---\nluuna: board\nproject: app\nrendered: 1\n---\n"),
        "{text}"
    );
    assert!(
        text.contains(&format!("- [ ] Write the plan <!-- lu:{a} -->\n")),
        "{text}"
    );
    assert_eq!(
        read(&f.project.join(".luuna/board/.gitignore"))
            .lines()
            .last(),
        Some("*")
    );

    // Move a card under In progress, tick and retitle another, delete one and add one.
    let edited = text
        .replace(&format!("- [ ] Write the plan <!-- lu:{a} -->\n"), "")
        .replace(
            "## In progress\n",
            &format!("## In progress\n\n- [ ] Write the plan <!-- lu:{a} -->\n"),
        )
        .replace(
            &format!("- [ ] Fix login <!-- lu:{b} -->"),
            &format!("- [x] Fix login now <!-- lu:{b} -->\n- [ ] Brand new card"),
        )
        .replace(&format!("- [ ] Old idea <!-- lu:{c} -->\n"), "");
    fs::write(&file, &edited).unwrap();
    let synced = f.json("boards", &["sync"]);
    let changes = synced["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 4, "{changes:?}");
    assert_eq!(
        f.column("In progress"),
        [(a.clone(), "Write the plan".into())]
    );
    assert_eq!(f.column("Closed"), [(b.clone(), "Fix login now".into())]);
    let open = f.column("Open");
    assert_eq!(open.len(), 2, "{open:?}");
    assert!(
        open.iter().any(|(id, t)| id == &c && t == "Old idea"),
        "a deleted line changes nothing"
    );
    assert!(open.iter().any(|(_, t)| t == "Brand new card"));
    // The board was written again from the tickets: the new card has its marker.
    let text = read(&file);
    assert!(
        text.contains(&format!("- [x] Fix login now <!-- lu:{b} -->")),
        "{text}"
    );
    assert!(
        text.contains(&format!("- [ ] Old idea <!-- lu:{c} -->")),
        "{text}"
    );
    assert!(!text.contains("- [ ] Brand new card\n"), "{text}");
    // Unticking a closed card reopens it.
    fs::write(
        &file,
        text.replace(
            &format!("- [x] Fix login now <!-- lu:{b} -->"),
            &format!("- [ ] Fix login now <!-- lu:{b} -->"),
        ),
    )
    .unwrap();
    f.json("boards", &["sync"]);
    assert!(f.column("Open").iter().any(|(id, _)| id == &b));
}

#[test]
fn an_old_board_never_undoes_a_newer_ticket_change() {
    let f = Fixture::new();
    let a = f.add("Open", "Write the plan");
    f.json("boards", &["sync"]);
    let stale = read(&f.board_file());
    // An agent closes the ticket through Missions; the board file still says Open.
    let out = luuna_missions::command::run(
        &luuna_missions::command::Invocation::new(&f.project, ["close", a.as_str()])
            .with_env(f.env.clone()),
    )
    .unwrap();
    assert_eq!(out.exit_code, 0);
    let synced = f.json("boards", &["sync"]);
    assert!(synced["changes"].as_array().unwrap().is_empty(), "{synced}");
    assert_eq!(f.column("Closed")[0].0, a);
    assert!(read(&f.board_file()).contains(&format!("- [x] Write the plan <!-- lu:{a} -->")));
    // A board edited before it was read again still applies only what the person changed.
    fs::write(
        f.board_file(),
        stale.replace("Write the plan", "Write the plan today"),
    )
    .unwrap();
    f.json("boards", &["sync"]);
    assert_eq!(
        f.column("Closed"),
        [(a.clone(), "Write the plan today".into())]
    );
    // Moving it back to Open on the latest copy reopens it, though Open was shown before.
    let latest = read(&f.board_file());
    let moved = latest
        .replace(&format!("- [x] Write the plan today <!-- lu:{a} -->\n"), "")
        .replace(
            "## Open\n",
            &format!("## Open\n\n- [ ] Write the plan today <!-- lu:{a} -->\n"),
        );
    fs::write(f.board_file(), moved).unwrap();
    f.json("boards", &["sync"]);
    assert_eq!(f.column("Open"), [(a, "Write the plan today".into())]);
}

#[test]
fn an_expired_copy_is_kept_aside_and_not_applied() {
    let f = Fixture::new();
    let a = f.add("Open", "Write the plan");
    f.json("boards", &["sync"]);
    let stale = read(&f.board_file());
    // Seventeen later renders push render 1 out of the kept ones.
    for n in 0..17 {
        f.json("boards", &["rename", &a, &format!("Plan v{n}")]);
    }
    let moved = stale
        .replace(&format!("- [ ] Write the plan <!-- lu:{a} -->\n"), "")
        .replace(
            "## In progress\n",
            &format!("## In progress\n\n- [ ] Write the plan <!-- lu:{a} -->\n"),
        );
    fs::write(f.board_file(), &moved).unwrap();
    let synced = f.json("boards", &["sync"]);
    assert!(synced["changes"].as_array().unwrap().is_empty(), "{synced}");
    assert_eq!(synced["warnings"].as_array().unwrap().len(), 1, "{synced}");
    assert_eq!(f.column("Open"), [(a, "Plan v16".into())]);
    assert_eq!(
        read(&f.project.join(".luuna/board/board.rejected-1.md")),
        moved
    );
}

#[test]
fn a_ticked_card_moved_honours_its_column_and_odd_lines_are_ignored() {
    let f = Fixture::new();
    let a = f.add("Closed", "Shipped");
    f.json("boards", &["sync"]);
    let text = read(&f.board_file());
    // Drag the ticked card to In progress without unticking it: it reopens there.
    let moved = text
        .replace(&format!("- [x] Shipped <!-- lu:{a} -->\n"), "")
        .replace(
            "## In progress\n",
            &format!("## In progress\n\n- [x] Shipped <!-- lu:{a} -->\n"),
        );
    fs::write(f.board_file(), moved).unwrap();
    f.json("boards", &["sync"]);
    assert_eq!(f.column("In progress"), [(a, "Shipped".into())]);
    // Checklist lines under a heading of my own make no tickets, and titles may start "--".
    let text = read(&f.board_file());
    fs::write(
        f.board_file(),
        format!("{text}\n## Notes\n\n- [ ] Buy milk\n")
            .replace("## Open\n", "## Open\n\n- [ ] --dry-run flag\n"),
    )
    .unwrap();
    f.json("boards", &["sync"]);
    let open = f.column("Open");
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].1, "--dry-run flag");
}

#[test]
fn a_linked_worktree_uses_the_main_checkout_s_tickets_and_board() {
    let f = Fixture::new();
    let git = |dir: &Path, args: &[&str]| {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    };
    git(&f.project, &["init", "-q"]);
    let a = f.add("Open", "Write the plan");
    git(
        &f.project,
        &[
            "worktree",
            "add",
            "-q",
            "--orphan",
            "-b",
            "linked",
            "../linked",
        ],
    );
    let linked = f.root.join("linked");
    // The worktree has its own (stale) copy of the store, as a checkout of .luuna would.
    luuna_missions::command::run(
        &luuna_missions::command::Invocation::new(&linked, ["init"]).with_env(f.env.clone()),
    )
    .unwrap();
    let out = run("boards", &["sync".into(), "--json".into()], &linked, &f.env);
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    let synced: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(
        Path::new(synced["file"].as_str().unwrap()),
        f.board_file().canonicalize().unwrap()
    );
    assert!(read(&f.board_file()).contains(&format!("lu:{a}")));
    let out = run("boards", &["done".into(), a.clone()], &linked, &f.env);
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    assert_eq!(f.column("Closed")[0].0, a);
}

#[test]
fn the_board_is_linked_into_the_notes_vault() {
    let f = Fixture::new();
    assert_eq!(f.lu("links", &["project"]).code, 1, "no vault yet");
    let vault = f.json("links", &["vault", "../../notes"]);
    assert_eq!(vault["dir"], "Projects");
    let linked = f.json("links", &["project"]);
    assert_eq!(linked["created"], true);
    let link = f.root.join("notes/Projects/app/board.md");
    assert!(fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(read(&link), read(&f.board_file()));
    assert_eq!(f.json("links", &["project"])["created"], false);
    let list = f.json("links", &["list"]);
    assert_eq!(list["projects"][0]["name"], "app");
    // Editing through the link and syncing changes the tickets; the link survives the rewrite.
    fs::write(
        &link,
        read(&link).replace("## Open\n", "## Open\n\n- [ ] From my notes\n"),
    )
    .unwrap();
    f.json("boards", &["sync"]);
    assert_eq!(f.column("Open")[0].1, "From my notes");
    assert!(fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(read(&link).contains("From my notes <!-- lu:"));
    // A file of the developer's at the link's place is never replaced.
    fs::create_dir_all(f.root.join("notes/Projects/mine")).unwrap();
    fs::write(f.root.join("notes/Projects/mine/board.md"), "my own").unwrap();
    assert_eq!(f.lu("links", &["project", "--name", "mine"]).code, 1);
    assert_eq!(read(&f.root.join("notes/Projects/mine/board.md")), "my own");
    f.json("links", &["project", "--remove"]);
    assert!(fs::symlink_metadata(&link).is_err());
    assert!(f.board_file().exists());
    assert!(f
        .lu("boards", &["--help"])
        .stdout
        .contains("lu boards sync"));
}
