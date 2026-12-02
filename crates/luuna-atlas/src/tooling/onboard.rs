use crate::{
    actions::record::{boolean, message, Action},
    assets,
    config::Config,
    json::Object,
    Result,
};
use std::{fs, path::Path};
/// The Luuna section, its markers, rule R86 and the hook recognisers, shared with Missions,
/// Beacon and the terminal client (ADR 0086).
#[path = "../../../luuna-missions/src/agent_onboarding.rs"]
#[allow(
    dead_code,
    reason = "the file is shared with Missions, Beacon and the terminal client (ADR 0086); Atlas uses part of it"
)]
pub(crate) mod section;
pub const MARKER_START: &str = "<!-- luuna-atlas:start -->";
pub const MARKER_END: &str = "<!-- luuna-atlas:end -->";
const PAIRS: [(&str, &str); 2] = [
    (MARKER_START, MARKER_END),
    ("<!-- mulch:start -->", "<!-- mulch:end -->"),
];
pub fn has_marker_section(content: &str) -> bool {
    PAIRS.iter().any(|(start, _)| content.contains(start))
}
pub fn replace_marker_section(content: &str, section: &str) -> (String, bool) {
    for (a, b) in PAIRS {
        if let (Some(start), Some(end)) = (content.find(a), content.find(b)) {
            return (
                format!(
                    "{}{section}{}",
                    &content[..start],
                    &content[end + b.len()..]
                ),
                true,
            );
        }
    }
    (content.into(), false)
}
pub(super) fn collapse(content: &str) -> String {
    let mut out = String::new();
    let mut n = 0;
    for c in content.chars() {
        if c == '\n' {
            n += 1;
            if n > 2 {
                continue;
            }
        } else {
            n = 0
        }
        out.push(c)
    }
    out
}
pub fn remove_marker_section(content: &str) -> String {
    let (next, found) = replace_marker_section(content, "");
    if found {
        format!("{}\n", collapse(&next).trim())
    } else {
        content.into()
    }
}
pub fn wrap_in_markers(snippet: &str) -> String {
    format!("{MARKER_START}\n{snippet}{MARKER_END}")
}
pub(super) fn footer(key: &str, cfg: &Config) -> String {
    assets::get(key).replace(
        assets::get("close_conditional_embedded"),
        &crate::prime::format::session_end_reminder("embedded", cfg),
    )
}
pub(super) fn inspect(path: &Path) -> String {
    super::text_bytes::encode(&fs::read(path).unwrap_or_default())
}
pub(super) fn read(path: &Path) -> Result<String> {
    match fs::read(path) {
        Ok(b) => Ok(super::text_bytes::encode(&b)),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) || path.is_dir() =>
        {
            Ok(String::new())
        }
        Err(e) => Err(message(format!(
            "Refusing to replace unreadable file {}: {e}",
            path.display()
        ))),
    }
}
pub(super) fn write(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| crate::AtlasError::PathOp {
            op: "mkdir",
            path: parent.to_path_buf(),
            source: e,
        })?;
    }
    crate::commands::write_file(path, &super::text_bytes::decode(content))
}
const HEADER: &str = "## Project Expertise (Atlas)";
const TAIL:&str="lu memory validate && git add .luuna/atlas/ && git commit -m \"luuna-atlas: record learnings\"";
const LEGACY_TAIL:&str="luuna-atlas validate && git add .luuna/atlas/ && git commit -m \"luuna-atlas: record learnings\"";
pub(super) fn legacy(content: &str, section: &str) -> Result<String> {
    let Some(start) = content.find(HEADER) else {
        return Ok(content.into());
    };
    // Sections written before ADR 0078 end with the same command under its old name.
    let found = [TAIL, LEGACY_TAIL]
        .iter()
        .filter_map(|t| content[start..].find(t).map(|at| (at, t.len())))
        .min();
    let Some((tail, length)) = found else {
        return Err(message("Refusing to replace unbounded legacy onboarding section: closing command/fence missing; unrelated instructions could be lost."));
    };
    let tail_end = start + tail + length;
    let fence = String::from_utf8(vec![96; 3]).unwrap();
    let Some(end) = content[tail_end..].find(&fence) else {
        return Err(message("Refusing to replace unbounded legacy onboarding section: closing fence missing; unrelated instructions could be lost."));
    };
    let mut end = tail_end + end + 3;
    while content.as_bytes().get(end) == Some(&b'\n') {
        end += 1;
    }
    Ok(format!("{}{section}{}", &content[..start], &content[end..]))
}
/// A target's bytes for Apply: `read`, except that a folder is refused too, so nothing is written
/// before a write that would fail.
fn read_target(path: &Path) -> Result<Vec<u8>> {
    if path.is_dir() {
        let cause = fs::read(path)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        return Err(message(format!(
            "Refusing to replace unreadable file {}: {cause}",
            path.display()
        )));
    }
    Ok(super::text_bytes::decode(&read(path)?))
}
/// Whether the unmarked section `lu memory onboard` wrote before markers sits outside every block.
fn has_legacy(bytes: &[u8]) -> bool {
    section::outside(bytes)
        .iter()
        .any(|piece| piece.windows(HEADER.len()).any(|w| w == HEADER.as_bytes()))
}
/// One target after onboarding, and the word for what happened to it.
fn onboarded(bytes: &[u8]) -> Result<(Vec<u8>, &'static str)> {
    let decode = |text: String| super::text_bytes::decode(&text);
    let encode = super::text_bytes::encode;
    if !has_legacy(bytes) {
        let (next, action) = section::apply(bytes);
        return Ok((
            next,
            match action {
                section::Action::Created => "created",
                section::Action::Appended => "appended",
                section::Action::Updated => "updated",
                section::Action::Unchanged => "up_to_date",
            },
        ));
    }
    let next = if section::has_block(bytes) {
        decode(legacy(&encode(&section::apply(bytes).0), "")?)
    } else {
        decode(legacy(&encode(bytes), section::SECTION)?)
    };
    Ok((next, "migrated"))
}
/// A target's word for `--check`.
fn checked(bytes: &[u8]) -> &'static str {
    match (section::status(bytes), has_legacy(bytes)) {
        (section::Status::Missing, true) => "legacy",
        (section::Status::Missing, false) => "not_installed",
        (section::Status::Current, false) => "up_to_date",
        _ => "outdated",
    }
}
pub(crate) fn run(a: &mut Action<'_>, flags: &[(String, String)]) -> Result<()> {
    if boolean(flags, "stdout") {
        a.output.stdout += section::SECTION;
        return Ok(());
    }
    let check = boolean(flags, "check");
    let root = a.ctx.cwd.clone();
    let targets = section::targets(&root, &|p: &Path| p.exists(), &|p: &Path| fs::read(p));
    let name = targets.write[0];
    let names = targets.write.join(" and ");
    let mut changed = Vec::new();
    let action = if check {
        let mut words = Vec::new();
        for target in &targets.write {
            // An unreadable target reads as empty, as before ADR 0086.
            words.push(checked(
                &fs::read(section::join(&root, target)).unwrap_or_default(),
            ));
        }
        let clean = targets.clean.iter().any(|target| {
            section::has_block(&fs::read(section::join(&root, target)).unwrap_or_default())
        });
        if clean {
            "outdated"
        } else if words.iter().all(|w| *w == "up_to_date") {
            "up_to_date"
        } else if words.iter().all(|w| *w == "not_installed") {
            "not_installed"
        } else if words
            .iter()
            .all(|w| *w == "not_installed" || *w == "legacy")
        {
            "legacy"
        } else {
            "outdated"
        }
    } else {
        // Every target is read and onboarded before anything is written.
        let mut writes = Vec::new();
        let mut first = "up_to_date";
        for (index, target) in targets.write.iter().enumerate() {
            let path = section::join(&root, target);
            let (next, action) = onboarded(&read_target(&path)?)?;
            if index == 0 {
                first = action;
            }
            if action != "up_to_date" {
                writes.push((path, next, *target, action));
            }
        }
        for target in &targets.clean {
            let path = section::join(&root, target);
            let old = read_target(&path)?;
            let next = section::strip(&old);
            if next != old {
                writes.push((path, next, *target, "cleaned"));
            }
        }
        for (path, next, target, action) in writes {
            write(&path, &super::text_bytes::encode(&next))?;
            changed.push((target, action));
        }
        if first == "up_to_date" && !changed.is_empty() {
            "updated"
        } else {
            first
        }
    };
    if a.ctx.globals.json {
        let mut o = Object::new();
        o.insert("file", name);
        o.insert("action", action);
        a.json("onboard", o)
    } else if check {
        let text = match action {
            "not_installed" => format!("Luuna section is not installed in {names}."),
            "up_to_date" => format!("Luuna section in {names} is up to date."),
            "legacy" => format!("Atlas section in {names} uses legacy format (no markers). Run `lu memory onboard` to migrate."),
            _ => format!("Luuna section in {names} is outdated. Run `lu memory onboard` to update."),
        };
        let color = if action == "up_to_date" {
            "green"
        } else {
            "yellow"
        };
        a.human(a.styled(color, &text));
    } else if changed.is_empty() {
        let text = format!("Luuna section in {names} is already up to date. No changes made.");
        a.human(a.styled("yellow", &text));
    } else {
        for (target, action) in changed {
            let text = match action {
                "created" => format!("Luuna section written to {target}."),
                "appended" => format!("Luuna section appended to {target}."),
                "migrated" => format!("Luuna section migrated to marker format in {target}."),
                "cleaned" => format!("Old sections removed from {target}."),
                _ => format!("Luuna section updated in {target}."),
            };
            a.human(a.styled("green", &text));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        options::{Env, GlobalOptions},
        tooling::{run_in_store, Context},
    };

    fn run(dir: &Path, args: &[&str]) -> String {
        let args: Vec<String> = args.iter().map(|a| (*a).to_string()).collect();
        let ctx = Context {
            root: dir.to_path_buf(),
            cwd: dir.to_path_buf(),
            env: Env::fixed(Vec::<(String, String)>::new(), args.clone(), false),
            globals: GlobalOptions::default(),
        };
        let out = run_in_store(&ctx, &args, b"");
        assert_eq!(out.exit_code, 0, "{}", out.stderr);
        out.stdout
    }

    fn block() -> &'static str {
        &section::SECTION[..section::SECTION.len() - 1]
    }

    #[test]
    fn the_section_carries_the_atlas_version_and_no_archived_link() {
        assert!(section::SECTION.contains("Atlas (`lu memory`) v0.11.0 for"));
        assert!(!section::SECTION.contains("github.com/luuna-ai/luuna-"));
        assert!(!section::SECTION.contains(HEADER));
    }

    #[test]
    fn an_earlier_section_is_replaced_in_place_and_a_rerun_is_a_no_op() {
        let dir = tempfile::tempdir().unwrap();
        crate::commands::init(dir.path()).unwrap();
        let file = dir.path().join("AGENTS.md");
        let old = r####"<!-- luuna-atlas:start -->
## Project Expertise (Atlas)
<!-- atlas-onboard:v0.11.0-lu -->

This project uses [Atlas](https://github.com/luuna-ai/luuna-atlas) for structured expertise management.

**At the start of every session**, run:
```bash
lu memory prime
```

Prints a budget-capped index of project expertise: one line per record (id, type, summary,
anchors), failures first. Run `lu memory show <id>` for a full record and `lu memory prime --files src/foo.ts`
before editing a file to load only records relevant to that path.

**Record only what a future agent would get wrong without it.** Prefer `failure` records
(symptom -> root cause -> preventive check); anchor conventions and patterns with `--files` or
`--dir-anchor`. `lu memory record` blocks exact duplicates and flags near-duplicates of existing
records (suggesting `--supersedes <id>`; `--force` records anyway):
```bash
lu memory record <domain> --type <convention|pattern|failure|decision|reference|guide> --description "..."
```

Evidence auto-populates from git (current commit + changed files). Link explicitly with
`--evidence-missions <id>` / `--evidence-gh <id>` / `--evidence-linear <id>` / `--evidence-bead <id>`,
`--evidence-commit <sha>`, or `--relates-to <mx-id>`. Upserts of named records merge outcomes
instead of replacing them; validation failures print a copy-paste retry hint with missing fields
pre-filled.

Run `lu memory status` for domain health, `lu memory doctor` to check record integrity (add `--fix` to strip
broken file anchors), `lu memory --help` for the full command list. Write commands use file locking and
atomic writes, so multiple agents can record concurrently. Expertise survives `git worktree`
cleanup — `.luuna/atlas/` resolves to the main repo.

`lu memory prune` soft-archives stale records to `.luuna/atlas/archive/` instead of deleting them; pass
`--hard` for true deletion. Restore an archived record with `lu memory restore <id>`. Do not read
`.luuna/atlas/archive/` directly — those records are stale by definition. If you need historical
context, run `lu memory search --archived <query>`.

### Before You Finish

Record only what a future agent would get wrong without it. Prefer a `failure` record
(symptom -> root cause -> preventive check). Do not restate code, CLAUDE.md, or existing
records; if an existing record helped, confirm it instead:

```bash
lu memory learn                                                                    # see what files changed
lu memory record <domain> --type <convention|pattern|failure|decision|reference|guide> --description "..."
lu memory outcome <domain> <id> --status success                                   # confirm a record that helped
lu memory sync                                                                     # validate, stage, commit
```

Skip if nothing qualifies. Filler records are noise every future session pays to read.
<!-- luuna-atlas:end -->"####;
        fs::write(&file, format!("# Keep\n\n{old}\n\n# After\n")).unwrap();
        let first = run(dir.path(), &["onboard", "--json"]);
        assert!(first.contains("\"action\": \"updated\""), "{first}");
        let once = fs::read_to_string(&file).unwrap();
        assert_eq!(once, format!("# Keep\n\n{}\n\n# After\n", block()));
        assert_eq!(once.matches(MARKER_START).count(), 0);
        assert_eq!(once.matches(section::START).count(), 1);
        let second = run(dir.path(), &["onboard", "--json"]);
        assert!(second.contains("\"action\": \"up_to_date\""), "{second}");
        assert_eq!(fs::read_to_string(&file).unwrap(), once);
        let check = run(dir.path(), &["onboard", "--check", "--json"]);
        assert!(check.contains("\"action\": \"up_to_date\""), "{check}");
    }

    /// One string field of a `--json` result.
    fn field(text: &str, key: &str) -> String {
        match &crate::json::parse(text).unwrap() {
            crate::json::Value::Object(o) => match o.get(key) {
                Some(crate::json::Value::String(s)) => s.clone(),
                other => panic!("{key}: {other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }
    fn action(dir: &Path, args: &[&str]) -> String {
        field(&run(dir, args), "action")
    }

    const LEGACY: &str = "## Project Expertise (Atlas)\nlegacy\n```bash\nlu memory validate && git add .luuna/atlas/ && git commit -m \"luuna-atlas: record learnings\"\n```\n\n";

    #[test]
    fn legacy_section_is_migrated_beside_other_sections() {
        let dir = tempfile::tempdir().unwrap();
        crate::commands::init(dir.path()).unwrap();
        let file = dir.path().join("CLAUDE.md");
        // Without a block, the legacy section becomes the Luuna section where it was.
        fs::write(&file, format!("# Before\n{LEGACY}# After\n")).unwrap();
        assert_eq!(action(dir.path(), &["onboard", "--json"]), "migrated");
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            format!("# Before\n{}# After\n", section::SECTION)
        );
        assert_eq!(action(dir.path(), &["onboard", "--json"]), "up_to_date");
        // Beside an old block, the block takes the section and the legacy section goes.
        let missions = "<!-- missions:start -->\nold\n<!-- missions:end -->";
        fs::write(&file, format!("# Before\n{LEGACY}{missions}\n\n# After\n")).unwrap();
        assert_eq!(action(dir.path(), &["onboard", "--json"]), "migrated");
        let once = fs::read_to_string(&file).unwrap();
        assert_eq!(once, format!("# Before\n{}\n\n# After\n", block()));
        assert_eq!(action(dir.path(), &["onboard", "--json"]), "up_to_date");
        assert_eq!(fs::read_to_string(&file).unwrap(), once);
    }

    #[test]
    fn check_statuses() {
        let dir = tempfile::tempdir().unwrap();
        crate::commands::init(dir.path()).unwrap();
        let file = dir.path().join("CLAUDE.md");
        let check = || action(dir.path(), &["onboard", "--check", "--json"]);
        assert_eq!(check(), "not_installed");
        for (content, word) in [
            ("# Notes\n".to_string(), "not_installed"),
            (format!("# Notes\n{LEGACY}"), "legacy"),
            (
                "<!-- luuna-atlas:start -->\nold\n<!-- luuna-atlas:end -->\n".to_string(),
                "outdated",
            ),
            (format!("{LEGACY}{}", section::SECTION), "outdated"),
            (format!("# Notes\n\n{}", section::SECTION), "up_to_date"),
        ] {
            fs::write(&file, &content).unwrap();
            assert_eq!(check(), word, "{content}");
        }
        assert!(run(dir.path(), &["onboard", "--check"]).contains("is up to date"));
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            format!("# Notes\n\n{}", section::SECTION)
        );
    }

    #[test]
    fn the_section_ignores_session_close_config() {
        let dir = tempfile::tempdir().unwrap();
        crate::commands::init(dir.path()).unwrap();
        let config = dir.path().join(".luuna/atlas/config.yaml");
        let mut yaml = fs::read_to_string(&config).unwrap();
        yaml.push_str("prime:\n  session_close:\n    custom: Close with the custom ritual.\n");
        fs::write(&config, yaml).unwrap();
        let printed = run(dir.path(), &["onboard", "--stdout"]);
        assert_eq!(printed, section::SECTION);
        assert!(!printed.contains("Close with the custom ritual."));
        run(dir.path(), &["onboard"]);
        assert_eq!(
            fs::read_to_string(dir.path().join("CLAUDE.md")).unwrap(),
            section::SECTION
        );
    }

    #[test]
    fn check_reads_an_unreadable_target_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        crate::commands::init(dir.path()).unwrap();
        let folder = dir.path().join("CLAUDE.md");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("inner.md"), b"inner").unwrap();
        let out = run(dir.path(), &["onboard", "--check", "--json"]);
        assert_eq!(field(&out, "action"), "not_installed");
        assert_eq!(field(&out, "file"), "CLAUDE.md");
        assert!(folder.is_dir());
        assert_eq!(fs::read(folder.join("inner.md")).unwrap(), b"inner");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    }
}
