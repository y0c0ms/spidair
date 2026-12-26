// node-guard: llama-swap and VRAM awareness for local models.
// Pi API used (docs: node_modules/@earendil-works/pi-coding-agent/docs/extensions.md):
//   session_start, session_shutdown ("Session Events"): config and load-time memory per session.
//   before_provider_request ("#### before_provider_request"): awaited before each request is sent. It runs for every
//     run: user prompts, triggerTurn messages and tool-loop continuations. Returning undefined keeps the payload.
//     ctx.abort() cancels the request ("ExtensionContext" abort()). Handler errors are only logged, so the handler
//     catches its own errors and fails closed. This is why it is the hook, not before_agent_start (no cancel result)
//     or input (only typed input, and `handled` swallows the prompt).
//   message_update, message_end ("#### message_start / message_update / message_end"): first streamed token ends a load timer.
//   pi.events ("pi.events"): spidair:model-state, spidair:blocked, spidair:unblocked.
//   pi.appendEntry ("pi.appendEntry(customType, data?)"): load-time memory. Restored with ctx.sessionManager.getEntries().
//   ctx.ui.confirm with { signal } ("ExtensionUIDialogOptions"), ctx.ui.notify, ctx.hasUI, ctx.model, ctx.signal.
//   pi.registerCommand ("pi.registerCommand(name, options)").
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { loadConfig } from "../_shared/config.ts";
import { decide, fmtSeconds, nodeForProvider, parseConfig, type GuardConfig, type NodeConfig } from "./guard.ts";
import { field, running as fetchRunning, unload as fetchUnload, type RunningModel } from "./llamaswap.ts";
import { readVram, type Vram } from "./vram.ts";

export type ModelState = "loading" | "ready" | "swapping" | "busy";

export const LOAD_ENTRY = "node-guard-load";
const TOKEN_EVENTS: Record<string, true> = { text_delta: true, thinking_delta: true, toolcall_delta: true };
// After a failed poll, a node is not polled again for this long. One notify per outage.
const DOWN_COOLDOWN_MS = 30_000;
const DEFAULTS = { nodes: {}, models: {} };

interface Pending {
  model: string;
  start: number;
}

interface Session {
  cfg: GuardConfig;
  // model -> last measured seconds from request to first streamed token
  measured: Map<string, number>;
  // node -> model -> time (ms) node-guard first saw it loaded
  since: Map<string, Map<string, number>>;
  pending?: Pending;
  // node -> time (ms) before which the node is not polled
  down: Map<string, number>;
  downNotified: Set<string>;
  vramWarned: Set<string>;
}

export interface GuardDeps {
  now: () => number;
}

type Probe = { ok: true; running: RunningModel[] } | { ok: false; reason: string };

const errText = (err: unknown): string => (err instanceof Error ? err.message : String(err));

function newSession(cfg: GuardConfig, measured: Map<string, number>): Session {
  return {
    cfg,
    measured,
    since: new Map(),
    down: new Map(),
    downNotified: new Set(),
    vramWarned: new Set(),
  };
}

// Last measured load time per model, from this session's custom entries.
function restoreMeasured(ctx: ExtensionContext): Map<string, number> {
  const out = new Map<string, number>();
  for (const entry of ctx.sessionManager.getEntries()) {
    if (entry.type !== "custom" || entry.customType !== LOAD_ENTRY) continue;
    const model = field(entry.data, "model");
    const seconds = field(entry.data, "seconds");
    if (typeof model === "string" && typeof seconds === "number") out.set(model, seconds);
  }
  return out;
}

