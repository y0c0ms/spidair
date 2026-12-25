import { test, beforeEach, afterEach } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { applyToPayload, createLadder, isHeadless, isVerifyPayload, newState, onVerify, resolveEnabled } from "./ladder.ts";
import { install, ENTRY, VERIFY_CHANNEL } from "./index.ts";
import { collectRows, type SettingRow } from "../_shared/settings-page.ts";

// ---- enablement precedence (pure) ----

test("resolveEnabled: no saved value follows the profile, on only in headless", () => {
  assert.equal(resolveEnabled(undefined, "headless", undefined), true);
  assert.equal(resolveEnabled(undefined, "interactive", undefined), false);
  assert.equal(resolveEnabled(undefined, undefined, undefined), false);
  assert.equal(resolveEnabled(undefined, "auto", undefined), false);
});

test("resolveEnabled: a saved value beats the profile default, both ways", () => {
  assert.equal(resolveEnabled(false, "headless", undefined), false);
  assert.equal(resolveEnabled(true, "interactive", undefined), true);
});

test("resolveEnabled: env 0 and 1 beat the saved value and the profile", () => {
  assert.equal(resolveEnabled(true, "interactive", "0"), false);
  assert.equal(resolveEnabled(undefined, "headless", "0"), false);
  assert.equal(resolveEnabled(false, "interactive", "1"), true);
  assert.equal(resolveEnabled(undefined, "interactive", "1"), true);
});

test("resolveEnabled: other env values are ignored", () => {
  assert.equal(resolveEnabled(undefined, "headless", "yes"), true);
  assert.equal(resolveEnabled(undefined, "interactive", ""), false);
  assert.equal(resolveEnabled(true, "interactive", "true"), true);
});

// ---- state machine and payload (pure) ----

test("onVerify: ok true never switches", () => {
  const r = onVerify(newState(), true);
  assert.equal(r.switched, false);
  assert.equal(r.state.level, "low");
});

test("onVerify: the first failure switches low to medium once", () => {
  const r = onVerify(newState(), false);
  assert.equal(r.switched, true);
  assert.deepEqual(r.state, { level: "medium", switched: true });
});

test("onVerify: no switch after the switch, on failure or success", () => {
  const after = onVerify(newState(), false).state;
  assert.equal(onVerify(after, false).switched, false);
  assert.equal(onVerify(after, true).switched, false);
  assert.equal(onVerify(after, false).state.level, "medium");
});

test("isVerifyPayload: needs a boolean ok", () => {
  assert.equal(isVerifyPayload({ ok: false, exitCode: 1, command: "pytest" }), true);
  assert.equal(isVerifyPayload({ ok: true }), true);
  assert.equal(isVerifyPayload({ ok: "false" }), false);
  assert.equal(isVerifyPayload({ exitCode: 1 }), false);
  assert.equal(isVerifyPayload(null), false);
  assert.equal(isVerifyPayload("ok"), false);
});

test("applyToPayload: rewrites reasoning_effort only, keeps the rest, does not mutate the input", () => {
  const input = { model: "inkling-2-mini", reasoning_effort: "medium", messages: [1] };
  const out = applyToPayload(input, "low");
  assert.deepEqual(out, { model: "inkling-2-mini", reasoning_effort: "low", messages: [1] });
  assert.equal(input.reasoning_effort, "medium");
});

test("applyToPayload: no change when reasoning_effort is absent", () => {
  assert.equal(applyToPayload({ model: "x", messages: [] }, "low"), undefined);
  assert.equal(applyToPayload({ model: "x", reasoning_effort: undefined }, "low"), undefined);
  assert.equal(applyToPayload({ model: "x", reasoning_effort: 1 }, "low"), undefined);
});

test("applyToPayload: no change when the value already matches, and for non-objects", () => {
  assert.equal(applyToPayload({ reasoning_effort: "low" }, "low"), undefined);
  assert.equal(applyToPayload(null, "low"), undefined);
  assert.equal(applyToPayload([], "low"), undefined);
  assert.equal(applyToPayload("body", "low"), undefined);
});

test("controller: disabled means no change at all", () => {
  let switches = 0;
  const ladder = createLadder(() => {
    switches += 1;
  });
  assert.equal(ladder.verify(false), false);
  assert.equal(ladder.level(), "low");
  assert.equal(ladder.payload({ reasoning_effort: "medium" }), undefined);
  assert.equal(switches, 0);
});

