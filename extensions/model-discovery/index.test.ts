import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { discoveryProviders, readCachedModels, storedApiKey, writeCachedModels } from "./index.ts";

function catalogWith(providers: Record<string, unknown>): string {
  const dir = mkdtempSync(join(tmpdir(), "disc-catalog-"));
  const file = join(dir, "model-profiles.json");
  writeFileSync(file, JSON.stringify({ providers, profiles: [] }));
  return file;
}

test("only providers marked discovery are listed, with their endpoint and whether they take a key", () => {
  const file = catalogWith({
    anthropic: { builtin: true },
    omniroute: { baseUrl: "http://127.0.0.1:8000/v1", api: "openai-completions", apiKeyEnv: "OMNIROUTE_API_KEY", discovery: true },
    "llama-swap": { baseUrl: "http://198.51.100.3:11435/v1", api: "openai-completions", apiKey: "none" },
  });
  assert.deepEqual(discoveryProviders(file), [{ name: "omniroute", baseUrl: "http://127.0.0.1:8000/v1", scope: "all", keep: [], overrides: {} }]);
});

test("combo scope keeps the gateway's combos (bare ids) plus the listed models, with overrides applied", async () => {
  const { scoped } = await import("./index.ts");
  const m = (id: string) => ({ id, name: id, reasoning: false, input: ["text" as const], contextWindow: 1, maxTokens: 1, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } });
  const out = scoped({ name: "omniroute", baseUrl: "x", scope: "combos", keep: ["claude/claude-haiku-5-5"], overrides: { "opus-latest": { reasoning: true } } }, [
    m("opus-latest"),
    m("cc/claude-opus-5-5"),
    m("claude/claude-haiku-5-5"),
  ]);
  assert.deepEqual(out.map((x) => x.id), ["opus-latest", "claude/claude-haiku-5-5"]);
  assert.equal(out[0].reasoning, true);
});

test("a catalog with no discovery providers registers nothing", () => {
  assert.deepEqual(discoveryProviders(catalogWith({ "llama-swap": { baseUrl: "http://x/v1" } })), []);
});

test("the key comes from auth.json only for an api_key entry; oauth or a missing file gives none", () => {
  const dir = mkdtempSync(join(tmpdir(), "disc-auth-"));
  assert.equal(storedApiKey(dir, "omniroute"), undefined, "no auth.json yet");
  writeFileSync(join(dir, "auth.json"), JSON.stringify({ omniroute: { type: "api_key", key: "k-test" }, other: { type: "oauth" } }));
  assert.equal(storedApiKey(dir, "omniroute"), "k-test");
  assert.equal(storedApiKey(dir, "other"), undefined);
  assert.equal(storedApiKey(undefined, "omniroute"), undefined);
});

test("cached models round-trip per provider and ignore mismatched baseUrl or empty lists", () => {
  const dir = mkdtempSync(join(tmpdir(), "disc-cache-"));
  assert.equal(readCachedModels(dir, "omniroute", "http://127.0.0.1:8000/v1"), undefined);
  const models = [
    { id: "m1", name: "m1", reasoning: false, input: ["text" as const], contextWindow: 128000, maxTokens: 16384, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } },
  ];
  writeCachedModels(dir, "omniroute", "http://127.0.0.1:8000/v1", models);
  assert.deepEqual(readCachedModels(dir, "omniroute", "http://127.0.0.1:8000/v1"), models);
  assert.equal(readCachedModels(dir, "omniroute", "http://other:8000/v1"), undefined, "baseUrl change invalidates cache");
  assert.equal(readCachedModels(undefined, "omniroute", "http://127.0.0.1:8000/v1"), undefined);
});
