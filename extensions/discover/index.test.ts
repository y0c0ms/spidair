import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { discoverExtension } from "./index.ts";
import type { DiscoverDeps } from "./index.ts";
import { SUBMIT_TOOL } from "./flow.ts";
import type { FetchedSkill } from "./install/fetch.ts";
import type { SkillFile } from "./install/files.ts";
import { loadSkill } from "./install/test-util.ts";

// Fakes: a Pi API that records registrations, sends and entries, a command context, and a fetch that returns a
// fixture. No network: catalog_search runs on an empty index, and install fetches are injected.

type Handler = (...args: unknown[]) => unknown;

interface FakeTool {
  name: string;
  description: string;
  parameters: unknown;
  exposure?: string;
  execute: (id: string, params: Record<string, unknown>) => Promise<{ content: { text: string }[] }>;
}

function fakePi(): FakePi {
  const commands = new Map<string, { description: string; handler: (args: string, ctx: FakeCtx) => Promise<void> }>();
  const tools: FakeTool[] = [];
  const handlers = new Map<string, Handler[]>();
  const sent: { text: string; options?: unknown }[] = [];
  const entries: { type: string; data: { text: string } }[] = [];
  let renderer: ((entry: { data: unknown }) => { render(width: number): readonly string[] }) | undefined;
  const api = {
    commands,
    tools,
    handlers,
    sent,
    entries,
    renderer: () => renderer,
    registerCommand(name: string, opts: { description: string; handler: (args: string, ctx: FakeCtx) => Promise<void> }) {
      commands.set(name, opts);
    },
    registerTool(def: FakeTool) {
      tools.push(def);
    },
    on(event: string, fn: Handler) {
      handlers.set(event, [...(handlers.get(event) ?? []), fn]);
    },
    registerEntryRenderer(_type: string, fn: typeof renderer) {
      renderer = fn;
    },
    appendEntry(type: string, data: { text: string }) {
      entries.push({ type, data });
    },
    sendUserMessage(text: string, options?: unknown) {
      sent.push({ text, options });
    },
  };
  return api;
}

interface FakePi {
  commands: Map<string, { description: string; handler: (args: string, ctx: FakeCtx) => Promise<void> }>;
  tools: FakeTool[];
  handlers: Map<string, Handler[]>;
  sent: { text: string; options?: unknown }[];
  entries: { type: string; data: { text: string } }[];
  renderer: () => unknown;
}

interface FakeCtx {
  hasUI: boolean;
  cwd: string;
  isIdle: () => boolean;
  ui: {
    confirm: (title: string, message: string) => Promise<boolean>;
    notify: (text: string, level?: string) => void;
  };
}

function ctxFor(confirm: boolean | ((t: string, m: string) => Promise<boolean>) = true): FakeCtx {
  return {
    hasUI: true,
    cwd: tmpdir(),
    isIdle: () => true,
    ui: {
      confirm: typeof confirm === "function" ? confirm : async () => confirm,
      notify: () => undefined,
    },
  };
}

function fetchedClean(): FetchedSkill {
  const files: SkillFile[] = loadSkill("clean");
  return {
    repo: "acme/skills",
    path: "skills/clean",
    ref: "main",
    sha: "e".repeat(40),
    committedAt: "2026-11-16T14:22:47Z",
    fetchedAt: "2026-11-22T10:00:00.000Z",
    files,
    skipped: [],
    license: { files: [] },
  };
}

function reply(files: SkillFile[]): string {
  const blocks = files.map((f) => `=== FILE ${f.path} ===\n${f.text.replace(/\n$/, "")}\n=== END FILE ===`);
  return [...blocks, "=== NOTES ===", "No change."].join("\n");
}

function setup(over: Partial<DiscoverDeps> = {}) {
  const root = mkdtempSync(join(tmpdir(), "discover-index-"));
  const pi = fakePi();
  const deps: DiscoverDeps = {
    agentDir: join(root, "agent"),
    skillsDir: join(root, "skills"),
    now: () => Date.parse("2026-11-22T10:00:00Z"),
    fetchSkill: async () => fetchedClean(),
    ...over,
  };
  discoverExtension(pi as never, deps);
  return { root, pi, deps };
}

async function waitFor(cond: () => boolean): Promise<void> {
  for (let i = 0; i < 500 && !cond(); i++) await new Promise((r) => setImmediate(r));
  assert.ok(cond(), "condition not reached");
}

// The adapt tool is registered once per install. The last registration with the name is the live one.
function liveSubmit(pi: FakePi): FakeTool {
  const last = pi.tools.filter((t) => t.name === SUBMIT_TOOL).at(-1);
  assert.ok(last, "adapt tool registered");
  return last;
}

// Runs the body with SPIDAIR_CONFIG pointing at a config holding only the discover namespace given here.
function withDiscoverConfig<T>(discover: Record<string, unknown>, run: () => T): T {
  const file = join(mkdtempSync(join(tmpdir(), "discover-cfg-")), "config.json");
  writeFileSync(file, JSON.stringify({ discover }));
  const saved = process.env.SPIDAIR_CONFIG;
  process.env.SPIDAIR_CONFIG = file;
  try {
    return run();
  } finally {
    if (saved === undefined) delete process.env.SPIDAIR_CONFIG;
    else process.env.SPIDAIR_CONFIG = saved;
  }
}

function commandCtx(): FakeCtx {
  return { hasUI: true, cwd: "/", isIdle: () => true, ui: { confirm: async () => false, notify: () => {} } };
}