test("controller: enabled, one switch on the first failure, reset starts a new session", () => {
  const seen: unknown[] = [];
  const ladder = createLadder((info) => seen.push(info));
  ladder.setEnabled(true);
  assert.equal(ladder.verify(true), false);
  assert.equal(ladder.verify(false), true);
  assert.equal(ladder.verify(false), false);
  assert.equal(ladder.level(), "medium");
  assert.deepEqual(seen, [{ from: "low", to: "medium" }]);
  assert.deepEqual(ladder.payload({ reasoning_effort: "low" }), { reasoning_effort: "medium" });

  ladder.reset();
  assert.equal(ladder.level(), "low");
  assert.equal(ladder.verify(false), true);
  assert.equal(seen.length, 2);
});

// ---- install wiring (fake Pi) ----

type Handler = (event: unknown, ctx: FakeCtx) => unknown;
interface FakeCtx {
  ui: { notify(message: string, type?: string): void };
  notes: string[];
  hasUI?: boolean;
}

function makeHarness() {
  const handlers = new Map<string, Handler[]>();
  const busHandlers = new Map<string, ((data: unknown) => void)[]>();
  const entries: { type: string; data: unknown }[] = [];
  const pi = {
    on(name: string, fn: Handler) {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
    events: {
      on(channel: string, fn: (data: unknown) => void) {
        busHandlers.set(channel, [...(busHandlers.get(channel) ?? []), fn]);
      },
      emit() {},
    },
    appendEntry(type: string, data: unknown) {
      entries.push({ type, data });
    },
  };
  const api = pi as unknown as ExtensionAPI;
  return {
    api,
    entries,
    publish(channel: string, data: unknown) {
      for (const fn of busHandlers.get(channel) ?? []) fn(data);
    },
    fire(name: string, event: unknown, ctx: FakeCtx): unknown {
      let out: unknown;
      for (const fn of handlers.get(name) ?? []) {
        const r = fn(event, ctx);
        if (r !== undefined) out = r;
      }
      return out;
    },
    rows(): SettingRow[] {
      return collectRows();
    },
  };
}

function fakeCtx(hasUI?: boolean): FakeCtx {
  const notes: string[] = [];
  return { ui: { notify: (message: string) => void notes.push(message) }, notes, hasUI };
}

function writeHeadlessDefault(value: unknown): void {
  writeFileSync(join(dir, "config.json"), JSON.stringify({ effortLadder: { headlessDefault: value } }));
}

const request = (effort: string) => ({ model: "inkling-2-mini", reasoning_effort: effort, messages: [] });

let dir = "";
let savedConfig: string | undefined;

beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), "effort-ladder-"));
  savedConfig = process.env.SPIDAIR_CONFIG;
  process.env.SPIDAIR_CONFIG = join(dir, "config.json");
});

afterEach(() => {
  if (savedConfig === undefined) delete process.env.SPIDAIR_CONFIG;
  else process.env.SPIDAIR_CONFIG = savedConfig;
  rmSync(dir, { recursive: true, force: true });
});

function writeConfig(enabled: boolean): void {
  writeFileSync(join(dir, "config.json"), JSON.stringify({ effortLadder: { enabled } }));
}

test("install: interactive by default, the payload is never changed", () => {
  const h = makeHarness();
  install(h.api, { SPIDAIR_PROFILE: "interactive" });
  const ctx = fakeCtx();
  h.fire("session_start", { reason: "startup" }, ctx);
  h.publish(VERIFY_CHANNEL, { ok: false, exitCode: 1, command: "pytest" });
  assert.equal(h.fire("before_provider_request", { payload: request("medium") }, ctx), undefined);
  assert.equal(h.entries.length, 0);
  assert.equal(ctx.notes.length, 0);
});

test("install: headless by default, first request low, a failed verify switches once, recorded and notified", () => {
  const h = makeHarness();
  install(h.api, { SPIDAIR_PROFILE: "headless" });
  const ctx = fakeCtx();
  h.fire("session_start", { reason: "startup" }, ctx);
  assert.deepEqual(h.fire("before_provider_request", { payload: request("medium") }, ctx), request("low"));

  h.publish(VERIFY_CHANNEL, { ok: true, exitCode: 0, command: "pytest" });
  assert.equal(h.entries.length, 0);
  assert.deepEqual(h.fire("before_provider_request", { payload: request("medium") }, ctx), request("low"));

  h.publish(VERIFY_CHANNEL, { ok: false, exitCode: 1, command: "pytest" });
  h.publish(VERIFY_CHANNEL, { ok: false, exitCode: 1, command: "pytest" });
  assert.deepEqual(h.entries, [{ type: ENTRY, data: { from: "low", to: "medium", reason: "verify-failed" } }]);
  assert.equal(ctx.notes.length, 1);
  assert.deepEqual(h.fire("before_provider_request", { payload: request("low") }, ctx), request("medium"));
});

