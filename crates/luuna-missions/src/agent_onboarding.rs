//! One agent context (ADR 0086): the Luuna section every `onboard` writes, the marked blocks it
//! replaces, the instructions files it goes to (rule R86) and the agent hook commands both
//! `setup claude` commands recognise.
//!
//! The file uses `std` only and names no `crate::` or `super::` path: Missions compiles it as a
//! module, and Atlas, Beacon and the terminal client compile this same file through `#[path]`,
//! so the section and its rules exist once and no crate depends on another for them.
use std::{
    io,
    path::{Path, PathBuf},
};

/// The section all three `onboard` verbs write, byte for byte.
pub const SECTION: &str = r#"<!-- luuna:start -->
## Luuna: tickets, memory and prompts
<!-- luuna-onboard:v1 -->
<!-- missions-onboard:v0.6.0 -->

Run `lu prime` at the start of every session and after compaction. It prints the context of each Luuna store in this folder: open work from Missions (`lu tickets prime --compact`), a budget-capped index of project expertise, with any session-close reminder the project configures, from Atlas (`lu memory prime`), and the prompt workflow from Beacon (`lu prompts prime --compact`). `lu tickets setup claude`, `lu memory setup claude` and `lu memory setup codex` install a session-start hook that runs it.

- **Tickets.** This project uses Missions (`lu tickets`) v0.6.0 for git-native issue tracking. `lu tickets ready` finds unblocked work, `lu tickets claim <issue>` claims it, `lu tickets new-issue --title "..."` files new work, `lu tickets breakdown prompt <issue>` decomposes large or ambiguous work, `lu tickets close <issue>` completes it and `lu tickets sync` commits `.luuna/missions/`. Never hand-edit `.luuna/missions/*.jsonl`.
- **Memory.** This project uses Atlas (`lu memory`) v0.11.0 for structured expertise. Run `lu memory prime --files <path>` before editing a file and `lu memory search "<query>"` before implementing. Record only what a future agent would get wrong without it, preferably as a `failure` record (symptom, root cause, preventive check): `lu memory record <domain> --type <convention|pattern|failure|decision|reference|guide> --description "..."`.
- **Prompts.** This project uses Beacon (`lu prompts`) for versioned prompts. Change one with `lu prompts update <name>`, then `lu prompts emit`; never edit emitted files.
<!-- luuna:end -->
"#;

/// The marker pair of [`SECTION`].
pub const START: &str = "<!-- luuna:start -->";
pub const END: &str = "<!-- luuna:end -->";

/// The pairs of the sections onboarding wrote before ADR 0086 (Missions, its earlier Seeds name,
/// Atlas, its earlier Mulch name, Beacon). They are read and replaced, never written.
pub const OLD: [(&str, &str); 5] = [
    ("<!-- missions:start -->", "<!-- missions:end -->"),
    ("<!-- seeds:start -->", "<!-- seeds:end -->"),
    ("<!-- luuna-atlas:start -->", "<!-- luuna-atlas:end -->"),
    ("<!-- mulch:start -->", "<!-- mulch:end -->"),
    ("<!-- luuna-beacon:start -->", "<!-- luuna-beacon:end -->"),
];

/// What [`apply`] did to a file's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Created,
    Appended,
    Updated,
    Unchanged,
}

/// Whether a file carries the section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// No marked block.
    Missing,
    /// A marked block that [`apply`] would change.
    Outdated,
    /// A marked block that [`apply`] leaves unchanged.
    Current,
}

/// One marked block: `start..end` covers both markers.
#[derive(Clone, Copy, Debug)]
struct Block {
    start: usize,
    end: usize,
    new: bool,
}

fn find(bytes: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    bytes
        .get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|at| from + at)
}

/// Every block, in file order. A start pairs with the first end of its pair after it; when
/// another start of the same pair comes first, the earlier start is dangling and stays text, as
/// does an end with no start before it. A block that starts inside an earlier block is ignored.
fn blocks(bytes: &[u8]) -> Vec<Block> {
    let mut found = Vec::new();
    for (index, (start, end)) in std::iter::once((START, END)).chain(OLD).enumerate() {
        let (start, end) = (start.as_bytes(), end.as_bytes());
        let mut from = 0;
        while let Some(at) = find(bytes, start, from) {
            let after = at + start.len();
            let Some(close) = find(bytes, end, after) else {
                break;
            };
            if find(bytes, start, after).is_some_and(|next| next < close) {
                from = after;
                continue;
            }
            found.push(Block {
                start: at,
                end: close + end.len(),
                new: index == 0,
            });
            from = close + end.len();
        }
    }
    found.sort_by_key(|b| b.start);
    let mut kept: Vec<Block> = Vec::new();
    for block in found {
        if kept.last().is_some_and(|k| block.start < k.end) {
            continue;
        }
        kept.push(block);
    }
    kept
}

