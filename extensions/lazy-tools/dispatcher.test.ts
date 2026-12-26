// The dispatcher on models without native tool changes (dispatch.ts), through install(). The fake Pi below follows two
// Pi behaviours the design relies on: a tool is callable through ctx.executeTool when it is active and direct, or deferred
// (agent-session.js _getCallableTools); and setActiveTools computes the prepareLoadout hiddenDeclarations, which Pi drops
// from the request and the system prompt (_applyToolLoadout, _installHiddenDeclarationsProjection).
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Type, type TSchema } from "typebox";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { ENABLE_ENTRY, install, type BranchEntry } from "./index.ts";
import { USE_TOOL } from "./dispatch.ts";

const QWEN = { id: "qwen3.8-27b", api: "openai-completions", input: ["text"] };
const CLAUDE_5 = {
  id: "claude-opus-5-5",
  api: "anthropic-messages",
  input: ["text", "image"],
  compat: { supportsMidConvoSystemMessages: true, supportsMidConvoToolChanges: true },
};

interface Definition {
  name: string;
  description: string;
  parameters: TSchema;
  exposure?: "direct" | "deferred" | "model-only";
  execute(toolCallId: string, params: any, signal?: unknown, onUpdate?: unknown, ctx?: any): Promise<{ content: { type: string; text: string }[]; details: unknown }>;
  prepareLoadout?(loadout: { declared: { name: string }[] }): { hiddenDeclarations?: string[] } | undefined;
  prepareArguments?(args: unknown): unknown;
  defaultActive?: boolean;
}

/** A tool another extension registered: its run function answers with text. */
function tool(name: string, description: string, parameters: TSchema, run: (params: any) => string, exposure?: "deferred" | "model-only"): Definition {
  return {
    name,
    description,
    parameters,
    exposure,
    async execute(_id, params) {
      return { content: [{ type: "text", text: run(params) }], details: {} };
    },
  };
}

const WEB_SEARCH = tool("web_search", "Search the web for pages.", Type.Object({ query: Type.String() }), (p) => `results for ${p.query}`);
const FETCH = tool("fetch_content", "Fetch the content of a URL.", Type.Object({ url: Type.String() }), (p) => `content of ${p.url}`);
const SUBAGENT_LAUNCH = tool("subagent_launch", "Launch a background subagent run.", Type.Object({ task: Type.String() }), (p) => `launched ${p.task}`, "deferred");
const MCP_DOCS = tool("mcp__docs__search", "Search the docs server.", Type.Object({ q: Type.String() }), (p) => `doc ${p.q}`);
const MCP_PROXY = tool("mcp", "Proxy to the MCP servers.", Type.Object({ server: Type.String() }), (p) => `mcp ${p.server}`);
const READ = tool("read", "Read a file.", Type.Object({ path: Type.String() }), (p) => `read ${p.path}`);
const BASH = tool("bash", "Run a shell command.", Type.Object({ command: Type.String() }), (p) => `ran ${p.command}`);
const ALL_TOOLS = [READ, BASH, WEB_SEARCH, FETCH, SUBAGENT_LAUNCH, MCP_DOCS, MCP_PROXY];

function withConfig(json: string): void {
  const dir = mkdtempSync(join(tmpdir(), "lazy-tools-dispatch-"));
  const path = join(dir, "config.json");
  writeFileSync(path, json);
  process.env.SPIDAIR_CONFIG = path;
}

/**
 * A Pi session: the extension's handlers, the tools it registers, and the request Pi would send. `active` starts as the
 * session's restored or default active set.
 */
