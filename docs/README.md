# Luuna documentation

## Start here

- [Current architecture](CURRENT-ARCHITECTURE.md): the technical baseline that governs new work.
- [Decision records](decisions/): every accepted architecture decision (ADR). A later ADR wins over an earlier one.
- [App agent protocol](APP-AGENT-PROTOCOL.md): the Unix-socket protocol local apps use to reach the runtime's app agent host (ADR 0102).
- [Components](COMPONENTS.md): Missions, Atlas, Beacon and Intent behind `lu tickets`, `lu memory`, `lu prompts` and `lu intent`.

## Install and package

- [Install on macOS and Linux](INSTALL.md): the POSIX installer.
- [Install on Windows](CLI-INSTALL.md): the command line tools from a checkout.
- [Packaging](PACKAGING.md): the Windows development installer and release prerequisites.
- [Windows development setup](WINDOWS-VERIFICATION.md).

## Product requirements

These chapters of the original specification are still cited by the code and the capability catalog (`schemas/capability-catalog.json`):

- [Requirements](02-requirements.md) (R01 to R15)
- [Memory](06-memory.md)
- [Validation](08-validation.md)
- [Experience](09-experience.md)
- [Acceptance](11-acceptance.md)

[Implementation roadmap](IMPLEMENTATION-ROADMAP.md) and [MVP walkthrough](MVP-WALKTHROUGH.md) describe the milestone plan and the end-to-end single-repository workflow.

## Desktop design

- [Design system](DESIGN-SYSTEM.md), [component library](COMPONENT-LIBRARY.md) and its [families](component-library/).
- [Design reference](design-reference/): the Ledger design system and the recorded Mantine values.

## History

The original proposal pack (the complete reference in HTML, Markdown and PDF, the desktop/Pi RPC proposal, the source manifest, diagrams and the other numbered chapters) and the dated October 2026 status, audit and evidence reports were removed from the tree in December 2026. They remain in the [`v0.1.0` tag](https://github.com/luuna-ai/luuna/tree/v0.1.0), and older ADRs that link to them resolve there.
