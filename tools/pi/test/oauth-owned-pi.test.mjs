// ADR 0080: Luuna's own Pi runs through the OAuth launcher when an OpenAI
// OAuth login file is configured. Luuna writes this launcher, byte for byte,
// to <private>/tools/pi-oauth/ and points --luuna-pi-root at the package it
// installed in <private>/tools/pi/node_modules. Synthetic packages only: no
// auth file is created or read.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const launcher = fileURLToPath(new URL("../oauth-launch.mjs", import.meta.url));

function ownedPi(t, manifest) {
  const base = mkdtempSync(join(tmpdir(), "luuna-owned-pi-"));
  t.after(() => rmSync(base, { recursive: true, force: true }));
  const root = join(base, "tools", "pi", "node_modules", "@earendil-works", "pi-coding-agent");
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "package.json"), JSON.stringify(manifest));
  // The login file is never created: --version must not read it.
  return { root, auth: join(base, "missing-openai-login.json") };
}

function launch(auth, root) {
  return spawnSync(process.execPath, [launcher, "--luuna-auth-file", auth, "--luuna-pi-root", root, "--version"], {
    encoding: "utf8",
  });
}

test("the launcher answers --version for Luuna's own Pi without reading the login file", (t) => {
  const { root, auth } = ownedPi(t, { name: "@earendil-works/pi-coding-agent", version: "1.7.0" });
  const result = launch(auth, root);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout.trim(), "1.7.0");
});

test("an older Pi, another package or a relative root is refused", (t) => {
  const older = ownedPi(t, { name: "@earendil-works/pi-coding-agent", version: "1.2.9" });
  const other = ownedPi(t, { name: "pi-coding-agent-lookalike", version: "1.7.0" });
  for (const [auth, root] of [
    [older.auth, older.root],
    [other.auth, other.root],
    [older.auth, join("tools", "pi", "node_modules", "@earendil-works", "pi-coding-agent")],
  ]) {
    const result = launch(auth, root);
    assert.notEqual(result.status, 0, root);
    assert.equal(result.stdout, "");
    assert.match(result.stderr, /Luuna OAuth worker unavailable/);
  }
});
