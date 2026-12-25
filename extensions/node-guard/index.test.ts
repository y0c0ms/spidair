import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer, type AddressInfo } from "node:http";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { LOAD_ENTRY, nodeGuard } from "./index.ts";
import type { RunningModel } from "./llamaswap.ts";

// Fakes: a loopback llama-swap, a Pi event bus and a command context. No model server, no GPU.
const MIB = 1024 * 1024;

interface Swap {
  url: string;
  st: { running: RunningModel[]; unloads: number; requests: string[] };
  close: () => Promise<void>;
}

async function fakeSwap(running: RunningModel[]): Promise<Swap> {
  const st = { running, unloads: 0, requests: [] as string[] };
  const server = createServer((req, res) => {
    const path = req.url ?? "";
    st.requests.push(path);
    if (path === "/running") {
      res.setHeader("content-type", "application/json");
      res.end(JSON.stringify({ running: st.running }));
      return;
    }
    if (path === "/unload") {
      st.unloads += 1;
      st.running = [];
      res.end("OK");
      return;
    }
    res.statusCode = 404;
    res.end();
  });
  const { promise, resolve } = Promise.withResolvers<Swap>();
  server.listen(0, "127.0.0.1", () => {
    const port = (server.address() as AddressInfo).port;
    resolve({
      url: `http://127.0.0.1:${port}`,
      st,
      close: () =>
        new Promise<void>((done) => {
          server.closeAllConnections();
          server.close(() => done());
        }),
    });
  });
  return promise;
}

// A URL where nothing listens: the port is bound, then released.
async function deadUrl(): Promise<string> {
  const server = createServer();
  const { promise, resolve } = Promise.withResolvers<number>();
  server.listen(0, "127.0.0.1", () => resolve((server.address() as AddressInfo).port));
  const port = await promise;
  await new Promise<void>((done) => server.close(() => done()));
  return `http://127.0.0.1:${port}`;
}

interface Note {
  message: string;
  type?: string;
}

interface Bus {
  channel: string;
  data: unknown;
}

interface FakeCtx {
  model: { provider: string; id: string } | undefined;
  hasUI: boolean;
  signal: AbortSignal | undefined;
  aborts: number;
  abort: () => void;
  confirms: Array<{ title: string; message: string }>;
  notes: Note[];
  ui: {
    confirm: (title: string, message: string) => Promise<boolean>;
    notify: (message: string, type?: string) => void;
  };
  sessionManager: { getEntries: () => unknown[] };
}

type Handler = (event: unknown, ctx: FakeCtx) => unknown;

interface Opts {
  running?: RunningModel[];
  url?: string;
  models?: Record<string, unknown>;
  vram?: { usedMiB: number; totalMiB: number };
  answer?: boolean;
  confirmError?: string;
  hasUI?: boolean;
  entries?: unknown[];
  provider?: string;
  modelId?: string;
  // Replaces the generated config file, for tests that need another shape.
  config?: unknown;
}

