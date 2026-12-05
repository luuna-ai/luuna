---
description: Answer how to configure Luuna for this repository, from the real files
argument-hint: "<question>"
---
Answer this question about configuring Luuna for this repository: $ARGUMENTS

Ground every answer in what is actually here:
- `lu prime` for the open work, memory and prompts.
- `.luuna/` for the stores (missions, atlas, beacon, roots) and their `config.yaml`.
- `AGENTS.md` and `CLAUDE.md` for the agent instructions.
- `lu help`, `lu <group> --help` and `lu doctor` for the commands and the runtime's state.

Answer with the exact commands to run, in order, and the file each one changes. Say plainly when something needs the runtime (`lu doctor` shows whether it answers) or a provider key (`lu auth status`). Do not change settings yourself unless asked.
