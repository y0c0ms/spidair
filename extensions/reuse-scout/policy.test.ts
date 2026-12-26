// Policy: DEFAULT_ALLOW matches engine/deny.toml, the deny.toml parser, and the SPDX expression check.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { DEFAULT_ALLOW, licenseAllowed, readDenyAllow } from "./policy.ts";

const denyText = readFileSync(new URL("../../engine/deny.toml", import.meta.url), "utf8");

test("DEFAULT_ALLOW equals the allow list of engine/deny.toml", () => {
  assert.deepEqual([...DEFAULT_ALLOW], readDenyAllow(denyText));
  assert.ok(DEFAULT_ALLOW.includes("Apache-2.0 WITH LLVM-exception"));
});

test("readDenyAllow reads only the [licenses] allow array", () => {
  const text = `[bans]\nallow = ["GPL"]\n[licenses]\nversion = 2\nallow = [\n  "MIT", # comment\n  "ISC",\n]\n[sources]\nallow = ["X"]\n`;
  assert.deepEqual(readDenyAllow(text), ["MIT", "ISC"]);
  assert.deepEqual(readDenyAllow("[bans]\n"), []);
});

const allow = ["MIT", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-3-Clause"];

test("licenseAllowed: undefined and empty are not allowed", () => {
  assert.equal(licenseAllowed(undefined, allow), false);
  assert.equal(licenseAllowed("", allow), false);
  assert.equal(licenseAllowed("   ", allow), false);
});

test("licenseAllowed: a plain allowed id passes, unknown fails", () => {
  assert.equal(licenseAllowed("MIT", allow), true);
  assert.equal(licenseAllowed("GPL-3.0-only", allow), false);
  assert.equal(licenseAllowed("mit", allow), false);
});

test("licenseAllowed: OR passes when any alternative passes", () => {
  assert.equal(licenseAllowed("MIT OR GPL-3.0-only", allow), true);
  assert.equal(licenseAllowed("GPL-3.0-only OR AGPL-3.0-only", allow), false);
});

test("licenseAllowed: AND needs every term", () => {
  assert.equal(licenseAllowed("MIT AND BSD-3-Clause", allow), true);
  assert.equal(licenseAllowed("MIT AND GPL-3.0-only", allow), false);
});

test("licenseAllowed: surrounding parens are stripped", () => {
  assert.equal(licenseAllowed("(MIT OR Apache-2.0)", allow), true);
  assert.equal(licenseAllowed("((GPL-2.0))", allow), false);
  assert.equal(licenseAllowed("()", allow), false);
});

test("licenseAllowed: WITH passes on the full string or on the base id", () => {
  assert.equal(licenseAllowed("Apache-2.0 WITH LLVM-exception", allow), true);
  assert.equal(licenseAllowed("MIT WITH LLVM-exception", allow), true);
  assert.equal(licenseAllowed("GPL-2.0 WITH Classpath-exception-2.0", allow), false);
});

test("licenseAllowed: mixed OR and AND", () => {
  assert.equal(licenseAllowed("GPL-2.0 OR (MIT AND ISC)", allow), false);
  assert.equal(licenseAllowed("GPL-2.0 OR (MIT AND BSD-3-Clause)", allow), true);
});
