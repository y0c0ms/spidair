import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { loadConfig, saveConfigValue, userConfigPath } from "./config.ts";

// Every test points both files at temp paths, so none reads or writes the real home.
function setFiles(repo: string, user: string): void {
  process.env.SPIDAIR_CONFIG = repo;
  process.env.SPIDAIR_USER_SETTINGS = user;
}

function tmpFile(name: string, body?: unknown): string {
  const f = join(mkdtempSync(join(tmpdir(), "spidair-config-")), name);
  if (body !== undefined) writeFileSync(f, typeof body === "string" ? body : JSON.stringify(body));
  return f;
}

test("defaults are used when both files are missing", () => {
  setFiles(join(tmpdir(), "does-not-exist-repo.json"), join(tmpdir(), "does-not-exist-user.json"));
  assert.deepEqual(loadConfig("x", { a: 1 }), { a: 1 });
});

test("the namespace overrides defaults", () => {
  setFiles(tmpFile("c.json", { x: { a: 2 }, y: { a: 9 } }), join(tmpdir(), "does-not-exist-user.json"));
  assert.deepEqual(loadConfig("x", { a: 1, b: 3 }), { a: 2, b: 3 });
});

test("the user settings file wins over the repo config, key by key", () => {
  const repo = tmpFile("repo.json", { x: { a: 2, b: 2 } });
  const user = tmpFile("user.json", { x: { b: 7 } });
  setFiles(repo, user);
  assert.deepEqual(loadConfig("x", { a: 1, b: 1, c: 1 }), { a: 2, b: 7, c: 1 });
});

test("loadConfig returns the user value when only the user file has the key", () => {
  setFiles(tmpFile("repo.json", {}), tmpFile("user.json", { x: { mode: "lead" } }));
  assert.deepEqual(loadConfig("x", { mode: "flat" }), { mode: "lead" });
});

test("a user settings file that is not valid JSON is ignored, not fatal", () => {
  setFiles(tmpFile("repo.json", { x: { a: 2 } }), tmpFile("user.json", "{ broken"));
  assert.deepEqual(loadConfig("x", { a: 1 }), { a: 2 });
});

test("the user settings path follows SPIDAIR_USER_SETTINGS", () => {
  process.env.SPIDAIR_USER_SETTINGS = "/x/u.json";
  assert.equal(userConfigPath(), "/x/u.json");
  delete process.env.SPIDAIR_USER_SETTINGS;
  assert.match(userConfigPath(), /user-settings\.json$/);
});

test("saveConfigValue into the user file leaves the repo config byte-for-byte unchanged", () => {
  const repoText = JSON.stringify({ x: { a: 2 } }, null, 2) + "\n";
  const repo = tmpFile("repo.json", repoText);
  const user = tmpFile("user.json");
  setFiles(repo, user);
  saveConfigValue("x", "a", 5, userConfigPath());
  assert.equal(readFileSync(repo, "utf8"), repoText);
  assert.deepEqual(JSON.parse(readFileSync(user, "utf8")), { x: { a: 5 } });
  assert.deepEqual(loadConfig("x", { a: 1 }), { a: 5 });
});