async function harness(o: Opts = {}) {
  const swap = await fakeSwap(o.running ?? []);
  const dir = mkdtempSync(join(tmpdir(), "node-guard-"));
  const node: Record<string, unknown> = { url: o.url ?? swap.url, localProviders: ["llama-swap"] };
  if (o.vram) {
    writeFileSync(join(dir, "used"), `${o.vram.usedMiB * MIB}\n`);
    writeFileSync(join(dir, "total"), `${o.vram.totalMiB * MIB}\n`);
    node.vramUsedPath = join(dir, "used");
    node.vramTotalPath = join(dir, "total");
  }
  const cfg = join(dir, "config.json");
  const config = o.config ?? { "node-guard": { nodes: { ws: node }, models: o.models ?? {} } };
  writeFileSync(cfg, JSON.stringify(config));
  process.env.SPIDAIR_CONFIG = cfg;

  const handlers = new Map<string, Handler[]>();
  const commands = new Map<string, (args: string, ctx: FakeCtx) => unknown>();
  const bus: Bus[] = [];
  const entries: unknown[] = [...(o.entries ?? [])];
  const pi = {
    on(name: string, h: Handler) {
      handlers.set(name, [...(handlers.get(name) ?? []), h]);
    },
    registerCommand(name: string, opts: { handler: (args: string, ctx: FakeCtx) => unknown }) {
      commands.set(name, opts.handler);
    },
    appendEntry(customType: string, data: unknown) {
      entries.push({ type: "custom", customType, data });
    },
    events: {
      on: () => () => undefined,
      emit(channel: string, data: unknown) {
        bus.push({ channel, data });
      },
    },
  };

  const clock = { t: 1_000_000 };
  nodeGuard(pi as never, { now: () => clock.t });

  const ctx: FakeCtx = {
    model: { provider: o.provider ?? "llama-swap", id: o.modelId ?? "qwen" },
    hasUI: o.hasUI ?? true,
    signal: undefined,
    aborts: 0,
    abort() {
      this.aborts += 1;
    },
    confirms: [],
    notes: [],
    ui: {
      confirm: (title, message) => {
        ctx.confirms.push({ title, message });
        if (o.confirmError) return Promise.reject(new Error(o.confirmError));
        return Promise.resolve(o.answer ?? false);
      },
      notify: (message, type) => {
        ctx.notes.push({ message, type });
      },
    },
    sessionManager: { getEntries: () => entries },
  };

  const fire = async (name: string, event: unknown) => {
    for (const h of handlers.get(name) ?? []) await h(event, ctx);
  };
  await fire("session_start", { type: "session_start", reason: "startup" });

  return {
    swap,
    clock,
    entries,
    bus,
    ctx,
    request: () => fire("before_provider_request", { type: "before_provider_request", payload: {} }),
    tokens: (kind = "text_delta") =>
      fire("message_update", { type: "message_update", message: { role: "assistant" }, assistantMessageEvent: { type: kind } }),
    assistantEnd: () => fire("message_end", { type: "message_end", message: { role: "assistant" } }),
    shutdown: () => fire("session_shutdown", { type: "session_shutdown", reason: "quit" }),
    node: () => commands.get("node")?.("", ctx),
    unload: () => commands.get("unload")?.("", ctx),
    close: () => swap.close(),
  };
}

const states = (bus: Bus[]): string[] =>
  bus.filter((b) => b.channel === "spidair:model-state").map((b) => (b.data as { state: string }).state);
const channels = (bus: Bus[]): string[] => bus.map((b) => b.channel);
const loadEntries = (entries: unknown[]) =>
  entries.filter((e) => (e as { customType?: string }).customType === LOAD_ENTRY);

test("already loaded: no prompt, request released, state ready", async (t) => {
  const h = await harness({ running: [{ model: "qwen", state: "ready", ttl: 300 }] });
  t.after(() => h.close());
  await h.request();
  assert.equal(h.ctx.confirms.length, 0);
  assert.equal(h.ctx.aborts, 0);
  assert.deepEqual(states(h.bus), ["ready"]);
  assert.equal(channels(h.bus).includes("spidair:blocked"), false);
  assert.deepEqual(h.bus[0].data, { state: "ready", detail: "qwen", model: "qwen" });
});

test("different model running: declining cancels the request and unloads nothing", async (t) => {
  const h = await harness({ running: [{ model: "gemma", state: "ready", ttl: 300 }], answer: false });
  t.after(() => h.close());
  await h.request();
  assert.equal(h.ctx.confirms.length, 1);
  assert.equal(h.ctx.confirms[0].title, "Unload gemma to load qwen?");
  assert.equal(h.ctx.aborts, 1, "the request is cancelled");
  assert.equal(h.swap.st.unloads, 0, "nothing is unloaded without a yes");
  assert.deepEqual(channels(h.bus), ["spidair:model-state", "spidair:blocked", "spidair:unblocked", "spidair:model-state"]);
  assert.deepEqual(states(h.bus), ["busy", "busy"]);
  assert.match(h.ctx.notes[0].message, /gemma stays loaded/);
});

