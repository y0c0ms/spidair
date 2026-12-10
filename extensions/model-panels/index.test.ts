import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import extension from "./index.ts";

// Runs the extension with a fake ExtensionAPI and a spidair config file, then fires session_start.
function runWithConfig(contents: string | undefined) {
  const dir = mkdtempSync(join(tmpdir(), "model-panels-"));
  const file = join(dir, "config.json");
  if (contents !== undefined) writeFileSync(file, contents);
  const previous = process.env.SPIDAIR_CONFIG;
  process.env.SPIDAIR_CONFIG = file;
  try {
    const handlers: ((event: unknown, ctx: unknown) => void)[] = [];
    const registered: { name: string; config: unknown }[] = [];
    const pi = {
      on(name: string, handler: (event: unknown, ctx: unknown) => void) {
        if (name === "session_start") handlers.push(handler);
      },
      registerProvider(name: string, config: unknown) {
        registered.push({ name, config });
      },
    };
    extension(pi as unknown as ExtensionAPI);
    const notices: string[] = [];
    const ctx = { hasUI: true, ui: { notify: (message: string) => notices.push(message) } };
    for (const h of handlers) h({ reason: "startup" }, ctx);
    return { registered, notices, file };
  } finally {
    if (previous === undefined) delete process.env.SPIDAIR_CONFIG;
    else process.env.SPIDAIR_CONFIG = previous;
  }
}

test("session start with no saved llama-swap registers nothing", () => {
  const { registered, notices } = runWithConfig(undefined);
  assert.equal(registered.length, 0);
  assert.equal(notices.length, 0);
});

test("session start with a saved llama-swap registers the provider on its /v1 root, no key needed", () => {
  const saved = JSON.stringify({ "llama-swap": { baseUrl: "http://127.0.0.1:8080", models: ["qwen", "inkling"] } });
  const { registered } = runWithConfig(saved);
  assert.equal(registered.length, 1);
  assert.equal(registered[0].name, "llama-swap");
  const config = registered[0].config as { baseUrl: string; api: string; apiKey: string; models: { id: string }[] };
  assert.equal(config.baseUrl, "http://127.0.0.1:8080/v1");
  assert.equal(config.api, "openai-completions");
  assert.equal(config.apiKey, "none");
  assert.deepEqual(config.models.map((m) => m.id), ["qwen", "inkling"]);
});

test("a saved entry with no models registers nothing", () => {
  const { registered } = runWithConfig(JSON.stringify({ "llama-swap": { baseUrl: "http://127.0.0.1:8080", models: [] } }));
  assert.equal(registered.length, 0);
});

test("a broken spidair config is reported and left as it is", () => {
  const { registered, notices, file } = runWithConfig("{ broken");
  assert.equal(registered.length, 0);
  assert.ok(notices[0].includes("not valid JSON"), notices.join("|"));
  assert.equal(readFileSync(file, "utf8"), "{ broken");
});