test("install: a saved true turns the ladder on in interactive", () => {
  writeConfig(true);
  const h = makeHarness();
  install(h.api, { SPIDAIR_PROFILE: "interactive" });
  const ctx = fakeCtx();
  h.fire("session_start", { reason: "startup" }, ctx);
  assert.deepEqual(h.fire("before_provider_request", { payload: request("medium") }, ctx), request("low"));
});

test("install: a saved false turns the ladder off in headless", () => {
  writeConfig(false);
  const h = makeHarness();
  install(h.api, { SPIDAIR_PROFILE: "headless" });
  const ctx = fakeCtx();
  h.fire("session_start", { reason: "startup" }, ctx);
  h.publish(VERIFY_CHANNEL, { ok: false, exitCode: 1, command: "pytest" });
  assert.equal(h.fire("before_provider_request", { payload: request("medium") }, ctx), undefined);
  assert.equal(h.entries.length, 0);
});

test("install: a new session resets the state", () => {
  const h = makeHarness();
  install(h.api, { SPIDAIR_PROFILE: "headless" });
  const ctx = fakeCtx();
  h.fire("session_start", { reason: "startup" }, ctx);
  h.publish(VERIFY_CHANNEL, { ok: false, exitCode: 1, command: "pytest" });
  h.fire("session_start", { reason: "new" }, ctx);
  assert.deepEqual(h.fire("before_provider_request", { payload: request("medium") }, ctx), request("low"));
  h.publish(VERIFY_CHANNEL, { ok: false, exitCode: 1, command: "pytest" });
  assert.equal(h.entries.length, 2);
});

test("install: no change when reasoning_effort is absent from the payload", () => {
  const h = makeHarness();
  install(h.api, { SPIDAIR_PROFILE: "headless" });
  const ctx = fakeCtx();
  h.fire("session_start", { reason: "startup" }, ctx);
  const payload = { model: "inkling-2-mini", messages: [] };
  assert.equal(h.fire("before_provider_request", { payload }, ctx), undefined);
});

test("install: env SPIDAIR_EFFORT_LADDER=0 beats headless and a saved true", () => {
  writeConfig(true);
  const h = makeHarness();
  install(h.api, { SPIDAIR_PROFILE: "headless", SPIDAIR_EFFORT_LADDER: "0" });
  const ctx = fakeCtx();
  h.fire("session_start", { reason: "startup" }, ctx);
  h.publish(VERIFY_CHANNEL, { ok: false, exitCode: 1, command: "pytest" });
  assert.equal(h.fire("before_provider_request", { payload: request("medium") }, ctx), undefined);
  assert.equal(h.entries.length, 0);
});

test("install: env SPIDAIR_EFFORT_LADDER=1 beats interactive and a saved false", () => {
  writeConfig(false);
  const h = makeHarness();
  install(h.api, { SPIDAIR_PROFILE: "interactive", SPIDAIR_EFFORT_LADDER: "1" });
  const ctx = fakeCtx();
  h.fire("session_start", { reason: "startup" }, ctx);
  assert.deepEqual(h.fire("before_provider_request", { payload: request("medium") }, ctx), request("low"));
});

test("settings row: help says on in headless, off in interactive, overridable", () => {
  const h = makeHarness();
  install(h.api, { SPIDAIR_PROFILE: "interactive", SPIDAIR_EFFORT_LADDER: "1" });
  const row = h.rows().find((r) => r.id === "effortLadder.enabled");
  assert.ok(row);
  assert.equal(row.kind, "toggle");
  assert.match(row.help, /on in headless, off in interactive/i);
  assert.match(row.help, /SPIDAIR_EFFORT_LADDER=1 or 0 overrides both/);
  assert.deepEqual(row.save, { namespace: "effortLadder", key: "enabled" });
  assert.equal(row.value(), false);
  assert.equal(row.warn?.(true), "SPIDAIR_EFFORT_LADDER=1 overrides this setting");
  row.set(true);
  assert.equal(row.value(), true);
});

test("settings row: shows the profile default in headless", () => {
  const h = makeHarness();
  install(h.api, { SPIDAIR_PROFILE: "headless" });
  const row = h.rows().find((r) => r.id === "effortLadder.enabled");
  assert.ok(row);
  assert.equal(row.value(), true);
  assert.equal(row.warn?.(true), undefined);
});

// ---- headlessDefault (effortLadder.headlessDefault) ----

