# Upstream

This crate is a Rust port of the Go `luuna-missions` tool from the repository luuna-ai/luuna-missions.

- **Reference commit:** `2fbbf8e5b6a238ea47543e1dad112fe1716faec4`, read from a local clone. Every comparison in `tests/` is tied to this commit.
- **What was copied:** no Go source, Go file or Go history. The Rust code is written from the behaviour of the Go source and its regression fixtures.
- **Fixtures:** the 194 regression fixtures in `internal/regression/testdata/` are read in place from the clone and are not copied into this repository.
- **Lineage:** luuna-missions derives from Seeds (MIT).

## License notice

luuna-missions is distributed under the MIT License. Its notice, lines 1 to 21 of `LICENSE` at the reference commit, is reproduced verbatim:

```text
MIT License

Copyright (c) 2025 Jaymin West

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Suspected Go defects copied on purpose

The port copies the Go tool exactly, including the behaviour below, which looks like a defect. Each is listed for a later fix in Go and Rust together, except SD3, SD18 and SD26, which [ADR 0090](../../docs/decisions/0090-one-lock-and-atomic-write-for-every-store.md) changed in Rust: atomic replace now syncs, the lock retry uses real jitter, and a permission error creating the lock fails at once. Paths are relative to the reference clone.

| Id | Behaviour | Evidence | Ported in |
| --- | --- | --- | --- |
| SD1 | Records without an `id` key all decode with id `""` and collapse into one slot on read. | `internal/store/store.go:116-143` | s4-missions-lib (t2) |
| SD2 | Malformed JSONL lines are skipped silently on read. Append keeps them, but any full rewrite drops them without warning. | `internal/store/store.go:116-177` | s4-missions-lib (t2) |
| SD3 | Atomic replace does not fsync, and a target that did not exist gets CreateTemp's mode 0600 rather than 0644. | `internal/store/store.go:145-205` | s4-missions-lib (t2) |
| SD4 | Record objects in `--json` output carry `\u003c`, `\u003e` and `\u0026` escapes (MarshalJSON uses `json.Marshal`), while envelope strings print literally. Observed while writing the harness: `show --json` prints a title `Literal <i> &` as `"Literal \u003ci\u003e \u0026"`. | `internal/model/json.go:202-242`, `internal/cli/app.go:112-119` | s4-missions-lib (t3 to t5) |
| SD5 | JSON error mode is chosen by the literal `--json` token, so a failure under `--format json` alone prints the human `Error:` form on stderr. | `internal/cli/app.go:141`, `:260-272` | s4-missions-lib (t3) |
| SD6 | An unknown option prints `error: unknown option` on stderr even with `--json`; it is never a JSON envelope. | `internal/cli/options.go:16-22` | s4-missions-lib (t3) |
| SD7 | A space-separated value that begins with `--` is reported as a missing argument, so such a value can be passed only in `--k=v` form. | `internal/cli/options.go:64-124` | s4-missions-lib (t3) |
| SD8 | `LUUNA_MISSIONS_DEBUG=1` or a debug log level writes a debug record to stdout before the command's output, which breaks JSON stdout. | `internal/cli/logging.go:11-51` | s4-missions-lib-2 (refused with `Error::Unsupported` until then) |
| SD9 | `blocked --json` ignores `--limit`. | `internal/cli/issue_query.go:109-163` | s4-missions-lib-2 |
| SD10 | `tpl` with only flags indexes `p[0]` without a length check and may panic (exit 2 with a Go stack trace). Inferred, not observed. | `internal/cli/template.go:44` | s4-missions-lib-3 |
| SD11 | `doctor --fix` rewrites through `map[string]any`, which loses the records' key order (keys come out sorted). Its integrity and duplicate fixes cover issues.jsonl and templates.jsonl but not plans.jsonl. | `internal/cli/doctor.go:534-566`, `:615-674` | s4-missions-lib-3 |
| SD12 | `sync` commits the whole git index, not only `.luuna/missions/`. | `internal/cli/sync.go:100-106`, `internal/cli/sync_test.go:12-47` | s4-missions-lib-3 |
| SD13 | An unknown plan subcommand prints `Error: error: unknown command ...`, with the prefix doubled. | `internal/plan/plan.go:24-70` | s4-missions-lib-4 |
| SD14 | `plan validate` and `plan submit` write their diff JSON to stderr with empty stdout, even with `--json`. | `internal/plan/read.go:531-547` | s4-missions-lib-4 |
| SD15 | Id collision checks see only the ids in the local file, so creates on two branches merged with `merge=union` can produce the same id. | `internal/model/model.go:127-147` | s4-missions-lib (t2) |
| SD16 | `upgrade` always fails (JSON `success:false`, exit 1). | `internal/cli/standalone.go:12-21` | s4-missions-lib-3 |
| SD17 | A full rewrite (any update, block or other rewriting command) re-escapes literal `<`, `>`, `&`, U+2028 and U+2029 inside records that did not change, in known and unknown fields alike, so such a record is not byte-identical afterwards. `merge` re-emits the original raw values, but the store writes the record with `json.Marshal`, which compacts a Marshaler's output with HTML escaping. A record already written in Go's escaped form (including other escapes such as `\u00fc` and numbers such as `1.50`) is kept byte for byte. Found by t1 (observed with the Go binary at the reference commit). | `internal/model/json.go:125-185`, `:202-208`; `internal/store/store.go:145-177` | s4-missions-lib (t2) |
| SD18 | The lock retry jitter is two random bytes taken as nanoseconds, so it is at most 65.535 µs, not up to the 100 ms `lockRetry` it is reduced modulo. Contending writers therefore retry almost in step every 100 ms. Found by t2 (read from the Go source; `time.Duration` counts nanoseconds). | `internal/store/store.go:64`, `:106-112` | s4-missions-lib (t2) |
| SD19 | `init` writes the project name into `config.yaml` between double quotes without escaping it. A folder name containing `"` makes `config.yaml` unreadable, so every later command fails (`Error: yaml: did not find expected key`). A name containing `\` is read back through YAML escapes, so a folder `c\td` gets the project name `c<TAB>d` and ids with a tab in them. Found by t3 (observed with the Go binary at the reference commit). | `internal/config/config.go:135-137` | s4-missions-lib (t3) |
| SD20 | The config emitter writes a string plain unless it is empty, `true`, `false`, `null`, `~`, matches `^-?\d+(\.\d+)?$` or holds special characters. Other strings that YAML resolves to another type are written plain, so they are not strings when read back: after `config set project 1e3` or `config set project Null`, the project name is the default `missions`. The same holds for `0x10`, `010`, `1_000`, `+7`, `.5e1`, `.inf` and dates such as `2024-01-01`. Found by t3 (observed with the Go binary at the reference commit). The reader in this plan reads these as Go does; writing is ported in s4-missions-lib-3. | `internal/config/tree.go:283`, `:293-299` | s4-missions-lib (t3, reading); s4-missions-lib-3 (writing) |
| SD21 | `-v`, `--version`, `-h`, `--help`, `-q` and `--quiet` take effect wherever the token appears in the arguments, including as the value of another option. `create --title -v` prints the version and creates nothing (exit 0). `create --title -q` creates a ticket titled `-q` and also turns on quiet mode. Found by t3 (observed with the Go binary at the reference commit). This plan refuses version and help output with `Error::Unsupported` and copies the quiet behaviour. | `internal/cli/app.go:106`, `:142`, `:170-185`, `:211` | s4-missions-lib (t3, quiet); s4-missions-lib-2 (version and help) |
| SD22 | `init` in a folder whose `.luuna/missions/` has no `config.yaml` writes `issues.jsonl`, `templates.jsonl` and `plans.jsonl` again as empty files, so tickets already there are lost without a warning. Found by t3 (observed with the Go binary at the reference commit). | `internal/config/config.go:126-144` | s4-missions-lib (t3) |
| SD23 | `update` accepts empty values for `--status`, `--type` and `--priority`: validation lets an empty `--status` or `--type` pass and then writes it, so the record gets `"status":""` or `"type":""`, which no other command accepts; an empty `--priority` is parsed as the default and silently resets the priority to 2. Found by t4 (observed with the Go binary at the reference commit). | `internal/cli/issue_mutate.go:169`, `:180`, `:235`, `:259-262`; `internal/cli/issue_read.go:151-173`; `internal/cli/issue_create.go:52-55` | s4-missions-lib (t4) |
| SD24 | `update --add-label` with nothing to add (for example `--add-label ,`) turns a missing `labels` into an empty list, so the record gains a `"labels":[]` member at its end although nothing changed; `--set-labels` with nothing removes the member instead. Found by t4 (observed with the Go binary at the reference commit). | `internal/cli/issue_mutate.go:113-122`, `:281-284` | s4-missions-lib (t4) |
| SD25 | `update --extensions` decodes the patch into `float64`, so a large integer loses digits (`12345678901234567890` is stored as `12345678901234567000`), `1e21` is rewritten as `1e+21` and `1.50` as `1.5`. A number beyond `float64` is refused with a message that names the Go type. The text of a JSON syntax error in `--extensions` is that of the Go 1.27 build used for the reference (`encoding/json` runs on the `json/v2` decoder there, for example ``invalid escape sequence `\q` in string``), and it differs from older Go releases, so it depends on the toolchain. Found by t4 (observed with the Go binary at the reference commit, go1.27.0). | `internal/cli/issue_mutate.go:125-135`, `:194` | s4-missions-lib (t4) |
| SD26 | The lock loop retries at once, with no sleep and no deadline, when creating `<file>.lock` fails with a permission error and the lock path does not exist, for example in a store folder the user cannot write. A writing command then never returns and keeps a CPU busy, instead of failing with `Timeout acquiring lock` after 30 s. Found by the round 0 security review. Observed in repair round 1 with the Go binary at the reference commit and with this crate: `create --title x` in a store folder with mode 555 was still running when stopped after 35 s, with about 31 s of system CPU time in each. A caller that embeds the crate should not take a store lock without a bound of its own. | `internal/store/store.go:36-53` | s4-missions-lib (t2; `src/store.rs`, `acquire`) |
| SD27 | `init` follows symbolic links. It writes `config.yaml`, `issues.jsonl`, `templates.jsonl`, `plans.jsonl` and `.gitignore` with `os.WriteFile`, which truncates the file a link points to, and it reads `.gitattributes` and writes it back with the missing merge lines added, also through a link. A repository that commits `.luuna/missions/issues.jsonl` or `.gitattributes` as a link to a file outside the project, and leaves out `config.yaml`, makes `init` empty that file or add the merge lines to it. `os.MkdirAll` and the writes also follow a `.luuna/missions` folder that is itself a link (read from the source). The lock files and the atomic replace do not follow links. Found by the round 0 security review. Observed in repair round 1 with the Go binary at the reference commit and with this crate: a linked `issues.jsonl` emptied its target, and a linked `.gitattributes` had the three merge lines appended to its target. | `internal/config/config.go:126-171` | s4-missions-lib (t3; `src/config.rs`, `init`, `ensure_gitattributes`, `write_file`) |
| SD28 | JSON output fails for records that Go reads and writes, when they nest close to Go's limit of 10000 levels. The encoder counts the levels of the whole payload: `list` and `search` put each record two levels down, and `show` and `update` one level down. A record nested 9999 deep therefore makes `list --json` and `search --json` fail with `json: error calling MarshalJSON for type *cli.issueWithPlan: exceeded max depth`. One nested 10000 deep also makes `show --json` and `update --json` fail, with `*model.Issue` in the message. `update --json` has already written its change when it fails, so it exits 1 for an update that was made. An `--extensions` patch nested 10000 deep is accepted and then makes the record too deep to write, so `update` fails with the `*model.Issue` message and writes nothing. Found in repair round 1 (observed with the Go binary at the reference commit). | `internal/cli/app.go:114-119`; `internal/cli/issue_read.go:385-397`, `:764-776`, `:808-823`; `internal/cli/issue_query.go:74-83`; `internal/cli/issue_mutate.go:300-310` | s4-missions-lib (repair round 1) |

## Later plans

Each later plan records its own suspected Go defects, deliberate differences from Go and copied assets in its own notes, so no two plans edit the same table. The rows above are not edited by them.

| Plan | Notes | Suspected defect ids | Deliberate difference ids (charter A8, Go data loss) |
| --- | --- | --- | --- |
| s4-missions-lib-2 | [notes/s4-missions-lib-2/UPSTREAM.md](notes/s4-missions-lib-2/UPSTREAM.md) | SD200 to SD299 | DL200 to DL299 |
| s4-missions-lib-3 | [notes/s4-missions-lib-3/UPSTREAM.md](notes/s4-missions-lib-3/UPSTREAM.md) | SD300 to SD399 | DL300 to DL399 |
| s4-missions-lib-4 | [notes/s4-missions-lib-4/UPSTREAM.md](notes/s4-missions-lib-4/UPSTREAM.md) | SD400 to SD499 | DL400 to DL499 |
| s4-missions-lib-refuse | [notes/s4-missions-lib-refuse/UPSTREAM.md](notes/s4-missions-lib-refuse/UPSTREAM.md) | SD100 to SD199 | DL100 to DL199 |