export function nodeGuard(pi: ExtensionAPI, deps: Partial<GuardDeps> = {}): void {
  const now = deps.now ?? Date.now;
  let s = newSession(parseConfig({}), new Map());
  // Requests are checked one at a time, so two requests cannot open two confirms.
  let chain: Promise<unknown> = Promise.resolve();

  // model is the llama-swap model id the state is about (absent for busy states that name none).
  const publish = (state: ModelState, detail?: string, model?: string): void => {
    pi.events.emit("spidair:model-state", model === undefined ? { state, detail } : { state, detail, model });
  };

  const serialize = <T>(fn: () => Promise<T>): Promise<T> => {
    const run = chain.then(fn);
    chain = run.catch(() => undefined);
    return run;
  };

  // Records when each model was first seen loaded. llama-swap does not report load times.
  function observe(node: string, running: RunningModel[]): void {
    const prev = s.since.get(node) ?? new Map<string, number>();
    const next = new Map<string, number>();
    for (const r of running) {
      if (r.state !== "stopping") next.set(r.model, prev.get(r.model) ?? now());
    }
    s.since.set(node, next);
  }

  function loadedFor(node: string, model: string): number | undefined {
    const t = s.since.get(node)?.get(model);
    return t === undefined ? undefined : (now() - t) / 1000;
  }

  // One GET /running. Never throws.
  async function probe(name: string, node: NodeConfig, ctx: ExtensionContext): Promise<Probe> {
    try {
      const list = await fetchRunning(node.url, { signal: ctx.signal });
      observe(name, list);
      s.down.delete(name);
      s.downNotified.delete(name);
      return { ok: true, running: list };
    } catch (err) {
      return { ok: false, reason: errText(err) };
    }
  }

  // Request path. A node that failed recently is skipped until its cooldown ends.
  async function poll(name: string, node: NodeConfig, ctx: ExtensionContext): Promise<RunningModel[] | undefined> {
    const retryAt = s.down.get(name);
    if (retryAt !== undefined && now() < retryAt) return undefined;
    const p = await probe(name, node, ctx);
    if (p.ok) return p.running;
    if (ctx.signal?.aborted) return undefined;
    s.down.set(name, now() + DOWN_COOLDOWN_MS);
    if (!s.downNotified.has(name)) {
      s.downNotified.add(name);
      ctx.ui.notify(
        `node-guard: ${name} is unreachable (${p.reason}). Model checks pause for 30 s and requests go through unchecked.`,
        "warning",
      );
    }
    return undefined;
  }

  // VRAM readings exist only on the workstation. A node without the files is not checked.
  function nodeVram(name: string, node: NodeConfig, ctx: ExtensionContext): Vram | undefined {
    const used = node.vramUsedPath;
    const total = node.vramTotalPath;
    if (used === undefined || total === undefined) return undefined;
    const v = readVram(used, total);
    if (!v && !s.vramWarned.has(name)) {
      s.vramWarned.add(name);
      ctx.ui.notify(`node-guard: VRAM files for ${name} cannot be read. The VRAM check is skipped.`, "warning");
    }
    return v;
  }

  function expectedLoad(model: string): string {
    const measured = s.measured.get(model);
    if (measured !== undefined) return `about ${fmtSeconds(measured)} (measured)`;
    const configured = s.cfg.models[model]?.loadSeconds;
    if (configured !== undefined) return `about ${fmtSeconds(configured)} (configured)`;
    return "of unknown length (not measured yet)";
  }

  // Publishes spidair:blocked while a confirm is open, so herdr can show the pane as blocked.
  async function confirmBlocking(ctx: ExtensionContext, title: string, message: string): Promise<boolean> {
    pi.events.emit("spidair:blocked", { message: title });
    try {
      return await ctx.ui.confirm(title, message, { signal: ctx.signal });
    } finally {
      pi.events.emit("spidair:unblocked", {});
    }
  }

  async function confirmSwap(ctx: ExtensionContext, node: string, target: string, others: RunningModel[]): Promise<boolean> {
    const names = others.map((o) => o.model).join(", ");
    if (!ctx.hasUI) {
      // Headless runs (benchmarks, scripts) have nobody to ask. They swap only when the caller opts in with SPIDAIR_ALLOW_SWAP=1.
      if (process.env.SPIDAIR_ALLOW_SWAP === "1") {
        publish("swapping", `unloading ${names} to load ${target} (SPIDAIR_ALLOW_SWAP=1)`, target);
        return true;
      }
      publish("busy", `${names} stays loaded: no UI to confirm the swap (set SPIDAIR_ALLOW_SWAP=1 to allow)`);
      return false;
    }
    const held = loadedFor(node, others[0].model);
    const heldText = held === undefined ? "is loaded" : `has been loaded for ${fmtSeconds(held)}`;
    const title = `Unload ${names} to load ${target}?`;
    const message = `${names} ${heldText} on ${node}. Loading ${target} takes ${expectedLoad(target)}.`;
    publish("busy", `waiting for confirm: unload ${names}`);
    const ok = await confirmBlocking(ctx, title, message);
    if (!ok) {
      publish("busy", `${names} kept loaded: request cancelled`);
      ctx.ui.notify(`Cancelled. ${names} stays loaded on ${node}.`, "info");
      return false;
    }
    publish("swapping", `unloading ${names} to load ${target}`, target);
    return true;
  }

  // Returns false when the request must not start.
  function guardRequest(ctx: ExtensionContext): Promise<boolean> {
    const model = ctx.model;
    const hit = model ? nodeForProvider(s.cfg, model.provider) : undefined;
    if (!model || !hit) return Promise.resolve(true);
    const [name, node] = hit;
    return serialize(async () => {
      const running = await poll(name, node, ctx);
      if (!running) return true;
      const d = decide({ running, target: model.id, vram: nodeVram(name, node, ctx), models: s.cfg.models });
      switch (d.kind) {
        case "ready":
          publish("ready", model.id, model.id);
          return true;
        case "swap":
          if (!(await confirmSwap(ctx, name, model.id, d.others))) return false;
          break;
        case "loading":
          publish("loading", `${model.id} is already loading`, model.id);
          break;
        case "load":
          publish("loading", `loading ${model.id}`, model.id);
          break;
      }
      s.pending = { model: model.id, start: now() };
      return true;
    });
  }

  pi.on("session_start", (_event, ctx) => {
    s = newSession(parseConfig(loadConfig("node-guard", DEFAULTS)), restoreMeasured(ctx));
  });

  pi.on("session_shutdown", () => {
    s.pending = undefined;
  });

  pi.on("before_provider_request", async (_event, ctx) => {
    let ok = false;
    try {
      ok = await guardRequest(ctx);
    } catch (err) {
      ctx.ui.notify(`node-guard: check failed, request cancelled: ${errText(err)}`, "error");
    }
    if (!ok) ctx.abort();
    return undefined;
  });

  pi.on("message_update", (event) => {
    const p = s.pending;
    if (!p || TOKEN_EVENTS[event.assistantMessageEvent.type] !== true) return;
    s.pending = undefined;
    const seconds = Math.round((now() - p.start) / 100) / 10;
    s.measured.set(p.model, seconds);
    pi.appendEntry(LOAD_ENTRY, { model: p.model, seconds, at: new Date(now()).toISOString() });
    publish("ready", `${p.model} answered after ${seconds}s`, p.model);
  });

  // A request that ends before any token leaves no load time to record.
  pi.on("message_end", (event) => {
    if (s.pending && event.message.role === "assistant") s.pending = undefined;
  });

  pi.registerCommand("node", {
    description: "Show the llama-swap nodes: running model, state, ttl and VRAM",
    handler: async (_args, ctx) => {
      const names = Object.keys(s.cfg.nodes);
      if (names.length === 0) {
        ctx.ui.notify("node-guard: no nodes configured", "info");
        return;
      }
      const gib = (mib: number): string => `${(mib / 1024).toFixed(1)} GiB`;
      const lines: string[] = [];
      for (const name of names) {
        const node = s.cfg.nodes[name];
        lines.push(`${name} ${node.url}`);
        const p = await probe(name, node, ctx);
        if (!p.ok) {
          lines.push(`  unreachable: ${p.reason}`);
        } else if (p.running.length === 0) {
          lines.push("  nothing loaded");
        }
        if (p.ok) {
          for (const r of p.running) {
            const held = loadedFor(name, r.model);
            const heldText = held === undefined ? "" : `  loaded ${fmtSeconds(held)}`;
            lines.push(`  ${r.model}  state=${r.state}  ttl=${r.ttl ?? "-"}s${heldText}`);
          }
        }
        if (node.vramUsedPath !== undefined && node.vramTotalPath !== undefined) {
          const v = readVram(node.vramUsedPath, node.vramTotalPath);
          lines.push(v ? `  VRAM ${gib(v.usedMiB)} used of ${gib(v.totalMiB)}` : "  VRAM: files not readable");
        }
      }
      ctx.ui.notify(lines.join("\n"), "info");
    },
  });

  pi.registerCommand("unload", {
    description: "Unload the llama-swap model on the current node (asks first)",
    handler: async (_args, ctx) => {
      const names = Object.keys(s.cfg.nodes);
      const provider = ctx.model?.provider;
      const local = provider ? names.filter((n) => s.cfg.nodes[n].localProviders.includes(provider)) : [];
      const targets = local.length > 0 ? local : names;
      if (targets.length === 0) {
        ctx.ui.notify("node-guard: no nodes configured", "info");
        return;
      }
      for (const name of targets) {
        const node = s.cfg.nodes[name];
        const p = await probe(name, node, ctx);
        if (!p.ok) {
          ctx.ui.notify(`${name} is unreachable: ${p.reason}`, "warning");
          continue;
        }
        const loaded = p.running.filter((r) => r.state !== "stopping");
        if (loaded.length === 0) {
          ctx.ui.notify(`${name}: nothing loaded`, "info");
          continue;
        }
        const list = loaded.map((r) => r.model).join(", ");
        if (!ctx.hasUI) {
          ctx.ui.notify(`${name}: ${list} stays loaded (no UI to confirm)`, "warning");
          continue;
        }
        const held = loadedFor(name, loaded[0].model);
        const heldText = held === undefined ? "is loaded" : `has been loaded for ${fmtSeconds(held)}`;
        const ok = await confirmBlocking(
          ctx,
          `Unload ${list} from ${name}?`,
          `${list} ${heldText}. Another client may be using it. The next request for it reloads it.`,
        );
        if (!ok) {
          ctx.ui.notify(`${name}: kept ${list}`, "info");
          continue;
        }
        try {
          await fetchUnload(node.url, { signal: ctx.signal });
          ctx.ui.notify(`${name}: unloaded ${list}`, "info");
        } catch (err) {
          ctx.ui.notify(`${name}: unload failed: ${errText(err)}`, "error");
        }
      }
    },
  });
}

export default function (pi: ExtensionAPI): void {
  nodeGuard(pi);
}
