// subagents-bridge: connects spidair to pi-subagents (pinned, see lib/subagents/config.mjs and docs/SUBAGENTS.md).
// - Channels for the mascot and the status line: spidair:swarm {waiting} and spidair:swarm-count {total, running, blocked}.
//   They come from the package's status RPC, read when subagent:jobs-changed or agent_settled fires (debounced).
// - Settings page rows (namespace "subagents"). A change is written to the package config and settings.json,
//   and takes effect at the next session start, because the package reads those files when it loads.
// - GPU gate: a tool_call hook on the subagent tool (gpu-gate.ts). Heavy local models never load beside the loaded one.
// - Worktree cwd: a subagent call with worktree isolation from a folder that is not a git repo runs from the repo the task
//   names, or is blocked with the folder and the fix (lib/subagents/worktrees.mjs checkWorktreeCwd).
// - Worktree sweep: merged and clean pi-subagents worktrees and branches are removed at session start, after a git merge in
//   bash, and when the package reports a job change (lib/subagents/worktrees.mjs sweepMergedWorktrees), at most once a
//   minute. Off in children.
// Pi API (docs/extensions.md): pi.events (channels and the package RPC), pi.on("tool_call") returning { block, reason },
//   session_start, session_shutdown, agent_settled. The package's own docs: docs/extension-api.md (RPC and events).
import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { loadConfig } from "../_shared/config.ts";
import { registerSettingRows, type SettingRow } from "../_shared/settings-page.ts";
import { parseConfig } from "../node-guard/guard.ts";
import { running } from "../node-guard/llamaswap.ts";
import { DEFAULT_SUBAGENT_SETTINGS, MODES, normalizeSubagentSettings, writeSubagentFiles, type SubagentSettings } from "../../lib/subagents/config.mjs";
import { checkWorktreeCwd, commandRepoDirs, createSweepLimiter, expandHome, looksLikeMerge, sweepMergedWorktrees } from "../../lib/subagents/worktrees.mjs";
import { countsFrom, type SubagentCounts } from "./counts.ts";
import { gateSubagentInput } from "./gpu-gate.ts";

export const SWARM_CHANNEL = "spidair:swarm";
export const SWARM_COUNT_CHANNEL = "spidair:swarm-count";
export const MODEL_STATE_CHANNEL = "spidair:model-state";
const JOBS_CHANGED = "subagent:jobs-changed";
const RPC_REQUEST = "subagents:rpc:v1:request";
const RPC_REPLY_PREFIX = "subagents:rpc:v1:reply:";
const SUBAGENT_TOOL = "subagent";
const NAMESPACE = "subagents";
const SETTINGS_GROUP = "Sub agents";
const DEBOUNCE_MS = 250;
// How long the sweep waits after a trigger, so session start and a burst of job events share one sweep.
const SWEEP_DELAY_MS = 3000;
const RPC_TIMEOUT_MS = 5000;
const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const NO_CHILDREN: SubagentCounts = { total: 0, running: 0, blocked: 0 };
// Model-state events that mean a model is (or is becoming) resident on the node.
const RESIDENT_STATES: Record<string, true> = { ready: true, loading: true, swapping: true };

const isObject = (v: unknown): v is Record<string, unknown> => v !== null && typeof v === "object" && !Array.isArray(v);

/** Model ids in Pi's settings: subagents.defaultModel and the per-agent model overrides. Unreadable settings give none. */
function settingsModels(agentDir: string | undefined): { agentModels: Record<string, string>; defaultModel?: string } {
  if (!agentDir) return { agentModels: {} };
  try {
    const parsed: unknown = JSON.parse(readFileSync(join(agentDir, "settings.json"), "utf8"));
    const sub = isObject(parsed) && isObject(parsed.subagents) ? parsed.subagents : {};
    const agentModels: Record<string, string> = {};
    const overrides = isObject(sub.agentOverrides) ? sub.agentOverrides : {};
    for (const [name, value] of Object.entries(overrides)) {
      if (isObject(value) && typeof value.model === "string") agentModels[name] = value.model;
    }
    return { agentModels, defaultModel: typeof sub.defaultModel === "string" ? sub.defaultModel : undefined };
  } catch {
    return { agentModels: {} };
  }
}

const MODE_HELP = "flat: children cannot start children. lead: the built-in delegate may start children (depth 2). Takes effect at the next session start.";
const DEPTH_HELP = "How deep children may nest. 0 follows the mode (flat 1, lead 2). Takes effect at the next session start.";

