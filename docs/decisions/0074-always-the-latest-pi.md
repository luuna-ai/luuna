# ADR 0074: Luuna always runs the latest Pi release

Date: 2026-12-01. Status: accepted. Replaces the exact Pi 1.3.0 pin of the M1 baseline (`tools/pi/package-lock.json`, `PI_VERSION`).

## Context

Luuna pinned `@earendil-works/pi-coding-agent` to exactly 1.3.0: setup installed a committed lockfile with `npm ci`, and the runtime refused any Pi that did not report exactly `1.3.0`. Pi ships often (1.7.0 by 27 November 2026), and the owner wants Luuna to use the newest Pi rather than a frozen one. Pi's changelog from 1.3.0 to 1.7.0 lists no change to the RPC protocol Luuna speaks.

## Decision

1. **No pin.** `tools/pi/package.json` asks for `latest`, and there is no Pi lockfile. Every install is `npm install --ignore-scripts --no-save @earendil-works/pi-coding-agent@latest`; install scripts still never run.
2. **A minimum, not an exact version.** The runtime and the OAuth launcher accept any release at or after `PI_MIN_VERSION` (1.3.0, the protocol baseline) and refuse older ones, or a launcher that reports no version, before any provider request.
3. **`lu init` updates.** Init installs Luuna's own Pi, or brings an existing one up to the latest release; an installed Pi that is already the latest and whose entry point is present is left as it is (a damaged one is reinstalled). Before replacing an older one it takes the install lock and then stops Luuna's own running runtime, so no session starts during the swap and the restarted runtime records the new version. If the install fails, the previous Pi is intact and init starts the runtime it stopped again. A Pi the user chose (`LUUNA_PI_COMMAND`, or a saved command that is not Luuna's own) is never touched.
   Every install or replacement holds an operating-system lock on `tools/.pi-install.lock` (released when its process ends, so a crash never leaves it held). A launch waits for it before starting the runtime, so a runtime never starts against a Pi being replaced.
4. **Launches keep it current.** When `lu` or the desktop is about to start the local runtime, and so no session is running Pi, it asks npm for the latest release at most once a day (a failed look counts, so an offline user is not slowed on every launch) and updates Luuna's own Pi if a newer one is out. It uses the desktop's search path, so a Finder launch finds a Homebrew npm. The look and the install are bounded (15 and 75 seconds) to stay inside the desktop's two-minute connection deadline. Every install goes into a staging folder and is swapped in only when complete, so a failed or timed-out update keeps the installed Pi untouched. A failure prints one line; it never stops the launch.
5. **The real version is recorded.** Each session records the version its launcher reported (`pi.spawned`). A writer attempt records the version it will run, probing the launcher first when this runtime has not run Pi yet; a multi-repository task attempt records the last version this runtime ran (null before the first). `GET /api/v1/health` reports the last version this runtime ran, with `pi_minimum_version`.
6. **Builds take the latest at build time.** `scripts/setup-cloud.sh` and `scripts/package-windows.ps1` install the latest release. A Windows installer ships the Pi that was latest when it was built.

## Consequences

Luuna follows Pi without a pull request per release. The cost is reproducibility: two installs a day apart can run different Pi releases, and a Pi release that breaks the RPC protocol or the scope guard's path rules would reach users before Luuna is changed. The guards against that are the version probe on every run, the scope-guard parity test (`tools/pi/test/pi-resolution.test.mjs`), which now runs against whatever Pi is installed, and `scripts/m3-smoke.mjs`, whose real mode now compares the installed tree with a fresh registry install of the same release instead of the committed lockfile.

## Evidence

- `crates/luuna-engine-pi`: `any_release_from_the_minimum_on_is_supported`.
- `tools/pi/test/oauth-launch.test.mjs`: the same rule for the OAuth launcher.
- `crates/luuna-tui/tests/setup.rs` (ignored, needs the network): a first-run setup without a source checkout installs the latest Pi release, which answers `--version` with the version npm reports as latest; an older owned Pi is left alone while the daily check is fresh and upgraded to the latest once it is due, with no staging folders left behind.
