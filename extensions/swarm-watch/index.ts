// swarm-watch: reports dead, orphaned and stalled pi-subagents runs to the main session and answers the swarm_status tool.
// Every 15 s it scans the run dirs (model.ts), classifies each node, and sends one notice per transition into a
// problem state (SWARM-WATCH.md section 9). It only reports: no kill, no resume, no repair.
// Children (PI_SUBAGENT_CHILD=1) run no watcher and do not register the tool, like subagents-bridge.
// Pi APIs (docs/extensions.md): pi.registerTool, pi.sendMessage (customType, display, deliverAs, triggerTurn),
//   pi.on session_start / agent_settled / session_shutdown, ctx.isIdle(), ctx.hasUI and ctx.ui.notify.
import { existsSync } from "node:fs";
import { StringEnum } from "@earendil-works/pi-ai";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import { configPath, loadConfig, userConfigPath } from "../_shared/config.ts";
import { asyncRunsRoot } from "../subagents-tree/model.ts";
import { formatStatusTable } from "./format.ts";
import { buildForest, countDescendants, liveEnv, newScanCache, notify, procParents, scanRuns, type Env, type ScanCache } from "./model.ts";

export const WATCH_INTERVAL_MS = 15_000;
export const NOTICE_TYPE = "swarm-watch";
export const TOOL_NAME = "swarm_status";
const CONFIG_NS = "swarm-watch";
// Minutes for the child-quiet threshold and the tool default, and the model stream gap (SWARM-WATCH.md section 6).
// streamGapMinutes was 2: a reasoning model thinking through a long turn, or a slow provider, went over it and
// every such turn was reported as a stall. 8 still fires well inside a normal turn budget.
const DEFAULTS = { stallMinutes: 20, streamGapMinutes: 8, toolMinutes: 45 };
const ENV_KEYS = { stallMinutes: "SWARM_WATCH_STALL_MINUTES", streamGapMinutes: "SWARM_WATCH_STREAM_GAP_MINUTES", toolMinutes: "SWARM_WATCH_TOOL_MINUTES" } as const;
const MIN_MS = 60_000;

export type Only = "problems" | "active" | "all";
export interface StatusParams {
  root?: string;
  only?: Only;
}
export interface Thresholds {
  streamStallMs: number;
  toolStallMs: number;
  childQuietMs: number;
}

// Everything the core touches from outside. Tests inject fakes; the default export wires the live ones.
export interface WatchDeps {
  runsRoot: string;
  now(): number;
  bootId?: string;
  pidAlive(pid: number, bootId?: string): boolean;
  // The current session's file: notices cover only the runs this session launched (and their subtrees).
  // Undefined (no session file) means no notices at all; the swarm_status tool still shows every run.
  ownerSession?(): string | undefined;
  // (pid, ppid) pairs of live processes; read once per scan to see a lead's blocking workers. Optional (tests).
  liveDescendants?(): Array<[number, number]>;
  thresholds: Thresholds;
  // True when Pi is not running an agent turn. Decides how a notice is queued.
  idle(): boolean;
  send(content: string, options: { deliverAs: "steer" | "followUp"; triggerTurn?: boolean }): void;
  log(message: string): void;
}

export interface Watcher {
  // Records the current states silently, so a run that is already dead or stalled at start is not reported.
  prime(): void;
  tick(): void;
  status(params: StatusParams): string;
}

// One /proc read per scan, shared by every node of that scan.
function onceProcSnapshot(read: () => Array<[number, number]>): (pid: number) => number {
  let snap: Array<[number, number]> | undefined;
  return (pid) => countDescendants(pid, () => (snap ??= read()));
}

const errText = (e: unknown): string => (e instanceof Error ? e.message : String(e));

// The core: one scan cache shared by the ticks and the tool, so a tool call right after a tick is cheap.
export function createWatcher(deps: WatchDeps): Watcher {
  const cache: ScanCache = newScanCache();
  let prev = new Map<string, string>();
  // Session guard: a run/state notice is sent at most once per session, even when a run drops out of one scan and
  // comes back (that repeated the same DEAD notice on every message), and problems present at session start are never sent.
  const sent = new Set<string>();
  const logged = new Set<string>();
  // A failure is logged once per distinct message; the watcher keeps going.
  const logOnce = (message: string): void => {
    if (logged.has(message)) return;
    logged.add(message);
    deps.log(message);
  };
  const envNow = (): Env => ({
    now: deps.now(),
    bootId: deps.bootId,
    pidAlive: deps.pidAlive,
    streamStallMs: deps.thresholds.streamStallMs,
    toolStallMs: deps.thresholds.toolStallMs,
    childQuietMs: deps.thresholds.childQuietMs,
    liveDescendants: deps.liveDescendants ? onceProcSnapshot(deps.liveDescendants) : undefined,
  });
  const forest = () => buildForest(scanRuns(deps.runsRoot, cache).runs, envNow());
  // Only this session's own runs: another session's leads are not news here.
  const mine = () => {
    const owner = deps.ownerSession ? deps.ownerSession() : undefined;
    if (deps.ownerSession && owner === undefined) return [];
    return deps.ownerSession ? forest().filter((n) => n.info.ownerSession === owner) : forest();
  };

  const deliver = (text: string): void => {
    // Idle: stored and shown now, no model turn (no spend, no surprise action); it reaches the model with the next prompt.
    // Busy: steer, so the running model sees it after its current tool calls.
    const options = deps.idle() ? { deliverAs: "followUp" as const, triggerTurn: false } : { deliverAs: "steer" as const };
    try {
      deps.send(text, options);
    } catch (err) {
      logOnce(`could not send a swarm notice: ${errText(err)}`);
    }
  };

  return {
    prime() {
      try {
        const first = notify(mine(), new Map());
        prev = first.nextMap;
        // Problems that already exist when the session starts are history: remember them as already sent.
        for (const n of first.notices) sent.add(n.key);
      } catch (err) {
        logOnce(`scan failed: ${errText(err)}`);
      }
    },
    tick() {
      try {
        const { notices, nextMap } = notify(mine(), prev);
        prev = nextMap;
        for (const n of notices) {
          if (sent.has(n.key)) continue;
          sent.add(n.key);
          deliver(n.text);
        }
      } catch (err) {
        logOnce(`scan failed: ${errText(err)}`);
      }
    },
    status(params) {
      return formatStatusTable(forest(), { root: params.root, only: params.only ?? "active" });
    },
  };
}