test("startup: five commands and no tool; catalog_search waits for the first discover command", async () => {
  const { pi } = withDiscoverConfig({}, () => setup());
  assert.deepEqual([...pi.commands.keys()].sort(), ["mcp-add", "mcp-find", "skills-find", "skills-install", "skills-refresh"]);
  assert.deepEqual(pi.tools, [], "no tool is registered at startup");
  await pi.commands.get("skills-find")!.handler("", commandCtx());
  assert.deepEqual(
    pi.tools.map((t) => t.name),
    ["catalog_search"],
    "the first discover command registers the search tool",
  );
  assert.equal(pi.tools[0].description.split(/\s+/).length < 40, true, "description under 40 words");
  assert.equal(typeof pi.renderer(), "function", "results render in the transcript, not in LLM context");
});

test("discover.tool true registers catalog_search at startup", () => {
  const { pi } = withDiscoverConfig({ tool: true }, () => setup());
  assert.deepEqual(
    pi.tools.map((t) => t.name),
    ["catalog_search"],
  );
});

test("catalog_search on an empty index says so without touching the network", async () => {
  const { pi } = setup();
  await pi.commands.get("skills-find")!.handler("", commandCtx());
  const result = await pi.tools[0].execute("id", { kind: "skill", query: "pdf" });
  const text = result.content[0].text;
  assert.match(text, /index is empty/);
  assert.ok(text.length < 200);
});

test("clean install: the model submits through the tool, the user confirms, the skill is promoted", async () => {
  const { pi, deps } = setup();
  const clean = loadSkill("clean");
  const confirms: string[] = [];
  const run = pi.commands.get("skills-install")!.handler(
    "acme/skills/skills/clean@main",
    ctxFor(async (title) => {
      confirms.push(title);
      return true;
    }),
  );

  await waitFor(() => pi.sent.length === 1);
  assert.match(pi.sent[0].text, new RegExp(SUBMIT_TOOL), "the prompt tells the model to call the tool");
  assert.equal(liveSubmit(pi).exposure, "direct", "the tool is active during the install");

  const result = await liveSubmit(pi).execute("call-1", { output: reply(clean) });
  assert.match(result.content[0].text, /Received/);
  await run;

  assert.deepEqual(confirms, ["Install skill clean?"]);
  assert.ok(existsSync(join(deps.skillsDir!, "clean", "SKILL.md")), "promoted into the skills folder");
  assert.match(pi.entries.at(-1)!.data.text, /Installed clean/);
  assert.equal(liveSubmit(pi).exposure, "hidden", "the tool is withdrawn after the install");
});

test("a turn that ends without a submission sends a repair prompt, then the install goes on", async () => {
  const { pi, deps } = setup();
  const clean = loadSkill("clean");
  const run = pi.commands.get("skills-install")!.handler("acme/skills/skills/clean@main", ctxFor(true));

  await waitFor(() => pi.sent.length === 1);
  for (const h of pi.handlers.get("agent_settled") ?? []) h({ aborted: false }, ctxFor());
  await waitFor(() => pi.sent.length === 2);
  assert.match(pi.sent[1].text, /did not pass the checks/);
  assert.match(pi.sent[1].text, new RegExp(`the turn ended without a ${SUBMIT_TOOL} call`));

  await liveSubmit(pi).execute("call-2", { output: reply(clean) });
  await run;
  assert.ok(existsSync(join(deps.skillsDir!, "clean", "SKILL.md")));
});

test("an aborted run ends the install at once and withdraws the tool", async () => {
  const { pi } = setup();
  const run = pi.commands.get("skills-install")!.handler("acme/skills/skills/clean@main", ctxFor(true));
  await waitFor(() => pi.sent.length === 1);
  for (const h of pi.handlers.get("agent_settled") ?? []) h({ aborted: true }, ctxFor());
  await run;
  assert.equal(pi.sent.length, 1, "no repair after an abort");
  assert.match(pi.entries.at(-1)!.data.text, /Install aborted/);
  assert.equal(liveSubmit(pi).exposure, "hidden");
});

test("a declined install leaves the skills folder untouched", async () => {
  const { pi, deps } = setup();
  const clean = loadSkill("clean");
  const run = pi.commands.get("skills-install")!.handler("acme/skills/skills/clean@main", ctxFor(false));
  await waitFor(() => pi.sent.length === 1);
  await liveSubmit(pi).execute("call-3", { output: reply(clean) });
  await run;
  assert.equal(existsSync(join(deps.skillsDir!, "clean")), false);
  assert.match(pi.entries.at(-1)!.data.text, /Not installed/);
});

test("a headless install never promotes", async () => {
  const { pi, deps } = setup();
  const clean = loadSkill("clean");
  const ctx = { ...ctxFor(true), hasUI: false };
  const printed: string[] = [];
  const write = process.stdout.write.bind(process.stdout);
  process.stdout.write = ((chunk: string | Uint8Array) => {
    printed.push(String(chunk));
    return true;
  }) as typeof process.stdout.write;
  try {
    const run = pi.commands.get("skills-install")!.handler("acme/skills/skills/clean@main", ctx);
    await waitFor(() => pi.sent.length === 1);
    await liveSubmit(pi).execute("call-4", { output: reply(clean) });
    await run;
  } finally {
    process.stdout.write = write;
  }
  assert.equal(existsSync(join(deps.skillsDir!, "clean")), false);
  assert.match(printed.join(""), /staged only, nothing was copied/);
});

test("the install refuses to start while another runs", async () => {
  const { pi } = setup();
  const first = pi.commands.get("skills-install")!.handler("acme/skills/skills/clean@main", ctxFor(false));
  await waitFor(() => pi.sent.length === 1);
  await pi.commands.get("skills-install")!.handler("acme/skills/skills/clean@main", ctxFor(false));
  assert.match(pi.entries.at(-1)!.data.text, /already running/);
  await liveSubmit(pi).execute("call-5", { output: reply(loadSkill("clean")) });
  await first;
});
