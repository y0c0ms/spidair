import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { syncCycleModels } from "../../lib/favorites/cycle.mjs";

function dirWith(text?: string): string {
  const dir = mkdtempSync(join(tmpdir(), "cycle-"));
  if (text !== undefined) writeFileSync(join(dir, "settings.json"), text);
  return dir;
}

const read = (dir: string) => JSON.parse(readFileSync(join(dir, "settings.json"), "utf8"));

test("favourites become the cycle list, sorted, and other settings are kept", () => {
  const dir = dirWith(JSON.stringify({ theme: "spidair-minimal", terminal: { showImages: false } }));
  syncCycleModels(dir, new Set(["opencode-go/glm-5.3", "anthropic-api/claude-opus-5-5"]));
  const s = read(dir);
  assert.deepEqual(s.enabledModels, ["anthropic-api/claude-opus-5-5", "opencode-go/glm-5.3"]);
  assert.equal(s.theme, "spidair-minimal");
  assert.deepEqual(s.terminal, { showImages: false });
});

test("no favourites removes the cycle list, so Ctrl+P walks every model again", () => {
  const dir = dirWith(JSON.stringify({ enabledModels: ["a/b"], theme: "x" }));
  syncCycleModels(dir, new Set());
  const s = read(dir);
  assert.equal("enabledModels" in s, false);
  assert.equal(s.theme, "x");
});

test("a settings file that is not an object is reported and left as it was", () => {
  const dir = dirWith("[1,2,3]");
  assert.throws(() => syncCycleModels(dir, new Set(["a/b"])), /not a JSON object/);
  assert.equal(readFileSync(join(dir, "settings.json"), "utf8"), "[1,2,3]");
});

test("a missing settings file is created with only the cycle list", () => {
  const dir = dirWith();
  syncCycleModels(dir, new Set(["a/b"]));
  assert.deepEqual(read(dir), { enabledModels: ["a/b"] });
});