function session(options: { active: string[]; entries?: BranchEntry[]; model?: unknown; tools?: Definition[]; config?: string }) {
  withConfig(options.config ?? '{"lazyTools":{"enabled":true,"nativeToolChanges":true}}');
  const byName = new Map<string, Definition>((options.tools ?? ALL_TOOLS).map((t) => [t.name, t]));
  const registered = new Map<string, Definition>();
  const entries: BranchEntry[] = options.entries ?? [];
  const handlers = new Map<string, ((event: any, ctx: any) => unknown)[]>();
  let active = [...options.active];
  let hidden = new Set<string>();
  let model: unknown = options.model ?? QWEN;
  const sets: string[][] = [];

  const lookup = (name: string) => byName.get(name) ?? registered.get(name);
  const declaredNames = () => active.filter((name) => !hidden.has(name));

  // Pi's _applyToolLoadout: the hidden declarations of the active tools are computed when the active set changes.
  function setActive(names: string[]) {
    active = [...new Set(names.filter((name) => lookup(name) !== undefined))];
    sets.push([...active]);
    hidden = new Set();
    const loadout = { declared: active.map((name) => ({ name })) };
    for (const name of active) {
      for (const h of registered.get(name)?.prepareLoadout?.(loadout)?.hiddenDeclarations ?? []) hidden.add(h);
    }
  }

  const ctx = (): any => ({
    model,
    sessionManager: { getBranch: () => [...entries] },
    // Pi's NestedToolCallRunner: active direct tools and deferred tools are callable; errors come back as isError.
    async executeTool(name: string, args: unknown) {
      const def = lookup(name);
      const callable = def !== undefined && (def.exposure === "deferred" || ((def.exposure ?? "direct") === "direct" && active.includes(name)));
      const toolCall = { id: `call/${name}`, name, arguments: args };
      if (!callable) return { toolCall, result: { content: [{ type: "text", text: `Tool ${name} not found` }], details: {} }, isError: true };
      try {
        return { toolCall, result: await def!.execute(`${toolCall.id}/1`, args, undefined, undefined, ctx()), isError: false };
      } catch (error) {
        return { toolCall, result: { content: [{ type: "text", text: (error as Error).message }], details: {} }, isError: true };
      }
    },
  });

  const api = {
    on(name: string, fn: (event: any, ctx: any) => unknown) {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
    getActiveTools: () => [...active],
    getAllTools: () =>
      [...byName.values(), ...registered.values()].map((t) => ({
        name: t.name,
        description: t.description,
        parameters: t.parameters,
        exposure: t.exposure ?? "direct",
        sourceInfo: { path: "test", source: "test", scope: "temporary", origin: "top-level" },
      })),
    setActiveTools: (names: string[]) => setActive(names),
    registerTool(def: Definition) {
      registered.set(def.name, def);
    },
    appendEntry(customType: string, data: unknown) {
      entries.push({ type: "custom", customType, data });
    },
  };
  install(api as unknown as ExtensionAPI, {});

  const fire = (name: string, event: unknown): unknown => {
    let out: unknown;
    for (const fn of handlers.get(name) ?? []) out = fn(event, ctx()) ?? out;
    return out;
  };
  const getTool = (name: string): Definition => {
    const def = registered.get(name);
    assert.ok(def, `${name} is registered`);
    return def;
  };
  // The tools of the request Pi sends: the declared set, after the lazy-tools request filter.
  const request = (): string[] => {
    const payload = { tools: declaredNames().map((name) => ({ name })) };
    for (const fn of handlers.get("before_provider_request") ?? []) {
      const out = fn({ payload }, ctx()) as { tools: { name: string }[] } | undefined;
      if (out !== undefined) return out.tools.map((t) => t.name);
    }
    return payload.tools.map((t) => t.name);
  };
  return {
    fire,
    tool: getTool,
    request,
    ctx,
    entries,
    sets,
    active: () => [...active],
    hidden: () => [...hidden],
    setModel(next: unknown) {
      model = next;
    },
    /** The use_tool call a model makes, through the registered tool's execute. */
    useTool: (params: unknown) => getTool(USE_TOOL).execute("use-1", params, undefined, undefined, ctx()),
  };
}

const START = { messageType: "user", prompt: "Hello." };
const turn = (prompt: string) => ({ messageType: "user", prompt });
const DEFAULT_ACTIVE = ["read", "bash", "web_search", "fetch_content", "mcp__docs__search", "mcp"];
const text = (out: { content: { text: string }[] }) => out.content.map((part) => part.text).join("\n");

test("a loaded tool runs through use_tool with object arguments and with a JSON string", async () => {
  const s = session({ active: DEFAULT_ACTIVE });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  await s.tool("enable_tools").execute("call-1", { bundle: "web" });
  const object = await s.useTool({ name: "web_search", arguments: { query: "lts" } });
  assert.equal(text(object), "results for lts");
  const viaString = s.tool(USE_TOOL).prepareArguments!({ name: "web_search", arguments: '{"query":"lts"}' });
  assert.deepEqual(viaString, { name: "web_search", arguments: { query: "lts" } }, "Pi's prepareArguments parses the string first");
  const stringOut = await s.useTool({ name: "web_search", arguments: '{"query":"lts"}' });
  assert.equal(text(stringOut), "results for lts");
});

test("use_tool refuses a tool that is not loaded and lists the loaded tools", async () => {
  const s = session({ active: DEFAULT_ACTIVE });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  await assert.rejects(s.useTool({ name: "web_search", arguments: { query: "x" } }), /no tool is loaded/);
  await s.tool("enable_tools").execute("call-1", { bundle: "web" });
  await assert.rejects(s.useTool({ name: "subagent", arguments: {} }), /"subagent" is not a loaded tool\. Loaded tools: web_search, fetch_content\./);
});

test("use_tool refuses arguments that do not match the tool's schema, and says what the schema is", async () => {
  const s = session({ active: DEFAULT_ACTIVE });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  await s.tool("enable_tools").execute("call-1", { bundle: "web" });
  await assert.rejects(s.useTool({ name: "web_search", arguments: { query: 5 } }), (error: Error) => {
    assert.match(error.message, /^Invalid arguments for "web_search": query: must be string\./);
    assert.ok(error.message.includes(JSON.stringify(WEB_SEARCH.parameters)), "the schema is in the message");
    return true;
  });
  await assert.rejects(s.useTool({ name: "web_search", arguments: "{not json" }), /"arguments" is not valid JSON/);
});

test("a tool error from the real tool comes back as a use_tool error", async () => {
  const failing: Definition = {
    ...WEB_SEARCH,
    async execute() {
      throw new Error("search backend is down");
    },
  };
  const s = session({ active: DEFAULT_ACTIVE, tools: [READ, BASH, failing, FETCH, SUBAGENT_LAUNCH, MCP_DOCS, MCP_PROXY] });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  await s.tool("enable_tools").execute("call-1", { bundle: "web" });
  await assert.rejects(s.useTool({ name: "web_search", arguments: { query: "x" } }), /search backend is down/);
});

test("in dispatcher mode a bundle load leaves the declared tools unchanged, and a repeat call changes nothing", async () => {
  const s = session({ active: DEFAULT_ACTIVE });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  assert.ok(s.active().includes(USE_TOOL), "use_tool is declared from the first request");
  const before = s.request();
  assert.deepEqual([...before].sort(), ["bash", "enable_tools", "read", "tool_search", USE_TOOL].sort());
  await s.tool("enable_tools").execute("call-1", { bundle: "web" });
  assert.deepEqual(s.request(), before, "the request declares the same tools after the load");
  assert.ok(s.active().includes("web_search"), "the loaded tool stays active, so use_tool can run it");
  assert.ok(s.hidden().includes("web_search"), "and its declaration is withheld");
  const sets = s.sets.length;
  await s.tool("enable_tools").execute("call-2", { bundle: "web" });
  assert.equal(s.sets.length, sets, "a repeat call does not change the active set");
});

test("the enable_tools result announces each loaded tool with its name, description and JSON Schema", async () => {
  const s = session({ active: DEFAULT_ACTIVE });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  const out = await s.tool("enable_tools").execute("call-1", { bundle: "web" });
  const body = text(out);
  assert.match(body, /Tools loaded: /);
  for (const def of [WEB_SEARCH, FETCH]) {
    assert.ok(body.includes(`${def.name}\nDescription: ${def.description}`), `${def.name} has its description`);
    assert.ok(body.includes(JSON.stringify(def.parameters)), `${def.name} has its schema`);
  }
  assert.match(body, /use_tool/);
});

test("a prompt that names a bundle announces it in that turn and declares what a plain first prompt declares", () => {
  const plain = session({ active: DEFAULT_ACTIVE });
  plain.fire("session_start", {});
  plain.fire("before_agent_start", START);
  const expected = plain.request();

  const s = session({ active: DEFAULT_ACTIVE });
  s.fire("session_start", {});
  const out = s.fire("before_agent_start", turn("Search the web for the current LTS and cite the source.")) as {
    message: { customType: string; content: string };
  };
  assert.equal(out.message.customType, "lazy-tools", "the announcement is a message of this turn");
  assert.match(out.message.content, /web_search\nDescription: Search the web for pages\./);
  assert.ok(out.message.content.includes(JSON.stringify(WEB_SEARCH.parameters)));
  assert.deepEqual([...s.request()].sort(), [...expected].sort(), "the trigger declares no bundle tool");
  assert.ok(!s.request().includes("web_search"));
  assert.ok(s.entries.some((e) => e.customType === ENABLE_ENTRY && (e.data as { bundle: string }).bundle === "web"), "the load is recorded");
});

test("a resumed branch keeps a dispatched bundle without a new announcement", async () => {
  const first = session({ active: DEFAULT_ACTIVE });
  first.fire("session_start", {});
  first.fire("before_agent_start", START);
  await first.tool("enable_tools").execute("call-1", { bundle: "web" });
  // Pi restores the recorded active set on resume, the web tools included.
  const resumed = session({ active: [...first.active()], entries: first.entries });
  resumed.fire("session_start", { reason: "resume" });
  const out = resumed.fire("before_agent_start", START);
  assert.equal(out, undefined, "nothing new was loaded, so no announcement");
  assert.ok(!resumed.request().includes("web_search"));
  assert.equal(text(await resumed.useTool({ name: "web_search", arguments: { query: "x" } })), "results for x");
});

test("a compaction declares the loaded bundles, and use_tool still runs them", async () => {
  const s = session({ active: DEFAULT_ACTIVE });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  await s.tool("enable_tools").execute("call-1", { bundle: "web" });
  assert.ok(!s.request().includes("web_search"));
  s.fire("session_compact", {});
  s.fire("before_agent_start", turn("Hello again."));
  assert.ok(s.request().includes("web_search"), "the next window declares the loaded bundle");
  assert.equal(text(await s.useTool({ name: "fetch_content", arguments: { url: "https://x" } })), "content of https://x");
});

test("tool_search matches in dispatcher mode are withheld, announced in the result, and runnable through use_tool", async () => {
  const s = session({ active: DEFAULT_ACTIVE });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  const before = s.request();
  const out = await s.tool("tool_search").execute("call-1", { query: "background subagent" }, undefined, undefined, s.ctx());
  assert.match(text(out), /Tools loaded: subagent_launch\./);
  assert.ok(text(out).includes(JSON.stringify(SUBAGENT_LAUNCH.parameters)));
  assert.deepEqual(s.request(), before, "the search loads nothing into the declared tools");
  assert.equal(text(await s.useTool({ name: "subagent_launch", arguments: { task: "review" } })), "launched review");
  assert.ok(s.entries.some((e) => e.customType === "lazy-tools.dispatch"), "the dispatched match is recorded for a resume");
  // The compaction summary drops the announcement, and tool_search will not find a tool that is already active.
  s.fire("session_compact", {});
  s.fire("before_agent_start", turn("Hello again."));
  assert.ok(s.request().includes("subagent_launch"), "the next window declares the search match");
});

test("mcp__ tools are withheld until the mcp bundle loads, then announced and runnable through use_tool", async () => {
  const s = session({ active: DEFAULT_ACTIVE });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  assert.ok(!s.request().includes("mcp__docs__search"));
  const out = await s.tool("enable_tools").execute("call-1", { bundle: "mcp" });
  assert.match(text(out), /mcp__docs__search\nDescription: Search the docs server\./);
  assert.ok(!s.request().includes("mcp__docs__search"), "still declared nowhere until a compaction");
  assert.equal(text(await s.useTool({ name: "mcp__docs__search", arguments: { q: "hooks" } })), "doc hooks");
});

test("native mode: a bundle load declares the tools, and use_tool is never declared", async () => {
  const s = session({ active: DEFAULT_ACTIVE, model: CLAUDE_5 });
  s.fire("session_start", {});
  const out = s.fire("before_agent_start", START);
  assert.equal(out, undefined, "no announcement message on a native model");
  assert.ok(!s.active().includes(USE_TOOL));
  assert.ok(!s.request().includes(USE_TOOL));
  const loaded = await s.tool("enable_tools").execute("call-1", { bundle: "web" });
  assert.equal(text(loaded), "Loaded the web bundle: web_search, fetch_content. They are declared from your next call.");
  assert.ok(s.request().includes("web_search"), "the tool is declared");
  assert.deepEqual(s.hidden(), []);
  assert.ok(!s.active().includes(USE_TOOL));
});

test("native mode: tool_search keeps its own result text", async () => {
  const s = session({ active: DEFAULT_ACTIVE, model: CLAUDE_5 });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  const out = await s.tool("tool_search").execute("call-1", { query: "background subagent" }, undefined, undefined, s.ctx());
  assert.match(text(out), /^Loaded 1 tool\. They are available from your next call:/);
  assert.ok(s.request().includes("subagent_launch"), "native tool_search declares the match");
});

test("a model switch from native to a dispatcher model declares use_tool from the next prompt", () => {
  const s = session({ active: DEFAULT_ACTIVE, model: CLAUDE_5 });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  assert.ok(!s.active().includes(USE_TOOL));
  s.setModel(QWEN);
  s.fire("before_agent_start", turn("Hello again."));
  assert.ok(s.active().includes(USE_TOOL));
  assert.ok(s.request().includes(USE_TOOL));
});

test("default (nativeToolChanges off): a native-capable Claude model uses the dispatcher, so enable_tools never changes the declared tools (spidair#24)", async () => {
  const s = session({ active: DEFAULT_ACTIVE, model: CLAUDE_5, config: '{"lazyTools":{"enabled":true}}' });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  assert.ok(s.request().includes(USE_TOOL), "use_tool is declared from the first prompt");
  const before = s.request();
  await s.tool("enable_tools").execute("call-1", { bundle: "web" });
  assert.deepEqual(s.request(), before, "the declared list is unchanged after the load");
  assert.ok(s.hidden().includes("web_search"), "the loaded tool is reachable through use_tool, not declared");
});

// pi-subagents registers its subagent tool with exposure "model-only": Pi refuses it in a nested call, so use_tool can
// never run it (the fake executeTool above follows Pi: only direct+active and deferred tools are callable).
const SUBAGENT = tool("subagent", "Delegate to subagents.", Type.Object({ action: Type.Optional(Type.String()) }), (p) => `subagent ${p.action ?? "run"}`, "model-only");
const BG_WAIT = tool("bg_wait", "Wait for a background run.", Type.Object({ id: Type.String() }), (p) => `waited ${p.id}`);

test("dispatcher mode: a bundle's model-only tool is declared on load, not dispatched, and use_tool says to call it directly", async () => {
  const s = session({ active: DEFAULT_ACTIVE, tools: [...ALL_TOOLS, SUBAGENT, BG_WAIT] });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  assert.ok(!s.request().includes("subagent"), "dormant before the load");
  const out = await s.tool("enable_tools").execute("call-1", { bundle: "subagent" });
  assert.ok(text(out).includes("Declared as tools from your next call (call them directly, not through use_tool): subagent."), text(out));
  assert.match(text(out), /bg_wait/, "the other tools of the bundle are announced for use_tool as before");
  assert.ok(s.request().includes("subagent"), "subagent is declared in the request");
  assert.ok(!s.hidden().includes("subagent"), "and not withheld");
  assert.ok(!s.request().includes("bg_wait"), "bg_wait stays withheld (dispatched)");
  assert.equal(text(await s.useTool({ name: "bg_wait", arguments: { id: "r1" } })), "waited r1", "bg_wait runs through use_tool");
  await assert.rejects(s.useTool({ name: "subagent", arguments: { action: "list" } }), /subagent can only be called directly by you, not through use_tool/);
});

test("dispatcher mode: a resumed branch with the subagent bundle loaded keeps subagent declared", async () => {
  const s = session({ active: DEFAULT_ACTIVE, tools: [...ALL_TOOLS, SUBAGENT, BG_WAIT], entries: [{ type: "custom", customType: ENABLE_ENTRY, data: { bundle: "subagent" } }] });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  assert.ok(s.request().includes("subagent"), "declared from the first request of the resumed session");
  assert.ok(!s.request().includes("bg_wait"), "the dispatched tools stay withheld");
});

test("negative control: a direct (not model-only) tool of the same bundle is still dispatched, not declared", async () => {
  const s = session({ active: DEFAULT_ACTIVE, tools: [...ALL_TOOLS, { ...SUBAGENT, exposure: undefined }, BG_WAIT] });
  s.fire("session_start", {});
  s.fire("before_agent_start", START);
  await s.tool("enable_tools").execute("call-1", { bundle: "subagent" });
  assert.ok(!s.request().includes("subagent"), "withheld like any dispatched tool");
  assert.equal(text(await s.useTool({ name: "subagent", arguments: { action: "list" } })), "subagent list");
});
