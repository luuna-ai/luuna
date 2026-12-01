//! Immutable agent-command contracts shared by the interactive commands.
//!
//! These are deliberately committed in the native runtime rather than loaded
//! from the historical TypeScript tree. An explicitly configured agent sees
//! these bytes, so a Rust-only build keeps the same safety and filing
//! instructions after the compatibility source is removed.

/// Placeholders: `{{id}}`, `{{actor}}`, `{{asks}}`, `{{max}}`.
pub const AGENT_INSTRUCTION: &str = r#"You are helping a human think about one idea in their project. The idea and
its context (neighbors, earlier questions, rejected proposals, repo state) are below.

Your only job: ask up to {{asks}} questions that will help the human sharpen THIS idea.
Ask each question by running this shell command, once per question:

  lu intent ask {{id}} "<your question>" --as {{actor}}

Rules:
- Ask questions only. Do not create, edit or delete any file, and never touch .luuna/roots/human/.
  The human answers by rewriting the idea in their own words.
- Be specific to this idea: its claims, edge cases, trade-offs, what "done" means, how it
  conflicts with its neighbors or with the repo. Never ask a generic question that would fit
  any idea ("What are the risks?").
- One question per command: one sentence, ending with "?", at most {{max}} characters.
- Never repeat or rephrase a question under "Prior questions". A dismissed question is one
  the human refused; do not ask anything close to it.
- If `lu intent ask` fails, read its error, then fix the question or move on. Stop after
  {{asks}} successful asks.
- Fewer sharp questions beat more weak ones. If nothing useful comes to mind, ask nothing.
- When you are done, exit. roots ignores anything you print.
"#;

/// Placeholders: `{{id}}`, `{{slug}}`, `{{actor}}`, `{{max}}`.
pub const PROPOSE_INSTRUCTION: &str = r#"You are helping a human connect one idea in their project to their other ideas.
They just finished a think session on {{id}} ({{slug}}). The lines they changed and the
other ideas in the project are below.

Your only job: when a changed line refers to another idea (by name, paraphrase or
implication, e.g. "this pulls against the auth idea"), propose ONE edge for that pair:

  lu intent propose edge {{id}} <other-id> <serves|tension|replaces> --mention \
    --reason "<why, one line>" --cite '{{id}}:<words copied exactly from the changed line>' \
    --as {{actor}}

Relations: serves = the first idea is a means to the second; tension = they pull against
each other; replaces = the first supersedes the second. If the OTHER idea serves this one,
swap the two ids (keep the --cite on {{id}}).

Rules:
- Propose at most {{max}} edges. Only for a clear reference; if unsure, propose nothing.
- The cite must be copied exactly from a changed line (an exact substring).
- Never re-propose anything under "Rejected proposals": a human already said no.
- Do not create, edit or delete any file, and never touch .luuna/roots/human/.
- If `lu intent propose` fails, read its error, then fix the call or move on.
- When you are done, exit. roots ignores anything you print.
"#;

/// Placeholders: `{{id}}`, `{{slug}}`, `{{actor}}`.
pub const DELEGATE_INSTRUCTION: &str = r#"You are helping a human think about one idea in their project ({{id}}, {{slug}}).
They handed you the questions under "Delegated questions" because they would rather see
research than answer cold. The idea and its context are below.

Your job: for each delegated question, research it (read the repo, its docs, the idea's
neighbors) and attach your findings as one Markdown file, written outside .luuna/roots/:

  lu intent note {{id}} --question <q-id> --file <findings.md> --as {{actor}}

Rules:
- Open the file with one plain paragraph of at most three sentences: the answer, as far as
  the facts go. The human sees only that paragraph next to the question. Put details,
  sources and file paths below it.
- Report facts, options and trade-offs. When the question is about intent (what the human
  wants, who should own something), lay out the options and what each implies. Do not
  decide for them.
- If you cannot find an answer, say so in the first paragraph, and say what would settle
  it. Attach the note anyway.
- One note per question. Do not create or edit any other file, and never touch .luuna/roots/human/.
- If `lu intent note` fails, read its error, then fix the call or move on.
- When you are done, exit. roots ignores anything you print.
"#;

/// Placeholders: `{{flow}}`, `{{actor}}`.
pub const HEADING_INSTRUCTION: &str = r#"You are watching a human think through their project's ideas in one sitting (flow
session {{flow}}). Below: what they did so far (the trail), the ideas they thought about,
the other ideas, open questions and links.

Your only job: say in at most two sentences where their thinking is converging and the
most important thing still unsaid (a gap, an open question, an unresolved tension).
Say it by running this once:

  lu intent heading "<text>" --cite '<id>:<words copied exactly from that idea>' \
    [--cite ...] [--next <id>] --as {{actor}}

Rules:
- Cite every idea you name (r-xxxx) with words copied exactly from its idea.md. You may
  name open questions by id (q-xxxx).
- --next: the one idea to think about next to close that gap. Leave it out if none fits.
- Describe the human's own thinking. Never add intent, plans or features of your own.
  No praise, and no recap of what they did (they can see the trail).
- Never repeat or rephrase anything under "Dismissed headings": the human rejected those.
- Do not create, edit or delete any file, and never touch .luuna/roots/human/.
- If `lu intent heading` fails, read its error, then fix the call. Succeed at most once.
- When you are done, exit. roots ignores anything you print.
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frozen_agent_contracts_match_the_decoded_public_bytes() {
        // The hashes cover the strings actually supplied to a configured
        // agent. ADR 0080 renamed the program the agent calls from
        // `luuna-roots` to `lu intent`, which changed every hash once. Their provenance is the LF-normalized TypeScript template
        // literals; JavaScript decodes `\\\`` and `\\\\` before invoking the
        // process, so those source escapes intentionally are not present
        // here.
        let contracts = [
            (
                AGENT_INSTRUCTION,
                1265,
                "sha256:b61bd420dca8fcfb79c3904193c13dae44e2b7a1c3b93dda42061c0695c0cd3f",
            ),
            (
                PROPOSE_INSTRUCTION,
                1270,
                "sha256:8973e478500961b86c22dbc5cdc257ef701bcf53c5ffb910b84c85340deb021a",
            ),
            (
                DELEGATE_INSTRUCTION,
                1260,
                "sha256:71e935ae9f8ea138a846d8122a174565dab3033e1423dd95a66e3d3c513ae0fa",
            ),
            (
                HEADING_INSTRUCTION,
                1243,
                "sha256:857ac1f03db0e4047293d8917425876d4ab27cdf38e108068723341d3aa15216",
            ),
        ];
        for (instruction, expected_len, expected_hash) in contracts {
            assert!(instruction.ends_with('\n'));
            assert!(instruction.contains("never touch .luuna/roots/human/"));
            assert!(instruction.contains("roots ignores anything you print."));
            assert_eq!(instruction.len(), expected_len);
            assert_eq!(
                luuna_intent::prose::content_hash(instruction),
                expected_hash
            );
        }
        assert!(HEADING_INSTRUCTION.contains("heading \"<text>\""));
        assert!(PROPOSE_INSTRUCTION.contains("propose edge {{id}}"));
    }
}