export default function subagentsBridge(pi: ExtensionAPI): void {
  const agentDir = process.env.SPIDAIR_CODING_AGENT_DIR;
  let current: SubagentSettings = normalizeSubagentSettings(loadConfig(NAMESPACE, { ...DEFAULT_SUBAGENT_SETTINGS }));
  let lastCounts = "";
  let disposed = false;
  let debounce: NodeJS.Timeout | undefined;
  let inflight = false;
  let again = false;
  // Last model the node-guard channel reported resident. Undefined until node-guard has reported one.
  let lastResident: string | undefined;
  // Worktree sweep: folders whose repo is swept, one sweep at a time, the last context for notices.
  // A child never sweeps: it would remove its siblings' finished worktrees under the parent's feet.
  const sweepOn = process.env.PI_SUBAGENT_CHILD !== "1" && process.env.SPIDAIR_WORKTREE_SWEEP !== "0";
  const sweepDirs = new Set<string>();
  const sweepLimiter = createSweepLimiter();
  let sweepTimer: NodeJS.Timeout | undefined;
  let sweeping: Promise<void> = Promise.resolve();
  let sweepCtx: { hasUI?: boolean; ui?: { notify?: (msg: string, level: string) => void } } | undefined;

  const runSweep = async (): Promise<void> => {
    const seen = new Set<string>();
    for (const dir of [...sweepDirs]) {
      if (disposed) return;
      const r = await sweepMergedWorktrees(dir);
      if (r.repo === undefined || seen.has(r.repo)) continue;
      seen.add(r.repo);
      const lines = [
        ...r.removed.map((w) => `removed merged worktree ${w.path} (${w.branch})`),
        ...r.branchesDeleted.filter((b) => !r.removed.some((w) => w.branch === b)).map((b) => `deleted merged branch ${b}`),
        ...r.errors,
      ];
      if (lines.length > 0 && sweepCtx?.hasUI) sweepCtx.ui?.notify?.(`subagents: ${lines.join("; ")}`, r.errors.length > 0 ? "warning" : "info");
    }
  };

  // A sweep runs SWEEP_DELAY_MS after a trigger, so a burst of job events costs one sweep, and at most once a minute
  // (createSweepLimiter). A trigger inside that minute stays held for the next slot.
  function armSweep(): void {
    if (sweepTimer !== undefined || disposed || !sweepLimiter.isPending()) return;
    const wait = sweepLimiter.dueIn();
    sweepTimer = setTimeout(() => {
      sweepTimer = undefined;
      if (!sweepLimiter.take()) {
        armSweep(); // the clock kept the slot out of reach: wait for it, the request is still held
        return;
      }
      sweeping = sweeping.then(runSweep).catch(() => undefined);
    }, wait === 0 ? SWEEP_DELAY_MS : wait);
    sweepTimer.unref?.();
  }

  const scheduleSweep = (dirs: string[], ctx: unknown): void => {
    if (!sweepOn) return;
    for (const d of dirs) if (typeof d === "string" && d !== "") sweepDirs.add(resolve(d));
    if (isObject(ctx)) sweepCtx = ctx as typeof sweepCtx;
    if (sweepDirs.size === 0 || disposed) return;
    sweepLimiter.request();
    armSweep();
  };

  const publish = (counts: SubagentCounts): void => {
    const key = `${counts.total}|${counts.running}|${counts.blocked}`;
    if (key === lastCounts) return;
    lastCounts = key;
    pi.events.emit(SWARM_COUNT_CHANNEL, counts);
    pi.events.emit(SWARM_CHANNEL, { waiting: counts.total > 0 });
  };

  // One status RPC at a time. A request that arrives meanwhile runs once more after the reply.
  const refresh = (): void => {
    if (disposed) return;
    if (inflight) {
      again = true;
      return;
    }
    inflight = true;
    const requestId = randomUUID();
    let off: (() => void) | undefined;
    let timer: NodeJS.Timeout | undefined;
    const finish = (): void => {
      clearTimeout(timer);
      off?.();
      inflight = false;
      if (again) {
        again = false;
        schedule();
      }
    };
    off = pi.events.on(`${RPC_REPLY_PREFIX}${requestId}`, (reply: unknown) => {
      finish();
      if (isObject(reply) && reply.success === true) publish(countsFrom(reply.data));
    });
    // No reply means pi-subagents is not loaded. The mascot then keeps its last state.
    timer = setTimeout(finish, RPC_TIMEOUT_MS);
    timer.unref?.();
    pi.events.emit(RPC_REQUEST, { version: 1, requestId, method: "status" });
  };

  function schedule(delay = DEBOUNCE_MS): void {
    if (disposed || debounce !== undefined) return;
    debounce = setTimeout(() => {
      debounce = undefined;
      refresh();
    }, delay);
    debounce.unref?.();
  }

  const applyRow = (key: keyof SubagentSettings, value: unknown): void => {
    current = normalizeSubagentSettings({ ...current, [key]: value });
    if (agentDir) writeSubagentFiles(agentDir, current, ROOT);
  };

  const rows = (): SettingRow[] => {
    const numberRow = (key: keyof SubagentSettings, label: string, help: string, min: number, max: number, step: number, warn?: (v: unknown) => string | undefined): SettingRow => ({
      id: `subagents.${key}`,
      group: SETTINGS_GROUP,
      label,
      kind: "number",
      min,
      max,
      step,
      help,
      value: () => current[key],
      set: (v) => applyRow(key, v),
      warn,
      save: { namespace: NAMESPACE, key },
    });
    return [
      {
        id: "subagents.mode",
        group: SETTINGS_GROUP,
        label: "Mode",
        kind: "choice",
        choices: MODES,
        help: MODE_HELP,
        value: () => current.mode,
        set: (v) => applyRow("mode", v),
        save: { namespace: NAMESPACE, key: "mode" },
      },
      numberRow("maxDepth", "Max depth", DEPTH_HELP, 0, 3, 1, (v) => (typeof v === "number" && v > 2 ? "depth above 2 is not tested" : undefined)),
      numberRow("maxSpawnsPerRun", "Spawns per run", "Children one top-level run may start. Takes effect at the next session start.", 1, 100000, 8),
      numberRow("maxSpawnsPerSession", "Spawns per session", "Children one session may start in total. 0 is unlimited. Takes effect at the next session start.", 0, 100000, 10),
      numberRow("maxActiveRuns", "Active runs", "Top-level background runs at once. 0 is unlimited. Takes effect at the next session start.", 0, 1000, 1),
      numberRow("globalConcurrency", "Concurrency", "Children running at once. Takes effect at the next session start.", 1, 1000, 1),
      numberRow("tokenBudget", "Token budget", "Reported tokens a session may spend on children (hard limit, 0 is none). Takes effect at the next session start.", 0, 1_000_000_000, 100000),
    ];
  };

  registerSettingRows("subagents-bridge", rows);

  // Remembers what node-guard last made resident. Only the three states that mean a model is loaded or loading count.
  pi.events.on(MODEL_STATE_CHANNEL, (data: unknown) => {
    if (!isObject(data) || typeof data.state !== "string" || RESIDENT_STATES[data.state] !== true) return;
    if (typeof data.model === "string") lastResident = data.model;
  });

  // Children change the mascot and the count. The package says so when a job starts, moves, or finishes.
  // A job change can be a worker that finished after its branch was merged: sweep the repos seen so far.
  pi.events.on(JOBS_CHANGED, () => {
    schedule();
    scheduleSweep([], undefined);
  });
  pi.on("agent_settled", () => schedule());

  // A merge in bash: sweep the repo it ran in (the session cwd, git -C <dir>, cd <dir>).
  pi.on("tool_result", (event: unknown, ctx: unknown) => {
    if (!isObject(event) || event.toolName !== "bash" || event.isError === true || !isObject(event.input)) return undefined;
    const command = event.input.command;
    if (typeof command !== "string" || !looksLikeMerge(command)) return undefined;
    const cwd = isObject(ctx) && typeof ctx.cwd === "string" ? ctx.cwd : process.cwd();
    scheduleSweep([cwd, ...commandRepoDirs(command, cwd)], ctx);
    return undefined;
  });

  pi.on("session_start", (_event: unknown, ctx: unknown) => {
    disposed = false;
    if (isObject(ctx) && typeof ctx.cwd === "string") scheduleSweep([ctx.cwd], ctx);
    current = normalizeSubagentSettings(loadConfig(NAMESPACE, { ...DEFAULT_SUBAGENT_SETTINGS }));
    lastCounts = "";
    publish(NO_CHILDREN);
    schedule(0);
  });

  pi.on("session_shutdown", () => {
    disposed = true;
    clearTimeout(debounce);
    debounce = undefined;
    clearTimeout(sweepTimer);
    sweepTimer = undefined;
  });

  pi.on("tool_call", async (event, ctx) => {
    if (event.toolName !== SUBAGENT_TOOL) return undefined;
    // Worktree isolation needs a git repo. From a folder that is not one, use the repo the task names, or say what to pass.
    const baseCwd = typeof ctx?.cwd === "string" ? ctx.cwd : process.cwd();
    const where = await checkWorktreeCwd(event.input, baseCwd);
    if (where?.block !== undefined) return { block: true, reason: where.block };
    if (where?.cwd !== undefined && isObject(event.input)) {
      event.input.cwd = where.cwd;
      if (ctx?.hasUI) ctx.ui.notify(where.note, "info");
    }
    if (isObject(event.input) && event.input.action === undefined) {
      // A model writes cwd as ~/src/dev/x: expand it, or resolve() makes it a folder of that name under the session cwd.
      const launchCwd = typeof event.input.cwd === "string" ? resolve(baseCwd, expandHome(event.input.cwd)) : baseCwd;
      if (sweepOn) sweepDirs.add(launchCwd); // swept later, when its jobs change
    }
    const cfg = parseConfig(loadConfig("node-guard", { nodes: {}, models: {} }));
    const models = settingsModels(agentDir);
    try {
      const reason = await gateSubagentInput(event.input, {
        cfg,
        ...models,
        loadedOn: async (node: string): Promise<string[]> => {
          if (lastResident !== undefined) return [lastResident];
          const url = cfg.nodes[node]?.url;
          if (url === undefined) throw new Error(`no llama-swap URL for node ${node}`);
          const list = await running(url, { signal: ctx.signal });
          return list.filter((m) => m.state !== "stopping").map((m) => m.model);
        },
      });
      return reason === undefined ? undefined : { block: true, reason };
    } catch (err) {
      const why = err instanceof Error ? err.message : String(err);
      return { block: true, reason: `subagent blocked: the GPU state could not be read (${why}). Retry when the local node answers, or use a cloud model.` };
    }
  });
}
