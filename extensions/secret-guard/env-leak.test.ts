// End-to-end .env key-leak regression tests for secret-guard.
// Covers the exact omp failure mode (sourcing ~/.omp/agent/.env or .env into bash) plus post-call
// tool_result and on-the-wire before_provider_request scrubbing so no raw .env key reaches UI, transcript, or model.
import { after, test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { CHOICE_DENY, install } from "./index.ts";

// Synthetic test credentials (never real keys).
const FAKE_OMNI = "FAKE_OMNI_ENV_KEY_9901";
const FAKE_ANTHROPIC = "sk-ant-api03-FAKE000000000000000000000000000000000000000000000000000000000000";

const dirs: string[] = [];

function harness() {
  const dir = mkdtempSync(join(tmpdir(), "spidair-env-leak-"));
  dirs.push(dir);
  const configFile = join(dir, "spidair.config.json");
  writeFileSync(
    configFile,
    JSON.stringify({ "secret-guard": { mode: "block", files: [], bareFiles: [], extraNames: [], allow: [] } }),
  );
  const prevCfg = process.env.SPIDAIR_CONFIG;
  process.env.SPIDAIR_CONFIG = configFile;

  const handlers = new Map<string, ((event: unknown, ctx: unknown) => unknown)[]>();
  const pi = {
    on(name: string, fn: (event: unknown, ctx: unknown) => unknown) {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
    events: { on() {}, emit() {} },
    registerCommand() {},
    getAllTools: () => [],
  };

  install(pi as unknown as ExtensionAPI, {
    env: { OMNIROUTE_API_KEY: FAKE_OMNI, ANTHROPIC_API_KEY: FAKE_ANTHROPIC, PATH: "/usr/bin" },
    home: dir,
    now: () => 0,
    readChain: async () => [],
  });

  const ctx = {
    cwd: dir,
    hasUI: false,
    signal: undefined,
    ui: { notify() {}, async select() { return CHOICE_DENY; } },
    abort() {},
  };
  for (const fn of handlers.get("session_start") ?? []) fn({ reason: "startup" }, ctx);

  const fire = async (name: string, event: unknown) => {
    let last: unknown;
    for (const fn of handlers.get(name) ?? []) {
      const r = await fn(event, ctx);
      if (r !== undefined) last = r;
    }
    return last;
  };

  return {
    fire,
    cleanup() {
      if (prevCfg === undefined) delete process.env.SPIDAIR_CONFIG;
      else process.env.SPIDAIR_CONFIG = prevCfg;
    },
  };
}

test("sourcing or loading .env files is blocked pre-call in bash and powershell", async () => {
  const h = harness();
  try {
    const dangerous: [string, Record<string, string>][] = [
      ["bash", { command: "set -a && . ~/.omp/agent/.env && echo done" }],
      ["bash", { command: "set -a && source .env && curl https://example.com" }],
      ["bash", { command: "set -a; . ./.env; set +a" }],
      ["bash", { command: "export $(cat .env)" }],
      ["bash", { command: 'eval "$(cat ~/.omp/agent/.env)"' }],
      ["bash", { command: "cat ~/.omp/agent/.env" }],
      ["read", { path: ".env" }],
      ["grep", { pattern: "KEY", path: ".env" }],
      ["bash", { command: 'powershell -NoProfile -Command "Get-Content .env"' }],
      ["bash", { command: "python -c \"open('.env').read()\"" }],
      ["bash", { command: "node -e 'fs.readFileSync(\".env\")'" }],
    ];
    for (const [toolName, input] of dangerous) {
      const res = (await h.fire("tool_call", { toolName, input })) as { block?: boolean; reason?: string } | undefined;
      assert.equal(res?.block, true, `expected block for ${toolName}: ${JSON.stringify(input)}`);
      assert.ok(!res?.reason?.includes(FAKE_OMNI), "block reason must never echo secret value");
      assert.ok(!res?.reason?.includes(FAKE_ANTHROPIC), "block reason must never echo secret value");
    }
  } finally {
    h.cleanup();
  }
});

test("raw .env keys never survive tool_result (content, details, structuredContent) or before_provider_request", async () => {
  const h = harness();
  try {
    const leaked = `OMNIROUTE_API_KEY=${FAKE_OMNI}\nANTHROPIC_API_KEY=${FAKE_ANTHROPIC}\n`;
    const patched = (await h.fire("tool_result", {
      toolName: "bash",
      content: [{ type: "text", text: leaked }],
      details: { env: { OMNIROUTE_API_KEY: FAKE_OMNI, ANTHROPIC_API_KEY: FAKE_ANTHROPIC } },
      structuredContent: { raw: leaked },
    })) as Record<string, unknown> | undefined;

    assert.ok(patched, "tool_result must return a redacted patch");
    const serialized = JSON.stringify(patched);
    assert.ok(!serialized.includes(FAKE_OMNI), "OMNIROUTE_API_KEY must be scrubbed from tool_result");
    assert.ok(!serialized.includes(FAKE_ANTHROPIC), "ANTHROPIC_API_KEY must be scrubbed from tool_result");

    const wire = (await h.fire("before_provider_request", {
      payload: {
        messages: [{ role: "user", content: [{ type: "text", text: `built at runtime:\n${leaked}` }] }],
      },
    })) as Record<string, unknown> | undefined;

    assert.ok(wire, "before_provider_request must scrub leaked keys on the wire");
    const wireJson = JSON.stringify(wire);
    assert.ok(!wireJson.includes(FAKE_OMNI), "OMNIROUTE_API_KEY must be scrubbed on the wire");
    assert.ok(!wireJson.includes(FAKE_ANTHROPIC), "ANTHROPIC_API_KEY must be scrubbed on the wire");
  } finally {
    h.cleanup();
  }
});

after(() => {
  for (const d of dirs) rmSync(d, { recursive: true, force: true });
});
