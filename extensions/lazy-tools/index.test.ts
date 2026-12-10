import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { collectRows, registeredOwners, type SettingRow } from "../_shared/settings-page.ts";
import { ENABLE_ENTRY, ENABLE_TOOL, install, type BranchEntry } from "./index.ts";

const CORE = ["read", "bash", "edit", "write"];
// A model with native mid-conversation tool changes (Claude 5.x). These tests are the native path: no use_tool.
const NATIVE_MODEL = { api: "anthropic-messages", compat: { supportsMidConvoSystemMessages: true, supportsMidConvoToolChanges: true } };
const ALL_DORMANT = ["subagent", "bg_wait", "subagent_supervisor", "contact_supervisor", "subagents_enable", "web_enable", "web_search", "fetch_content", "get_search_content", "source_check", "mcp", "vcc_recall", "describe_image"];

interface Tool {
  name: string;
  defaultActive?: boolean;
  execute(toolCallId: string, params: unknown): Promise<{ content: { text: string }[] }>;
}

function fakePi(initial: string[], entries: BranchEntry[] = [], model: unknown = NATIVE_MODEL) {
  const active = [...initial];
  const handlers = new Map<string, ((event: unknown, ctx: unknown) => unknown)[]>();
  const sets: string[][] = [];
  const registered: string[] = [];
  const defs = new Map<string, Tool>();
  const ctx = { model, sessionManager: { getBranch: () => [...entries] } };
  const api = {
    on(name: string, fn: (event: unknown, ctx: unknown) => unknown) {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
    getActiveTools: () => [...active],
    getAllTools: () => [...new Set([...initial, ...registered])].map((name) => ({ name })),
    setActiveTools(names: string[]) {
      sets.push([...names]);
      active.splice(0, active.length, ...names);
    },
    registerTool(def: Tool) {
      registered.push(def.name);
      defs.set(def.name, def);
    },
    appendEntry(customType: string, data: unknown) {
      entries.push({ type: "custom", customType, data });
    },
  };
  return {
    pi: api as unknown as ExtensionAPI,
    active: () => [...active],
    sets,
    registered,
    handlers,
    entries,
    fire(name: string, event: unknown) {
      for (const fn of handlers.get(name) ?? []) fn(event, ctx);
    },
    request(event: unknown): unknown {
      for (const fn of handlers.get("before_provider_request") ?? []) {
        const out = fn(event, ctx);
        if (out !== undefined) return out;
      }
      return undefined;
    },
    tool(name: string): Tool {
      const def = defs.get(name);
      assert.ok(def, `${name} is registered`);
      return def;
    },
    rows(): SettingRow[] {
      return collectRows();
    },
  };
}

// The tool names a model call would declare: the active set after the provider hook has dropped dormant tools.
function declared(f: { active(): string[]; request(event: unknown): unknown }): string[] {
  const payload = { tools: f.active().map((name) => ({ name })) };
  const out = f.request({ payload }) as { tools: { name: string }[] } | undefined;
  return (out?.tools ?? payload.tools).map((tool) => tool.name);
}

function withConfig(json: string): void {
  const dir = mkdtempSync(join(tmpdir(), "lazy-tools-"));
  const path = join(dir, "config.json");
  writeFileSync(path, json);
  process.env.SPIDAIR_CONFIG = path;
}

const start = { messageType: "user", prompt: "Hello." };
const turn = (prompt: string) => ({ messageType: "user", prompt });

test("first prompt keeps core and tool_search, drops dormant tools", () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT, "voice_speak"]);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", start);
  assert.deepEqual(f.active().sort(), ["bash", "edit", "enable_tools", "read", "tool_search", "voice_speak", "write"].sort());
});

test("a trigger at session start activates only its bundle", () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT]);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", turn("Search the web for the current LTS and cite the source."));
  assert.ok(f.active().includes("web_search"));
  assert.ok(f.active().includes("fetch_content"));
  assert.ok(!f.active().includes("subagent"));
  assert.ok(!f.active().includes("mcp"));
});

test("no change to the active set in the middle of a session", () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT]);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", turn("Hello."));
  const calls = f.sets.length;
  f.fire("before_agent_start", turn("Use a subagent to review this diff."));
  f.fire("before_agent_start", turn("Connect to the GitHub MCP server."));
  assert.equal(f.sets.length, calls, "setActiveTools must not run between ordinary turns");
});

test("the first prompt after a compaction rebuilds the set", () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT]);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", turn("Hello."));
  f.fire("session_compact", {});
  f.fire("before_agent_start", turn("Connect to the GitHub MCP server."));
  assert.ok(f.active().includes("mcp"));
  assert.ok(!f.active().includes("web_search"));
  // One at session start (dormant tools dropped before any request), one per prompt window.
  assert.equal(f.sets.length, 3);
});

test("a custom run starts with no prompt and activates nothing", () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT]);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", { messageType: "custom", message: { content: "Use a subagent." } });
  assert.ok(!f.active().includes("subagent"));
  assert.ok(f.active().includes("tool_search"));
});