fn line_ending(b: &u8) -> bool {
    matches!(b, b'\r' | b'\n')
}

fn trim_end(mut bytes: &[u8]) -> &[u8] {
    while bytes.last().is_some_and(line_ending) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

fn trim_start(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(line_ending) {
        bytes = &bytes[1..];
    }
    bytes
}

/// The bytes with block `keep` replaced by the section (without its final newline) and every
/// other block removed with the line endings directly before it. A removed block with nothing
/// left before it takes the line endings after it instead, and when only line endings follow
/// the last removed block they go too and the file ends with one newline.
fn rebuild(bytes: &[u8], blocks: &[Block], keep: Option<usize>) -> Vec<u8> {
    let section = &SECTION.as_bytes()[..SECTION.len() - 1];
    let mut out = Vec::with_capacity(bytes.len() + SECTION.len());
    let mut at = 0;
    let mut leading = false;
    for (index, block) in blocks.iter().enumerate() {
        let mut gap = &bytes[at..block.start];
        if leading {
            gap = trim_start(gap);
        }
        if keep == Some(index) {
            out.extend_from_slice(gap);
            out.extend_from_slice(section);
            leading = false;
        } else {
            out.extend_from_slice(trim_end(gap));
            leading = out.is_empty();
        }
        at = block.end;
    }
    let mut tail = &bytes[at..];
    if leading {
        tail = trim_start(tail);
    }
    let last_removed = keep != Some(blocks.len() - 1);
    if last_removed && tail.iter().all(line_ending) {
        let end = trim_end(&out).len();
        out.truncate(end);
        if !out.is_empty() {
            out.push(b'\n');
        }
    } else {
        out.extend_from_slice(tail);
    }
    out
}

/// The file's bytes with the section in place: an empty file becomes the section; a file with no
/// block gets it appended after a blank line; otherwise the first new block (else the first
/// block) becomes the section and every other block goes. Bytes outside blocks, invalid UTF-8
/// included, are kept.
pub fn apply(bytes: &[u8]) -> (Vec<u8>, Action) {
    if bytes.is_empty() {
        return (SECTION.as_bytes().to_vec(), Action::Created);
    }
    let blocks = blocks(bytes);
    if blocks.is_empty() {
        let mut out = bytes.to_vec();
        out.extend_from_slice(if bytes.ends_with(b"\n") {
            b"\n"
        } else {
            b"\n\n"
        });
        out.extend_from_slice(SECTION.as_bytes());
        return (out, Action::Appended);
    }
    let keep = blocks.iter().position(|b| b.new).unwrap_or(0);
    let out = rebuild(bytes, &blocks, Some(keep));
    let action = if out == bytes {
        Action::Unchanged
    } else {
        Action::Updated
    };
    (out, action)
}

/// The file's bytes with every block removed by the rules of [`apply`].
pub fn strip(bytes: &[u8]) -> Vec<u8> {
    let blocks = blocks(bytes);
    if blocks.is_empty() {
        return bytes.to_vec();
    }
    rebuild(bytes, &blocks, None)
}

/// Whether the bytes hold any marked block, new or old.
pub fn has_block(bytes: &[u8]) -> bool {
    !blocks(bytes).is_empty()
}

/// The bytes outside every block, one piece per gap.
pub fn outside(bytes: &[u8]) -> Vec<&[u8]> {
    let mut pieces = Vec::new();
    let mut at = 0;
    for block in blocks(bytes) {
        pieces.push(&bytes[at..block.start]);
        at = block.end;
    }
    pieces.push(&bytes[at..]);
    pieces
}

/// The file's status. Pure: it reads no file.
pub fn status(bytes: &[u8]) -> Status {
    if blocks(bytes).is_empty() {
        Status::Missing
    } else if apply(bytes).1 == Action::Unchanged {
        Status::Current
    } else {
        Status::Outdated
    }
}

/// The status of a whole onboarding: current when every file that gets the section is current
/// and no file that only loses old blocks has one; missing when none of them has a block;
/// otherwise outdated.
pub fn combined(write: &[Status], clean_has_block: bool) -> Status {
    if clean_has_block {
        Status::Outdated
    } else if write.iter().all(|s| *s == Status::Current) {
        Status::Current
    } else if write.iter().all(|s| *s == Status::Missing) {
        Status::Missing
    } else {
        Status::Outdated
    }
}

pub const CLAUDE: &str = "CLAUDE.md";
pub const NESTED_CLAUDE: &str = ".claude/CLAUDE.md";
pub const AGENTS: &str = "AGENTS.md";

/// The files onboarding writes the section to (`write`, the primary first) and the files it only
/// removes old blocks from (`clean`), relative to the project root (rule R86).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Targets {
    pub write: Vec<&'static str>,
    pub clean: Vec<&'static str>,
}