test("different model running: accepting lets the request swap and records the load time", async (t) => {
  const h = await harness({
    running: [{ model: "gemma", state: "ready", ttl: 300 }],
    answer: true,
    models: { qwen: { loadSeconds: 20 } },
  });
  t.after(() => h.close());
  await h.node(); // first sighting of gemma, so the confirm can say how long it has been loaded
  h.clock.t += 180_000;
  await h.request();
  assert.equal(h.ctx.confirms.length, 1);
  assert.match(h.ctx.confirms[0].message, /gemma has been loaded for 3m on ws/);
  assert.match(h.ctx.confirms[0].message, /about 20s \(configured\)/);
  assert.equal(h.ctx.aborts, 0);
  assert.equal(h.swap.st.unloads, 0, "llama-swap swaps when the request arrives, not the guard");
  assert.deepEqual(states(h.bus), ["busy", "swapping"]);

  h.clock.t += 42_000;
  await h.tokens();
  assert.deepEqual(
    loadEntries(h.entries).map((e) => (e as { data: unknown }).data),
    [{ model: "qwen", seconds: 42, at: new Date(h.clock.t).toISOString() }],
  );
  assert.deepEqual(h.bus.at(-1)?.data, { state: "ready", detail: "qwen answered after 42s", model: "qwen" });
});

test("a swap confirm uses the measured load time from this session", async (t) => {
  const entries = [{ type: "custom", customType: LOAD_ENTRY, data: { model: "qwen", seconds: 37 } }];
  const h = await harness({ running: [{ model: "gemma", state: "ready" }], answer: false, entries });
  t.after(() => h.close());
  await h.request();
  assert.match(h.ctx.confirms[0].message, /about 37s \(measured\)/);
});

test("a load with nothing running publishes loading, then ready at the first token", async (t) => {
  const h = await harness({ running: [] });
  t.after(() => h.close());
  await h.request();
  assert.equal(h.ctx.confirms.length, 0);
  assert.equal(h.ctx.aborts, 0);
  assert.deepEqual(states(h.bus), ["loading"]);
  h.clock.t += 15_000;
  await h.tokens("thinking_delta");
  assert.deepEqual(states(h.bus), ["loading", "ready"]);
  assert.equal(loadEntries(h.entries).length, 1);
});

test("an assistant message that ends without a token records no load time", async (t) => {
  const h = await harness({ running: [] });
  t.after(() => h.close());
  await h.request();
  await h.assistantEnd();
  h.clock.t += 5_000;
  await h.tokens();
  assert.equal(loadEntries(h.entries).length, 0);
});

test("no VRAM refusal: a load the estimate calls short still goes through", async (t) => {
  const h = await harness({
    running: [],
    vram: { usedMiB: 15360, totalMiB: 16384 },
    models: { qwen: { vramMiB: 2048 } },
  });
  t.after(() => h.close());
  await h.request();
  assert.equal(h.ctx.aborts, 0);
  assert.equal(h.ctx.notes.filter((n) => n.type === "error").length, 0);
});

test("VRAM check counts the unload: a swap that frees enough is offered, not refused", async (t) => {
  const h = await harness({
    running: [{ model: "gemma", state: "ready" }],
    answer: true,
    vram: { usedMiB: 15360, totalMiB: 16384 },
    models: { qwen: { vramMiB: 2048 }, gemma: { vramMiB: 12000 } },
  });
  t.after(() => h.close());
  await h.request();
  assert.equal(h.ctx.confirms.length, 1);
  assert.equal(h.ctx.aborts, 0);
  assert.equal(h.ctx.notes.filter((n) => n.type === "error").length, 0);
});

test("unreachable node: one notify, then silence, and the request goes through unchecked", async (t) => {
  const h = await harness({
    url: await deadUrl(),
    vram: { usedMiB: 1, totalMiB: 16384 },
    models: { qwen: { vramMiB: 99999 } },
  });
  t.after(() => h.close());
  await h.request();
  await h.request();
  h.clock.t += 31_000; // the cooldown ends; the node is still down, but no second notify
  await h.request();
  assert.equal(h.ctx.aborts, 0);
  assert.equal(h.ctx.confirms.length, 0);
  const warnings = h.ctx.notes.filter((n) => n.type === "warning");
  assert.equal(warnings.length, 1);
  assert.match(warnings[0].message, /ws is unreachable/);
  assert.equal(h.bus.length, 0, "no state is published while the node is down");
});

