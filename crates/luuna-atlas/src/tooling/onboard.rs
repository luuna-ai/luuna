use crate::{
    actions::record::{boolean, message, Action},
    assets,
    config::Config,
    json::Object,
    Result,
};
use std::{fs, path::Path};
pub const MARKER_START: &str = "<!-- luuna-atlas:start -->";
pub const MARKER_END: &str = "<!-- luuna-atlas:end -->";
pub(crate) const ONBOARD_VERSION: &str = "<!-- atlas-onboard:v0.11.0-lu2 -->";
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
pub(super) fn snippet(cfg: &Config) -> String {
    wrap_in_markers(&assets::get("onboard").replace(
        "__ATLAS_SESSION_CLOSE__",
        &crate::prime::format::session_end_reminder("embedded", cfg),
    ))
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
pub(crate) fn run(a: &mut Action<'_>, flags: &[(String, String)]) -> Result<()> {
    let cfg = a.config().unwrap_or_default();
    let snippet = snippet(&cfg);
    if boolean(flags, "stdout") {
        a.output.stdout += &snippet;
        return Ok(());
    }
    let candidates = ["CLAUDE.md", ".claude/CLAUDE.md", "AGENTS.md"];
    let found: Vec<_> = candidates
        .iter()
        .filter(|n| {
            fs::read(a.ctx.cwd.join(n)).ok().is_some_and(|b| {
                let c = String::from_utf8_lossy(&b);
                has_marker_section(&c) || c.contains(HEADER)
            })
        })
        .copied()
        .collect();
    let name = found.first().copied().unwrap_or_else(|| {
        if a.ctx.cwd.join("CLAUDE.md").exists() {
            "CLAUDE.md"
        } else if a.ctx.cwd.join("AGENTS.md").exists() {
            "AGENTS.md"
        } else {
            "CLAUDE.md"
        }
    });
    let path = a.ctx.cwd.join(name);
    let exists = path.exists();
    let content = if boolean(flags, "check") {
        fs::read(&path)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    } else {
        read(&path)?
    };
    let current = has_marker_section(&content) && content.contains(ONBOARD_VERSION);
    let check = boolean(flags, "check");
    let mut next = content.clone();
    let action = if check {
        if !exists {
            "not_installed"
        } else if has_marker_section(&content) {
            if current {
                "up_to_date"
            } else {
                "outdated"
            }
        } else if content.contains(HEADER) {
            "legacy"
        } else {
            "not_installed"
        }
    } else if !exists {
        next = format!("{snippet}\n");
        "created"
    } else if has_marker_section(&content) {
        if current {
            "up_to_date"
        } else {
            next = replace_marker_section(&content, &snippet).0;
            "updated"
        }
    } else if content.contains(HEADER) {
        next = legacy(&content, &format!("{snippet}\n"))?;
        "migrated"
    } else {
        next = format!(
            "{}\n\n{snippet}\n",
            content.trim_end_matches([' ', '\r', '\n', '\t'])
        );
        "appended"
    };
    if !check && action != "up_to_date" {
        write(&path, &next)?
    }
    if a.ctx.globals.json {
        let mut o = Object::new();
        o.insert("file", name);
        o.insert("action", action);
        a.json("onboard", o)
    } else {
        let text=match (check,action){(true,"not_installed")=>format!("Atlas snippet is not installed in {name}."),(true,"up_to_date")=>format!("Atlas snippet in {name} is up to date."),(true,"outdated")=>format!("Atlas snippet in {name} is outdated. Run `lu memory onboard` to update."),(true,"legacy")=>format!("Atlas snippet in {name} uses legacy format (no markers). Run `lu memory onboard` to migrate."),(false,"created")=>format!("Atlas onboarding snippet written to {name}."),(false,"appended")=>format!("Atlas onboarding snippet appended to {name}."),(false,"updated")=>format!("Atlas onboarding snippet updated in {name}."),(false,"migrated")=>format!("Atlas onboarding snippet migrated to marker format in {name}."),_=>format!("Atlas snippet in {name} is already up to date. No changes made.")};
        let color = if (check && action != "up_to_date") || (!check && action == "up_to_date") {
            "yellow"
        } else {
            "green"
        };
        a.human(a.styled(color, &text));
        if found.len() > 1 {
            a.human(a.styled(
                "yellow",
                &format!(
                    "Warning: lu memory snippet also found in: {}",
                    found[1..].join(", ")
                ),
            ));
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

    #[test]
    fn the_asset_carries_the_current_marker_and_no_archived_link() {
        let asset = assets::get("onboard");
        assert!(asset.contains(ONBOARD_VERSION));
        assert!(!asset.contains("<!-- atlas-onboard:v0.11.0-lu -->"));
        assert!(!asset.contains("github.com/luuna-ai/luuna-"));
        assert!(asset.contains("Atlas (`lu memory`) v0.11.0 for"));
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
        assert_eq!(
            once,
            format!("# Keep\n\n{}\n\n# After\n", snippet(&Config::default()))
        );
        assert_eq!(once.matches(MARKER_START).count(), 1);
        let second = run(dir.path(), &["onboard", "--json"]);
        assert!(second.contains("\"action\": \"up_to_date\""), "{second}");
        assert_eq!(fs::read_to_string(&file).unwrap(), once);
        let check = run(dir.path(), &["onboard", "--check", "--json"]);
        assert!(check.contains("\"action\": \"up_to_date\""), "{check}");
    }
}
