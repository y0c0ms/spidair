// Redaction chain on tool_result, in the order the launcher loads it: secret-guard (our extension) first, then pi-redact
// (a package). Pi keeps the patch of each handler and gives it to the next one (runner.js emitToolResult). The fake Pi
// below applies the handlers the same way. Expected behaviour, pinned here:
//   - a known value (OMNIROUTE_API_KEY) and a token shape stay as our labels when they stand alone;
//   - pi-redact re-labels a marker that follows a field key (password=, api_key:, Bearer). That is the known trade-off:
//     the value is still hidden, only the label text changes. No raw value ever leaves the chain;
//   - a second pass changes nothing (no double redaction).
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { install as installSecretGuard } from "../secret-guard/index.ts";
// pi-redact is a plain ESM package with no types. It is loaded by its path under node_modules.
// @ts-expect-error untyped package entry
import piRedact from "../../node_modules/@spences10/pi-redact/dist/index.js";

const SECRET = "FAKE_OMNI_KEY_0001";
const TOKEN = "sk-ant-api03-FAKEFAKEFAKEFAKEFAKE0001";

type Handler = (event: unknown, ctx: unknown) => unknown;

// A fake Pi API that records the handlers of every event, in registration order.
function fakePi() {
  const handlers = new Map<string, Handler[]>();
  const channels = new Map<string, ((data: unknown) => void)[]>();
  const pi = {
    on(name: string, fn: Handler) {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
    events: {
      on(channel: string, fn: (data: unknown) => void) {
        channels.set(channel, [...(channels.get(channel) ?? []), fn]);
        return () => undefined;
      },
      emit(channel: string, data: unknown) {
        for (const fn of channels.get(channel) ?? []) fn(data);
      },
    },
    registerCommand: () => undefined,
    getAllTools: () => [],
  };
  return { pi, handlers };
}

function ctxFor(cwd: string) {
  return {
    cwd,
    hasUI: false,
    signal: undefined,
    ui: { notify: () => undefined, select: async () => undefined },
    abort: () => undefined,
  };
}

// Runs every tool_result handler in order, as Pi does: each patch replaces the content the next handler sees.
function redactResult(handlers: Handler[], text: string, cwd: string): string {
  let content: { type: string; text: string }[] = [{ type: "text", text }];
  for (const fn of handlers) {
    const patch = fn({ toolName: "bash", content, details: undefined, structuredContent: undefined, isError: false }, ctxFor(cwd)) as
      | { content?: { type: string; text: string }[] }
      | undefined;
    if (patch?.content !== undefined) content = patch.content;
  }
  return content.map((part) => part.text).join("\n");
}

function chain() {
  const { pi, handlers } = fakePi();
  const dir = mkdtempSync(join(tmpdir(), "redaction-chain-"));
  // Our guard first, then the package, as bin/spidair.mjs orders them.
  installSecretGuard(pi as unknown as ExtensionAPI, {
    env: { OMNIROUTE_API_KEY: SECRET, PATH: "/usr/bin" },
    home: dir,
    now: () => 0,
    readChain: async () => [],
  });
  (piRedact as (api: unknown) => void)(pi);
  for (const fn of handlers.get("session_start") ?? []) fn({ reason: "startup" }, ctxFor(dir));
  return { dir, results: handlers.get("tool_result") ?? [] };
}

test("a known value and a token shape that stand alone keep our labels", () => {
  const { dir, results } = chain();
  const out = redactResult(results, `key ${SECRET} and token ${TOKEN} done`, dir);
  assert.ok(!out.includes(SECRET), "the known value is gone");
  assert.ok(!out.includes(TOKEN), "the token is gone");
  assert.match(out, /\[REDACTED:OMNIROUTE_API_KEY\]/, "our label for the known value");
  assert.match(out, /\[REDACTED:sk-key-pattern\]/, "our label for the token shape");
});

test("after a field key, pi-redact re-labels the marker, and the value is still hidden", () => {
  const { dir, results } = chain();
  const out = redactResult(results, `OMNIROUTE_API_KEY=${SECRET}`, dir);
  assert.ok(!out.includes(SECRET), "no raw value");
  assert.match(out, /^OMNIROUTE_API_KEY=\[REDACTED:[^\]]+\]$/, "some redaction label stays after the field");
});

test("a second pass over the output changes nothing: no double redaction", () => {
  const { dir, results } = chain();
  const once = redactResult(results, `key ${SECRET} and ${TOKEN}`, dir);
  const twice = redactResult(results, once, dir);
  assert.equal(twice, once);
});