test("unreachable node: /node reports it without a second notify", async (t) => {
  const h = await harness({ url: await deadUrl() });
  t.after(() => h.close());
  await h.request();
  await h.node();
  const last = h.ctx.notes.at(-1);
  assert.equal(last?.type, "info");
  assert.match(last?.message ?? "", /ws .*\n {2}unreachable: /);
  assert.equal(h.ctx.notes.filter((n) => n.type === "warning").length, 1);
});

test("a provider that is not local is not guarded", async (t) => {
  const h = await harness({ running: [{ model: "gemma", state: "ready" }], provider: "openai" });
  t.after(() => h.close());
  await h.request();
  assert.equal(h.swap.st.requests.length, 0);
  assert.equal(h.ctx.aborts, 0);
  assert.equal(h.bus.length, 0);
});

test("no UI: a swap cannot be confirmed, so the request is cancelled", async (t) => {
  const h = await harness({ running: [{ model: "gemma", state: "ready" }], hasUI: false, answer: true });
  t.after(() => h.close());
  await h.request();
  assert.equal(h.ctx.confirms.length, 0);
  assert.equal(h.ctx.aborts, 1);
  assert.equal(h.swap.st.unloads, 0);
});

test("a failing confirm fails closed: the request is cancelled and the error is shown", async (t) => {
  const h = await harness({ running: [{ model: "gemma", state: "ready" }], confirmError: "dialog broke" });
  t.after(() => h.close());
  await h.request();
  assert.equal(h.ctx.aborts, 1);
  assert.match(h.ctx.notes.at(-1)?.message ?? "", /check failed, request cancelled: dialog broke/);
  assert.equal(h.swap.st.unloads, 0);
});

test("/node shows running model, state, ttl, time loaded and VRAM", async (t) => {
  const h = await harness({
    running: [{ model: "gemma", state: "ready", ttl: 300 }],
    vram: { usedMiB: 14 * 1024, totalMiB: 16 * 1024 },
  });
  t.after(() => h.close());
  await h.node();
  const text = h.ctx.notes[0].message;
  assert.match(
    text,
    /^ws http:\/\/127\.0\.0\.1:\d+\n {2}gemma {2}state=ready {2}ttl=300s {2}loaded 0s\n {2}VRAM 14\.0 GiB used of 16\.0 GiB$/,
  );
  assert.equal(h.ctx.confirms.length, 0);
});

test("/node with no nodes configured says so", async (t) => {
  const h = await harness({ config: { "node-guard": {} } });
  t.after(() => h.close());
  await h.node();
  assert.equal(h.ctx.notes[0].message, "node-guard: no nodes configured");
});

test("/unload: declining keeps the model loaded", async (t) => {
  const h = await harness({ running: [{ model: "gemma", state: "ready", ttl: 60 }], answer: false });
  t.after(() => h.close());
  await h.unload();
  assert.equal(h.ctx.confirms.length, 1);
  assert.equal(h.ctx.confirms[0].title, "Unload gemma from ws?");
  assert.equal(h.swap.st.unloads, 0);
  assert.equal(h.swap.st.running.length, 1);
  assert.deepEqual(channels(h.bus), ["spidair:blocked", "spidair:unblocked"]);
  assert.equal(h.ctx.notes.at(-1)?.message, "ws: kept gemma");
});

test("/unload: accepting calls /unload once", async (t) => {
  const h = await harness({ running: [{ model: "gemma", state: "ready", ttl: 60 }], answer: true });
  t.after(() => h.close());
  await h.unload();
  assert.equal(h.swap.st.unloads, 1);
  assert.equal(h.swap.st.running.length, 0);
  assert.equal(h.ctx.notes.at(-1)?.message, "ws: unloaded gemma");
});

test("/unload with nothing loaded asks nothing", async (t) => {
  const h = await harness({ running: [] });
  t.after(() => h.close());
  await h.unload();
  assert.equal(h.ctx.confirms.length, 0);
  assert.equal(h.ctx.notes.at(-1)?.message, "ws: nothing loaded");
});

test("session_shutdown is idempotent and clears a pending measurement", async (t) => {
  const h = await harness({ running: [] });
  t.after(() => h.close());
  await h.request();
  await h.shutdown();
  await h.shutdown();
  h.clock.t += 1_000;
  await h.tokens();
  assert.equal(loadEntries(h.entries).length, 0);
});
