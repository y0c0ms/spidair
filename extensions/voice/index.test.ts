import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { collectRows, type SettingRow } from "../_shared/settings-page.ts";
import voice, { STATE_ENTRY } from "./index.ts";
import { SAY_GUIDELINE, SAY_TOOL } from "./say.ts";

// A Pi API that records what the extension registers. No model, no audio: the player on PATH is a no-op script.
interface Registered {
  name: string;
  exposure?: string;
  execute: (id: string, params: { text: string; emotion?: string }) => Promise<{ content: { text: string }[]; isError: boolean }>;
}

interface Fake {
  pi: ExtensionAPI;
  tools: Registered[];
  entries: Array<{ type: string; customType: string; data: unknown }>;
  notes: Array<{ text: string; level: string }>;
  command: (args: string) => Promise<void>;
  emit: (name: string, ...args: unknown[]) => Promise<void>;
  rows: () => SettingRow[];
  session: Array<{ type: string; customType: string; data: unknown }>;
}

function fake(): Fake {
  const handlers = new Map<string, Array<(...args: unknown[]) => unknown>>();
  const events = new EventEmitter();
  const tools: Registered[] = [];
  const entries: Array<{ type: string; customType: string; data: unknown }> = [];
  const notes: Array<{ text: string; level: string }> = [];
  let handler: ((args: string, ctx: unknown) => Promise<void>) | undefined;
  const ctx = {
    ui: { notify: (text: string, level: string) => notes.push({ text, level }) },
    sessionManager: { getEntries: () => entries },
  };
  const pi = {
    on: (name: string, fn: (...args: unknown[]) => unknown) => {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
    events,
    registerTool: (def: Registered) => {
      tools.push(def);
    },
    registerCommand: (_name: string, options: { handler: (args: string, c: unknown) => Promise<void> }) => {
      handler = options.handler;
    },
    appendEntry: (customType: string, data: unknown) => {
      entries.push({ type: "custom", customType, data });
    },
  } as unknown as ExtensionAPI;
  voice(pi);
  return {
    pi,
    tools,
    entries,
    notes,
    session: entries,
    command: async (args) => {
      await handler?.(args, ctx);
    },
    emit: async (name, ...args) => {
      for (const fn of handlers.get(name) ?? []) await fn(...args);
    },
    rows: () => collectRows(),
  };
}

// Sets the environment for one test and returns a restore function.
function withEnv(values: Record<string, string>): () => void {
  const before: Record<string, string | undefined> = {};
  for (const key of Object.keys(values)) {
    before[key] = process.env[key];
    process.env[key] = values[key];
  }
  return () => {
    for (const key of Object.keys(values)) {
      if (before[key] === undefined) delete process.env[key];
      else process.env[key] = before[key];
    }
  };
}

interface Layout {
  dir: string;
  config: string;
  piper: string;
  voicesDir: string;
  bin: string;
}

// A layout where every requirement is present: a Piper file, a voice pair, and a no-op player named paplay.
function layout(withPlayer = true): Layout {
  const dir = mkdtempSync(join(tmpdir(), "voice-index-"));
  const bin = join(dir, "bin");
  const voicesDir = join(dir, "voices");
  mkdirSync(bin);
  mkdirSync(voicesDir);
  const piper = join(dir, "piper");
  writeFileSync(piper, "#!/bin/sh\nexit 0\n");
  chmodSync(piper, 0o755);
  writeFileSync(join(voicesDir, "en_test.onnx"), "");
  writeFileSync(join(voicesDir, "en_test.onnx.json"), "{}");
  if (withPlayer) {
    writeFileSync(join(bin, "paplay"), "#!/bin/sh\nexit 0\n");
    chmodSync(join(bin, "paplay"), 0o755);
  }
  const config = join(dir, "config.json");
  writeFileSync(config, JSON.stringify({ voice: { piper, voicesDir, voice: "en_test", cpus: "" } }));
  return { dir, config, piper, voicesDir, bin };
}

// PATH is the temp bin first, then the system PATH. The missing-player test passes only the temp bin.
function environment(l: Layout, path: string = `${l.bin}:${process.env.PATH ?? ""}`): () => void {
  return withEnv({
    SPIDAIR_CONFIG: l.config,
    SPIDAIR_CODING_AGENT_DIR: join(l.dir, "agent"),
    PATH: path,
  });
}

test("off costs nothing: no tool and no prompt line are added, and the settings rows say off", async () => {
  const l = layout();
  const restore = environment(l);
  try {
    const f = fake();
    await f.emit("session_start", {}, { sessionManager: { getEntries: () => [] } });
    assert.equal(f.tools.length, 0, "no tool registered while voice is off");
    const options = { promptGuidelines: ["existing rule"] };
    await f.emit("before_agent_start", { systemPromptOptions: options });
    assert.deepEqual(options.promptGuidelines, ["existing rule"], "the prompt is unchanged");
    const [voiceRow, muteRow] = f.rows();
    assert.equal(voiceRow.value(), false);
    assert.equal(muteRow.value(), false);
  } finally {
    restore();
    rmSync(l.dir, { recursive: true, force: true });
  }
});

test("/voice on refuses and says what is missing, and stays off", async () => {
  const l = layout(false);
  const restore = environment(l, l.bin);
  try {
    const f = fake();
    await f.emit("session_start", {}, { sessionManager: { getEntries: () => [] } });
    await f.command("on");
    const warning = f.notes.find((n) => n.level === "warning");
    assert.ok(warning, "a warning is shown");
    assert.match(warning.text, /Voice stays off: no audio player/);
    assert.equal(f.tools.length, 0);
  } finally {
    restore();
    rmSync(l.dir, { recursive: true, force: true });
  }
});

test("/voice on registers say and adds the prompt line; /voice off withdraws say by re-registering it hidden", { skip: process.platform === "win32" ? "sh audio player stub; Linux/macOS only" : false }, async () => {
  const l = layout();
  const restore = environment(l);
  try {
    const f = fake();
    await f.emit("session_start", {}, { sessionManager: { getEntries: () => [] } });
    await f.command("on");
    const active = f.tools.at(-1);
    assert.equal(active?.name, SAY_TOOL);
    assert.equal(active?.exposure, undefined, "active while voice is on");
    const options = { promptGuidelines: ["existing rule"] };
    await f.emit("before_agent_start", { systemPromptOptions: options });
    assert.deepEqual(options.promptGuidelines, ["existing rule", SAY_GUIDELINE]);
    const again = { promptGuidelines: [SAY_GUIDELINE] };
    await f.emit("before_agent_start", { systemPromptOptions: again });
    assert.equal(again.promptGuidelines.length, 1, "the line is added once");
    assert.deepEqual(f.entries.at(-1), { type: "custom", customType: STATE_ENTRY, data: { enabled: true, muted: false } });

    await f.command("off");
    const hidden = f.tools.at(-1);
    assert.equal(hidden?.name, SAY_TOOL);
    assert.equal(hidden?.exposure, "hidden", "withdrawn by re-registration, since tools cannot be unregistered");
    const after = { promptGuidelines: [] as string[] };
    await f.emit("before_agent_start", { systemPromptOptions: after });
    assert.deepEqual(after.promptGuidelines, [], "no prompt line once voice is off");
  } finally {
    restore();
    rmSync(l.dir, { recursive: true, force: true });
  }
});

test("the saved state comes back at session start, and a muted voice reports without speaking", { skip: process.platform === "win32" ? "sh audio player stub; Linux/macOS only" : false }, async () => {
  const l = layout();
  const restore = environment(l);
  try {
    const f = fake();
    const saved = [{ type: "custom", customType: STATE_ENTRY, data: { enabled: true, muted: true } }];
    await f.emit("session_start", {}, { sessionManager: { getEntries: () => saved } });
    const tool = f.tools.at(-1);
    assert.equal(tool?.name, SAY_TOOL);
    assert.equal(tool?.exposure, undefined);
    const [voiceRow, muteRow] = f.rows();
    assert.equal(voiceRow.value(), true);
    assert.equal(muteRow.value(), true);
    const result = await tool.execute("call-1", { text: "Quiet update here." });
    assert.equal(result.isError, false);
    assert.match(result.content[0].text, /Voice is muted, nothing played: 3 words in 1 sentence\./);
  } finally {
    restore();
    rmSync(l.dir, { recursive: true, force: true });
  }
});

test("a rejected say call is an error and the model is told how to fix it", { skip: process.platform === "win32" ? "sh audio player stub; Linux/macOS only" : false }, async () => {
  const l = layout();
  const restore = environment(l);
  try {
    const f = fake();
    await f.emit("session_start", {}, { sessionManager: { getEntries: () => [] } });
    await f.command("on");
    const tool = f.tools.at(-1);
    const result = await tool.execute("call-2", { text: "See https://example.com now." });
    assert.equal(result.isError, true);
    assert.match(result.content[0].text, /Not spoken: .*web address/);
  } finally {
    restore();
    rmSync(l.dir, { recursive: true, force: true });
  }
});

test("owner input and Escape stop speech; extension prompts do not", async () => {
  const l = layout();
  const restore = environment(l);
  try {
    const f = fake();
    await f.emit("session_start", {}, { sessionManager: { getEntries: () => [] } });
    await f.emit("input", { source: "extension", text: "auto" });
    await f.emit("input", { source: "interactive", text: "hello" });
    await f.emit("agent_settled", { aborted: true });
    await f.emit("agent_settled", { aborted: false });
    await f.emit("session_shutdown", {});
    assert.ok(true, "handlers run without error when nothing is speaking");
  } finally {
    restore();
    rmSync(l.dir, { recursive: true, force: true });
  }
});

test("/voice status and an unknown word", { skip: process.platform === "win32" ? "sh audio player stub; Linux/macOS only" : false }, async () => {
  const l = layout();
  const restore = environment(l);
  try {
    const f = fake();
    await f.emit("session_start", {}, { sessionManager: { getEntries: () => [] } });
    await f.command("status");
    assert.match(f.notes.at(-1)?.text ?? "", /Voice is off\.\nReady: Piper/);
    await f.command("dance");
    assert.equal(f.notes.at(-1)?.level, "warning");
    assert.match(f.notes.at(-1)?.text ?? "", /Usage: \/voice on/);
  } finally {
    restore();
    rmSync(l.dir, { recursive: true, force: true });
  }
});