test("tool_search, enable_tools and use_tool are registered once, inactive until the window", () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi(CORE);
  install(f.pi, {});
  assert.deepEqual(f.registered, ["tool_search", "enable_tools", "use_tool"]);
  assert.equal(f.tool("enable_tools").defaultActive, false);
  assert.equal(f.tool("use_tool").defaultActive, false);
  assert.ok(!f.active().includes("enable_tools"));
  assert.ok(!f.active().includes("use_tool"));
});

test("headless registers nothing and adds no handlers", () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT]);
  install(f.pi, { SPIDAIR_PROFILE: "headless" });
  assert.equal(f.handlers.size, 0);
  assert.deepEqual(f.registered, []);
  assert.equal(f.entries.length, 0);
});

test("the settings toggle applies from the next session start, not mid-session", () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT]);
  install(f.pi, {});
  f.fire("session_start", {});
  const row = f.rows().find((r) => r.id === "lazyTools.enabled");
  assert.ok(row);
  row.set(false);
  f.fire("session_compact", {});
  const calls = f.sets.length;
  f.fire("before_agent_start", turn("Use a subagent."));
  assert.equal(f.sets.length, calls + 1, "the window still runs for this session");
  assert.equal(row.value(), false);
});

test("on by default: a session with no config drops the dormant tools at start", () => {
  withConfig("{}");
  const f = fakePi([...CORE, ...ALL_DORMANT]);
  install(f.pi, {});
  f.fire("session_start", {});
  // Dropped at session start, before the first request is built.
  assert.equal(f.sets.length, 1);
  assert.ok(!f.active().includes("subagent"));
  f.fire("before_agent_start", turn("Hello."));
  assert.equal(f.sets.length, 2);
  assert.ok(!f.active().includes("subagent"));
  assert.ok(f.active().includes("enable_tools"));
});

test("with the config off, nothing changes at session start", () => {
  withConfig('{"lazyTools":{"enabled":false}}');
  const f = fakePi([...CORE, ...ALL_DORMANT]);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", turn("Use a subagent."));
  assert.equal(f.sets.length, 0);
  assert.ok(f.active().includes("subagent"));
  assert.ok(!f.active().includes("enable_tools"));
});

test("enable_tools works at any point in the session, even after a large request", async () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT]);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", turn("Hello."));
  assert.ok(!declared(f).includes("subagent"));
  const okOut = await f.tool("enable_tools").execute("call-1", { bundle: "web" });
  assert.match(okOut.content[0].text, /Loaded the web bundle/);
  assert.ok(declared(f).includes("web_search"));
  // Even after a large request, an explicit enable_tools call must still succeed.
  const bigPayload = {
    tools: f.active().map((name) => ({ name })),
    messages: [{ role: "user", content: "x".repeat(200_000) }],
  };
  f.request({ payload: bigPayload });
  const ok2 = await f.tool("enable_tools").execute("call-2", { bundle: "subagent" });
  assert.match(ok2.content[0].text, /Loaded the subagent bundle/);
  assert.ok(declared(f).includes("subagent"));
});

test("an enable call changes the tool list once; a repeat call changes nothing", async () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const entries: BranchEntry[] = [];
  const f = fakePi([...CORE, ...ALL_DORMANT], entries);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", turn("Hello."));
  const before = f.sets.length;
  await f.tool("enable_tools").execute("call-1", { bundle: "web" });
  assert.equal(f.sets.length, before + 1);
  await f.tool("enable_tools").execute("call-2", { bundle: "web" });
  assert.equal(f.sets.length, before + 1, "a repeat call must not change the list");
  assert.equal(entries.filter((e) => e.customType === ENABLE_ENTRY).length, 1);
});

test("an enabled bundle survives a compaction and a resume on the same branch", async () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const entries: BranchEntry[] = [];
  const f = fakePi([...CORE, ...ALL_DORMANT], entries);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", turn("Hello."));
  await f.tool("enable_tools").execute("call-1", { bundle: "subagent" });
  f.fire("session_compact", {});
  f.fire("before_agent_start", turn("Hello."));
  assert.ok(declared(f).includes("subagent"));
  const resumed = fakePi([...CORE, ...ALL_DORMANT], entries);
  install(resumed.pi, {});
  resumed.fire("session_start", {});
  resumed.fire("before_agent_start", turn("Hello."));
  assert.ok(declared(resumed).includes("subagent"));
  assert.ok(!declared(resumed).includes("web_search"));
});

test("enable_tools rejects a bundle that does not exist", async () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT]);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", turn("Hello."));
  await assert.rejects(f.tool("enable_tools").execute("call-1", { bundle: "nope" }), /unknown bundle/);
});

test("the settings rows are registered once, not once per session start", () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const first = fakePi(CORE);
  install(first.pi, {});
  first.fire("session_start", {});
  const second = fakePi(CORE);
  install(second.pi, {});
  second.fire("session_start", {});
  first.fire("session_start", {});
  assert.equal(registeredOwners().filter((owner) => owner === "lazy-tools").length, 1);
  const ids = second.rows().map((row) => row.id);
  assert.ok(ids.length > 0);
  assert.equal(new Set(ids).size, ids.length, "no row is listed twice after two session starts");
});

