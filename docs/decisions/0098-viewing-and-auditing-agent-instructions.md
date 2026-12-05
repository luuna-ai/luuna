# ADR 0098: Intent, Configuration and the Home overview in both clients

Date: 2026-12-05. Status: accepted. The owner asked for a Roots (now Intent) section in the terminal and desktop tab bars, a terminal Home page that shows every part of the project, a way to view, edit and audit the configuration, `AGENTS.md`, `CLAUDE.md` and the other files that instruct agents in both clients, and for the component names to match what they are called now. It also closes open ticket luuna-da32 (the architecture document still described the pre-port component boundary as current).

## Context

- Intent ([ADR 0080](0080-intent-is-part-of-lu.md)) was reachable in the desktop only inside Projects, and in the terminal only through `lu intent` commands; neither tab bar had it.
- Setup writes a Luuna section into `AGENTS.md` and `CLAUDE.md` and session hooks into `.claude/settings.json` and `.codex/config.toml` ([ADR 0086](0086-one-agent-context-and-section.md)), and the runtime reads `.luuna/config.toml` ([ADR 0071](0071-committed-repository-settings-and-trust.md)). Nothing showed a developer what those files say now or whether they still do their job, for example a `CLAUDE.md` that no longer points at `AGENTS.md`.
- The terminal Home showed only the project's registration, baselines and blockers; memory, prompts, intent and agent instructions each needed their own screen to find out whether anything was there.
- The setup guide, the desktop and the help still named the parts by their engines (Missions, Atlas, Beacon), while `lu` calls them tickets, memory, prompts and intent ([ADR 0078](0078-retire-old-component-names.md)).

## Decision

1. **One read, `GET /api/v1/projects/{id}/agent-files`** (`projects.agentfiles.show`, `lu agent-files`, `LuunaClient.agentFiles`). For each registered repository it reads a fixed list of files from the checkout: `AGENTS.md`, `CLAUDE.md`, `.claude/CLAUDE.md`, `GEMINI.md`, `.luuna/config.toml`, `.claude/settings.json`, `.codex/config.toml` and `.pi/settings.json`. Optional files that are absent are left out; `AGENTS.md` and `CLAUDE.md` are always listed. Each file carries its purpose, size, SHA-256, its text (only regular UTF-8 files up to 256 KiB, passed through `luuna_secrets::redact`; the hash is of the file as written) and findings at three levels (`ok`, `info`, `warning`): no `AGENTS.md`; `AGENTS.md` without Luuna's section; `CLAUDE.md` that neither points at `AGENTS.md` nor has the section; an instruction file over 40 KiB; an empty file; invalid `.luuna/config.toml` (the parser's message, which never echoes content) or JSON settings. A link is named, never followed. The runtime never writes these files.
2. **Editing stays the developer's.** The terminal's Configuration screen opens the selected file in `$VISUAL`/`$EDITOR` with the terminal handed over, the same way the setup guide does, then reads the files again. A missing `CLAUDE.md` starts as the one line `@AGENTS.md` and a missing `AGENTS.md` starts empty before the editor opens; nothing else is written by Luuna. A checkout that is not on this computer, or a linked file, is refused with a sentence saying why. The desktop shows the files and findings and says where to edit them; it gains no write route, so "Luuna reads your checkout but never changes it" still holds for the runtime.
3. **Tab bars.** The terminal menu gains *Intent* (key 8; F12 stays free for the agent sidebar of ADR 0097) and *Configuration* (key 9) after Runs; the desktop sidebar gains *Intent* and *Configuration* after Sessions. Intent shows the accepted ideas with their links (terminal: the `intent-show` read; desktop: the existing Intent panel). Configuration shows the agent files above and, in the desktop, the existing repository settings and trust panel.
4. **Home overview.** After its own read, the terminal Home reads memory (project scope only), prompts, intent and agent files one at a time and shows an *At a glance* block: what each part holds and the key that opens it. A read that fails leaves that line saying so; it never sets the screen's error.
5. **Names.** User-facing text names the parts Tickets, Memory, Prompts and Intent, with the engine in parentheses where attribution or a store path needs it. The setup guide's component list now includes Intent. The architecture document states the current native boundary (`luuna-components` adapters, `StoreRoot::Managed` and `Checkout`, the store resolver) and labels the pre-port paragraphs historical.

## Consequences

- The capability catalog has 92 actions. The terminal's help overview, the component snapshots and the shortcut coverage test change with it.
- Home sends up to four extra reads when it opens. They are sequential and read-only, and they stop as soon as the developer leaves Home.
- The desktop's Help shortcut moves from Ctrl+7 to Ctrl+9 because the shortcuts follow sidebar order.
- Agent instruction text crosses the loopback API redacted. A developer who needs the exact bytes opens the file.