// The watcher runs only in an interactive TUI session. Pi sets ctx.mode from the run mode (interactive-mode.js: "tui";
// print-mode.js: "print" (-p, or stdin/stdout not a TTY); json; rpc-mode.js: "rpc"). rpc has a UI, so hasUI alone is not enough.
export function isInteractive(c: Pick<ExtensionContext, "mode" | "hasUI">): boolean {
  return c.mode === "tui" && c.hasUI === true;
}

function minutesOf(v: unknown, fallback: number): number {
  return typeof v === "number" && Number.isFinite(v) && v > 0 ? v : fallback;
}

// Config wins. The environment is read only when no config file exists (the file cannot be read, or was never written).
export function thresholdsFrom(read: (ns: string, d: Record<string, unknown>) => Record<string, unknown>, noFile: boolean, env: NodeJS.ProcessEnv): Thresholds {
  const cfg = read(CONFIG_NS, { ...DEFAULTS });
  const pick = (k: keyof typeof DEFAULTS): number =>
    noFile ? minutesOf(Number(env[ENV_KEYS[k]]), DEFAULTS[k]) : minutesOf(cfg[k], DEFAULTS[k]);
  return {
    streamStallMs: pick("streamGapMinutes") * MIN_MS,
    toolStallMs: pick("toolMinutes") * MIN_MS,
    childQuietMs: pick("stallMinutes") * MIN_MS,
  };
}

const Params = Type.Object({
  root: Type.Optional(Type.String({ description: "Run id or unique prefix of a run: only that run and its subtree are shown." })),
  only: Type.Optional(
    StringEnum(["problems", "active", "all"] as const, {
      description: "problems: dead and stalled runs. active (default): runs in progress. all: every run.",
    }),
  ),
});

export default function swarmWatch(pi: ExtensionAPI): void {
  if (process.env.PI_SUBAGENT_CHILD === "1") return;
  const live = liveEnv();
  const noFile = !existsSync(configPath()) && !existsSync(userConfigPath());
  let ctx: ExtensionContext | undefined;
  let running = false;
  let timer: NodeJS.Timeout | undefined;

  const log = (message: string): void => {
    try {
      if (ctx?.hasUI) ctx.ui.notify(message, "warning");
      else process.stderr.write(`${message}\n`);
    } catch {
      // A stale context after a session switch: nothing left to report to.
    }
  };
  const watcher = createWatcher({
    runsRoot: asyncRunsRoot(),
    now: Date.now,
    bootId: live.bootId,
    pidAlive: live.pidAlive,
    liveDescendants: procParents,
    ownerSession: () => {
      try {
        return ctx?.sessionManager?.getSessionFile?.() ?? undefined;
      } catch {
        return undefined;
      }
    },
    thresholds: thresholdsFrom(loadConfig, noFile, process.env),
    idle: () => {
      try {
        return ctx?.isIdle() ?? false;
      } catch {
        return false;
      }
    },
    send: (content, options) => {
      if (!running) return;
      pi.sendMessage({ customType: NOTICE_TYPE, content, display: true }, options);
    },
    log,
  });

  pi.registerTool({
    name: TOOL_NAME,
    label: "Swarm status",
    description: "Show the state of sub agent runs (dead, stalled, working, idle, done) with their activity and ages.",
    parameters: Params,
    async execute(_id, params) {
      const text = watcher.status({ root: params.root, only: params.only ?? "active" });
      return { content: [{ type: "text", text }], details: {} };
    },
  });

  pi.on("session_start", (_event, c) => {
    ctx = c;
    // Print, json, rpc and no-UI sessions: no timer, no scan, no notices, no backlog.
    if (!isInteractive(c)) return;
    running = true;
    if (timer) return;
    watcher.prime();
    timer = setInterval(watcher.tick, WATCH_INTERVAL_MS);
    timer.unref?.();
  });
  // agent_settled is the final idle boundary; its context is the freshest one.
  pi.on("agent_settled", (_event, c) => {
    ctx = c;
  });
  pi.on("session_shutdown", () => {
    running = false;
    if (timer) clearInterval(timer);
    timer = undefined;
    ctx = undefined;
  });
}