/// `root` joined with a relative name written with `/`, one component at a time.
pub fn join(root: &Path, name: &str) -> PathBuf {
    name.split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

/// Rule R86. `claude` is the first existing of `CLAUDE.md` and `.claude/CLAUDE.md`. When it can
/// be read and, outside its blocks, imports `AGENTS.md` (`@AGENTS.md` or `@./AGENTS.md`;
/// `@../AGENTS.md` from `.claude/`), the section goes to `AGENTS.md` and `claude` stays a
/// pointer that only loses old blocks. Otherwise every agent's own file gets it: `claude` for
/// Claude Code, and `AGENTS.md` when it exists or `.codex` or `.pi` (agents that read it) does;
/// with neither, `CLAUDE.md`. Never fails: an unreadable `claude` is not a pointer.
pub fn targets(
    root: &Path,
    exists: &dyn Fn(&Path) -> bool,
    read: &dyn Fn(&Path) -> io::Result<Vec<u8>>,
) -> Targets {
    let claude = [CLAUDE, NESTED_CLAUDE]
        .into_iter()
        .find(|name| exists(&join(root, name)));
    let agents =
        exists(&join(root, AGENTS)) || exists(&root.join(".codex")) || exists(&root.join(".pi"));
    let (write, clean) = match claude {
        Some(name) if read(&join(root, name)).is_ok_and(|b| points(&b, name)) => {
            (vec![AGENTS], vec![name])
        }
        Some(name) if agents => (vec![name, AGENTS], vec![]),
        Some(name) => (vec![name], vec![]),
        None if agents => (vec![AGENTS], vec![]),
        None => (vec![CLAUDE], vec![]),
    };
    Targets { write, clean }
}

fn points(bytes: &[u8], name: &str) -> bool {
    let words: &[&[u8]] = if name == CLAUDE {
        &[b"@AGENTS.md", b"@./AGENTS.md"]
    } else {
        &[b"@../AGENTS.md"]
    };
    strip(bytes)
        .split(u8::is_ascii_whitespace)
        .any(|word| words.contains(&word))
}

/// The command the session-start hook of both `setup claude` commands and the Codex block runs.
pub const PRIME_COMMAND: &str = "lu prime";

/// The Missions program names: `lu tickets` and the names earlier installs used (ADR 0078).
const TICKETS: [&str; 5] = ["lu tickets", "luuna-missions", "lm", "sd", "seeds"];
/// The Atlas program names: `lu memory` and the names earlier installs used (ADR 0078).
const MEMORY: [&str; 4] = ["lu memory", "luuna-atlas", "mulch", "ml"];

fn space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')
}

/// Whether a hook command runs `verb` of one of `programs`: leading space is ignored, the program
/// is followed by space, and the verb by space or the end.
fn calls(command: &str, programs: &[&str], verb: &str) -> bool {
    let command = command.trim_start_matches(space);
    programs.iter().any(|program| {
        let Some(rest) = command.strip_prefix(program) else {
            return false;
        };
        let after = rest.trim_start_matches(space);
        after.len() != rest.len()
            && after
                .strip_prefix(verb)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with(space))
    })
}

/// `lu prime`.
pub fn lu_prime(command: &str) -> bool {
    calls(command, &["lu"], "prime")
}

/// `prime` of a Missions name (`lu tickets prime --compact` and earlier spellings).
pub fn tickets_prime(command: &str) -> bool {
    calls(command, &TICKETS, "prime")
}

/// `prime` of an Atlas name (`lu memory prime` and earlier spellings).
pub fn memory_prime(command: &str) -> bool {
    calls(command, &MEMORY, "prime")
}

/// Any session-start prime hook: `lu prime` or either component's own prime.
pub fn prime_hook(command: &str) -> bool {
    lu_prime(command) || tickets_prime(command) || memory_prime(command)
}

/// `guard` of a Missions name (`lu tickets guard`).
pub fn tickets_guard(command: &str) -> bool {
    calls(command, &TICKETS, "guard")
}

/// `hook` of an Atlas name (`lu memory hook`).
pub fn memory_hook(command: &str) -> bool {
    calls(command, &MEMORY, "hook")
}