test("resolveEnabled: headlessDefault on turns the ladder on for a headless run with no profile", () => {
  assert.equal(resolveEnabled(undefined, undefined, undefined, { headlessDefault: true, hasUI: false }), true);
  assert.equal(resolveEnabled(undefined, "interactive", undefined, { headlessDefault: true, hasUI: false }), true);
});

test("resolveEnabled: headlessDefault changes nothing for interactive runs", () => {
  assert.equal(resolveEnabled(undefined, "interactive", undefined, { headlessDefault: true, hasUI: true }), false);
  assert.equal(resolveEnabled(undefined, undefined, undefined, { headlessDefault: true, hasUI: true }), false);
});

test("resolveEnabled: headlessDefault off keeps the profile-only default", () => {
  assert.equal(resolveEnabled(undefined, undefined, undefined, { headlessDefault: false, hasUI: false }), false);
  assert.equal(resolveEnabled(undefined, "interactive", undefined, { headlessDefault: false, hasUI: false }), false);
  assert.equal(resolveEnabled(undefined, "headless", undefined, { headlessDefault: false, hasUI: true }), true);
});

test("resolveEnabled: a saved value and env still win over headlessDefault", () => {
  assert.equal(resolveEnabled(false, undefined, undefined, { headlessDefault: true, hasUI: false }), false);
  assert.equal(resolveEnabled(undefined, undefined, "0", { headlessDefault: true, hasUI: false }), false);
  assert.equal(resolveEnabled(true, undefined, undefined, { headlessDefault: true, hasUI: true }), true);
});

test("isHeadless: the headless profile or no UI", () => {
  assert.equal(isHeadless("headless", true), true);
  assert.equal(isHeadless(undefined, false), true);
  assert.equal(isHeadless("interactive", true), false);
});

test("install: headlessDefault on, no profile, no UI: ladder on, first request low", () => {
  writeHeadlessDefault(true);
  const h = makeHarness();
  install(h.api, {});
  const ctx = fakeCtx(false);
  h.fire("session_start", { reason: "startup" }, ctx);
  assert.deepEqual(h.fire("before_provider_request", { payload: request("medium") }, ctx), request("low"));
  h.publish(VERIFY_CHANNEL, { ok: false, exitCode: 1, command: "pytest" });
  assert.deepEqual(h.fire("before_provider_request", { payload: request("low") }, ctx), request("medium"));
});

test("install: headlessDefault on, headless profile: ladder on", () => {
  writeHeadlessDefault(true);
  const h = makeHarness();
  install(h.api, { SPIDAIR_PROFILE: "headless" });
  const ctx = fakeCtx(true);
  h.fire("session_start", { reason: "startup" }, ctx);
  assert.deepEqual(h.fire("before_provider_request", { payload: request("medium") }, ctx), request("low"));
});

test("install: headlessDefault on, interactive with UI: ladder stays off", () => {
  writeHeadlessDefault(true);
  const h = makeHarness();
  install(h.api, { SPIDAIR_PROFILE: "interactive" });
  const ctx = fakeCtx(true);
  h.fire("session_start", { reason: "startup" }, ctx);
  h.publish(VERIFY_CHANNEL, { ok: false, exitCode: 1, command: "pytest" });
  assert.equal(h.fire("before_provider_request", { payload: request("medium") }, ctx), undefined);
  assert.equal(h.entries.length, 0);
});

test("install: headlessDefault off, no profile, no UI: ladder stays off, as today", () => {
  writeHeadlessDefault(false);
  const h = makeHarness();
  install(h.api, {});
  const ctx = fakeCtx(false);
  h.fire("session_start", { reason: "startup" }, ctx);
  h.publish(VERIFY_CHANNEL, { ok: false, exitCode: 1, command: "pytest" });
  assert.equal(h.fire("before_provider_request", { payload: request("medium") }, ctx), undefined);
  assert.equal(h.entries.length, 0);
});

test("install: headlessDefault on, no UI, saved false: ladder off", () => {
  writeHeadlessDefault(true);
  writeConfig(false);
  const h = makeHarness();
  install(h.api, {});
  const ctx = fakeCtx(false);
  h.fire("session_start", { reason: "startup" }, ctx);
  assert.equal(h.fire("before_provider_request", { payload: request("medium") }, ctx), undefined);
});

test("settings row: shows on for a headless no-UI run when headlessDefault is on", () => {
  writeHeadlessDefault(true);
  const h = makeHarness();
  install(h.api, {});
  h.fire("session_start", { reason: "startup" }, fakeCtx(false));
  const row = h.rows().find((r) => r.id === "effortLadder.enabled");
  assert.ok(row);
  assert.equal(row.value(), true);
});