test("session_compact reopens the trigger window so a post-compact prompt can activate a dormant bundle", async () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT]);
  install(f.pi, {});
  f.fire("session_start", { reason: "startup" });
  f.fire("before_agent_start", { messageType: "user", prompt: "Hello." });
  f.fire("session_compact", {});
  f.fire("before_agent_start", { messageType: "user", prompt: "Connect to the GitHub MCP server." });
  assert.ok(declared(f).includes("mcp"), "post-compact prompt can activate a dormant bundle");
  const loaded = (await f.tool(ENABLE_TOOL).execute("2", { bundle: "subagent" })) as { content: { text: string }[] };
  assert.match(loaded.content[0].text, /Loaded the subagent bundle/);
});

test("a compaction declares vcc_recall without a prompt naming it, and records the load for a resume", () => {
  for (const native of [true, false]) {
    withConfig(`{"lazyTools":{"enabled":true,"nativeToolChanges":${native}}}`);
    const f = fakePi([...CORE, ...ALL_DORMANT], [], native ? NATIVE_MODEL : { api: "openai-completions" });
    install(f.pi, {});
    f.fire("session_start", { reason: "startup" });
    f.fire("before_agent_start", { messageType: "user", prompt: "Hello." });
    assert.ok(!declared(f).includes("vcc_recall"), `dormant before a compaction (native ${native})`);
    f.fire("session_compact", {});
    f.fire("before_agent_start", { messageType: "user", prompt: "Carry on." });
    assert.ok(declared(f).includes("vcc_recall"), `declared after a compaction (native ${native})`);
    assert.ok(!declared(f).includes("subagent"), `only the compaction bundles load (native ${native})`);
    const loads = f.entries.filter((e) => e.type === "custom" && e.customType === ENABLE_ENTRY);
    assert.deepEqual(loads.map((e) => (e as { data: { bundle: string } }).data.bundle), ["vcc_recall"]);
  }
});

// pi-mcp-adapter names its tools mcp__<server>__<tool>, and each server also gets an mcp__<server> proxy.
const MCP_ADAPTER_TOOLS = ["mcp__files__list", "mcp__files__read", "mcp__files"];

test("mcp__ tools are dropped from the request until the mcp bundle is active", () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT, ...MCP_ADAPTER_TOOLS, "mcp_status"]);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", start);
  const names = declared(f);
  for (const name of MCP_ADAPTER_TOOLS) assert.ok(!names.includes(name), `${name} is dormant`);
  assert.ok(!names.includes("mcp"));
  assert.ok(names.includes("mcp_status"), "only the mcp__ prefix is dormant");
});

test("a prompt that names MCP keeps the mcp__ tools in the request", () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT, ...MCP_ADAPTER_TOOLS]);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", turn("Connect to the GitHub MCP server."));
  const names = declared(f);
  assert.ok(names.includes("mcp"));
  for (const name of MCP_ADAPTER_TOOLS) assert.ok(names.includes(name), `${name} is declared`);
});

test("enable_tools for mcp keeps the mcp__ tools in later requests", async () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT, ...MCP_ADAPTER_TOOLS]);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", start);
  assert.ok(!declared(f).includes("mcp__files__list"));
  await f.tool(ENABLE_TOOL).execute("call-1", { bundle: "mcp" });
  const names = declared(f);
  assert.ok(names.includes("mcp__files__list"));
  assert.ok(names.includes("mcp"));
});

test("the mcp__ rule also drops tools in the function-style payload shape", () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT]);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", start);
  const payload = { tools: [{ type: "function", function: { name: "mcp__files__list" } }, { type: "function", function: { name: "read" } }] };
  const out = f.request({ payload }) as { tools: { function: { name: string } }[] } | undefined;
  assert.deepEqual(out?.tools.map((tool) => tool.function.name), ["read"]);
});

test("with native tool changes (Pi's placeholder tool present) the payload's tool list is never rewritten", () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT]);
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", start);
  const payload = { tools: [{ name: "read" }, { name: "mcp__files__list" }, { name: "__pi_deferred_placeholder__" }] };
  assert.equal(f.request({ payload }), undefined, "left alone: Pi appends tool changes as messages");
});

test("resume: dormant tools Pi re-activated on restore are dropped at session start, loaded bundles kept", () => {
  withConfig('{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const f = fakePi([...CORE, ...ALL_DORMANT], [{ type: "custom", customType: ENABLE_ENTRY, data: { bundle: "web" } }]);
  install(f.pi, {});
  f.fire("session_start", { reason: "resume" });
  assert.ok(!f.active().includes("vcc_recall"), "never-loaded dormant tool must not reach the first request");
  assert.ok(!f.active().includes("subagent"));
  assert.ok(f.active().includes("web_search"), "a bundle the branch loaded stays");
});
