// away: the user says they are leaving (the `afk` tool) or types /afk. Until they are back:
// - no dialog waits: tools/patch-pi/away-dialogs.mjs makes select/confirm/input/editor resolve at once with their
//   cancelled value while globalThis.__spidairAway.active is set, and each one is recorded here;
// - ask_user_question is blocked with a reason that tells the agent to decide and state the assumption;
// - when the agent stops, the todo list decides: open items get a reminder that starts the next turn, a list whose
//   open items are all `blocked` (or all done) ends the run, and two reminders that change nothing end it as stalled;
// - the progress watchdog: every 5 min, while away only, it reads the progress signals (todo list, branch heads of the
//   watched repos, newest files under watched paths, newest pi-subagents status/output files). When none changed for
//   stallMinutes (default 45) and planned work is open, one reminder goes to the agent with the facts and the failure
//   words in the newest subagent outputs. Ten short replies to subagent notices in a row bring the reminder forward.
//   Config: the "away" namespace (stallMinutes, watchRepos, watchPaths, watchSubagentDirs); reads in watch.ts.
// - the first thing the user types turns it off and shows what happened (report()).
// Rules and reminders are appended messages, never a system prompt change, so the prompt cache is untouched.
// Pi APIs: pi.registerTool, pi.registerCommand, pi.on("tool_call" | "agent_settled" | "message_end" | "input" |
// "session_shutdown"), pi.sendMessage, ctx.ui.setStatus / notify, ctx.sessionManager.getBranch().
import { existsSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import { loadConfig } from "../_shared/config.ts";
import { asyncRunsRoot } from "../subagents-tree/model.ts";
import { stateFromBranch, type TodoState } from "../todo/list.ts";
import {
  AWAY_RULES,
  DEFAULT_STALL_MINUTES,
  FLOOD_NOTICES,
  WATCH_INTERVAL_MS,
  failureLines,
  hasOpenItems,
  holdClock,
  newAwayState,
  newWatchdog,
  noteMessage,
  observe,
  onSettled,
  recordStall,
  report,
  signalAges,
  stallDue,
  stallText,
  todoFingerprint,
  type AwayState,
  type Watchdog,
} from "./logic.ts";
import { realWatchIO, type WatchFile, type WatchIO } from "./watch.ts";

export const AWAY_MESSAGE = "spidair-away";
export const AWAY_STATUS = "spidair-away";
export const AWAY_NAMESPACE = "away";
export const ASK_TOOLS = ["ask_user_question"];
// The subagent files the watchdog reads: a run's state and its output logs (pi-subagents writes both per run).
const SUBAGENT_FILE = (name: string) => name === "status.json" || /^output-\d+\.log$/.test(name);
const SUBAGENT_OUTPUT = (name: string) => /^output-\d+\.log$/.test(name);
const FAILURE_SCAN_FILES = 5;
const FAILURE_SCAN_BYTES = 64 * 1024;

export interface AwayConfig {
  stallMinutes: number;
  /** Repos whose branch heads count as progress. Empty: the session's working directory. */
  watchRepos: string[];
  /** Directories whose newest file mtime counts as progress (a build queue's log folder, say). */
  watchPaths: string[];
  /** pi-subagents' run folders. Unset: this user's async and nested run folders, where they exist. */
  watchSubagentDirs?: string[];
}

const stringList = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === "string" && x.trim() !== "") : []);

export function readAwayConfig(): AwayConfig {
  const raw = loadConfig(AWAY_NAMESPACE, { stallMinutes: DEFAULT_STALL_MINUTES, watchRepos: [], watchPaths: [] } as Record<string, unknown>);
  const minutes = Number(raw.stallMinutes);
  return {
    stallMinutes: Number.isFinite(minutes) && minutes > 0 ? minutes : DEFAULT_STALL_MINUTES,
    watchRepos: stringList(raw.watchRepos),
    watchPaths: stringList(raw.watchPaths),
    watchSubagentDirs: Array.isArray(raw.watchSubagentDirs) ? stringList(raw.watchSubagentDirs) : undefined,
  };
}

function defaultSubagentDirs(): string[] {
  const runs = asyncRunsRoot();
  return [runs, join(dirname(runs), "nested-subagent-runs")].filter((d) => existsSync(d));
}

const newest = (files: readonly WatchFile[]): number => Math.max(...files.map((f) => f.mtime));
const everyUnref = (run: () => void, everyMs: number): (() => void) => {
  const t = setInterval(run, everyMs);
  t.unref();
  return () => clearInterval(t);
};
const blocksOf = (m: { content?: unknown }): Array<{ type?: unknown; text?: unknown }> =>
  Array.isArray(m.content) ? m.content.filter((b): b is { type?: unknown; text?: unknown } => typeof b === "object" && b !== null) : [];
const messageText = (m: { content?: unknown }): string =>
  typeof m.content === "string" ? m.content : blocksOf(m).filter((b) => b.type === "text" && typeof b.text === "string").map((b) => b.text as string).join("\n");
const hasToolCall = (m: { content?: unknown }): boolean => blocksOf(m).some((b) => b.type === "toolCall");

export interface AwayOptions {
  now?: () => number;
  /** Overrides the "away" config namespace (tests). */
  config?: Partial<AwayConfig>;
  watch?: WatchIO;
  /** Runs `run` every `everyMs` until the returned function is called. Default: an unref'd interval. */
  schedule?: (run: () => void, everyMs: number) => () => void;
}

interface AwayHook {
  active: boolean;
  record?: (kind: string, title?: string) => void;
}
declare global {
  // eslint-disable-next-line no-var
  var __spidairAway: AwayHook | undefined;
}

export function createAway(pi: ExtensionAPI, opts: AwayOptions = {}) {
  const now = opts.now ?? Date.now;
  const cfg: AwayConfig = { ...readAwayConfig(), ...opts.config };
  const io = opts.watch ?? realWatchIO();
  const schedule = opts.schedule ?? everyUnref;
  const stallMs = cfg.stallMinutes * 60_000;
  let st: AwayState | undefined;
  let ctxRef: ExtensionContext | undefined;
  let wd: Watchdog = newWatchdog();
  let watchCwd: string | undefined;
  let stopTicks: (() => void) | undefined;

  const hook: AwayHook = {
    active: false,
    record: (kind, title) => {
      if (!st?.active) return;
      st.events.push({ at: now(), kind: "dialog", text: `${kind} "${String(title ?? "").split("\n")[0].slice(0, 120)}": cancelled (the safe answer)` });
    },
  };
  globalThis.__spidairAway = hook;

  // Work still running in the background reports by itself and wakes the agent: no reminder is needed until it is
  // done (a reminder then is a wasted request). Channel names are bg-jobs' JOBS_CHANNEL, subagents-bridge's
  // SWARM_COUNT_CHANNEL and usage-wait's USAGE_WAIT_CHANNEL; they are spelled here so this extension does not import them.
  let jobsRunning = 0;
  let subagentsRunning = 0;
  let usageWaiting = false;
  pi.events?.on?.("spidair:jobs", (d: unknown) => (jobsRunning = Number((d as { running?: number })?.running ?? 0)));
  pi.events?.on?.("spidair:swarm-count", (d: unknown) => (subagentsRunning = Number((d as { running?: number })?.running ?? 0)));
  pi.events?.on?.("spidair:usage-wait", (d: unknown) => (usageWaiting = Boolean((d as { waiting?: boolean })?.waiting)));

  const todoNow = (ctx?: ExtensionContext): TodoState => stateFromBranch(ctx?.sessionManager?.getBranch?.() ?? []);
  const setStatus = (ctx?: ExtensionContext) => {
    if (!ctx?.hasUI) return;
    ctx.ui.setStatus?.(AWAY_STATUS, st?.active ? `afk since ${new Date(st.since).toISOString().slice(11, 16)} UTC` : undefined);
  };

  // The progress signals as the watchdog reads them now. A read that fails is left out, so it is no change.
  const subagentFiles = (keep: (name: string) => boolean): WatchFile[] =>
    (cfg.watchSubagentDirs ?? defaultSubagentDirs()).flatMap((d) => io.files(d, keep));
  const snapshot = (ctx: ExtensionContext | undefined): Record<string, string> => {
    const snap: Record<string, string> = { "todo list": todoFingerprint(todoNow(ctx)) };
    for (const repo of cfg.watchRepos.length ? cfg.watchRepos : watchCwd ? [watchCwd] : []) {
      const heads = io.gitHeads(repo);
      if (heads !== undefined) snap[`commits in ${repo}`] = heads;
    }
    for (const dir of cfg.watchPaths) {
      const files = io.files(dir);
      if (files.length) snap[`files under ${dir}`] = String(newest(files));
    }
    const subagent = subagentFiles(SUBAGENT_FILE);
    if (subagent.length) snap["subagent runs"] = String(newest(subagent));
    return snap;
  };
  const failures = (): string[] => {
    const outputs = subagentFiles(SUBAGENT_OUTPUT)
      .sort((a, b) => b.mtime - a.mtime)
      .slice(0, FAILURE_SCAN_FILES);
    return failureLines(outputs.map((f) => ({ name: `${basename(dirname(f.path))}/${f.name}`, text: io.tail(f.path, FAILURE_SCAN_BYTES) })));
  };
  const due = (ctx: ExtensionContext | undefined): boolean => stallDue(wd, now(), { stallMs, open: hasOpenItems(todoNow(ctx)) });

  // Sends the reminder: the facts, the failure words, and wording that escalates with each reminder in a row.
  const remind = (ctx: ExtensionContext) => {
    if (!st) return;
    const at = now();
    const ages = signalAges(wd, at);
    const quietMin = Math.min(...ages.map((a) => a.minutes));
    const shortReplies = wd.shortReplies;
    const level = recordStall(wd, at);
    const text = stallText({ quietMin, level, signals: ages, shortReplies, failures: failures() });
    st.events.push({ at, kind: "watchdog", text: `no progress for ${quietMin} min (reminder ${level})` });
    const idle = ctx.isIdle?.() ?? true;
    pi.sendMessage({ customType: AWAY_MESSAGE, content: text, display: true }, idle ? { triggerTurn: true } : { triggerTurn: true, deliverAs: "steer" });
  };

  // One look at the signals, then a reminder if one is due. While the usage limit holds the run nothing is expected to
  // move, so the clock restarts instead of counting.
  const runWatch = (ctx: ExtensionContext | undefined) => {
    if (!st?.active || !ctx) return;
    const at = now();
    observe(wd, snapshot(ctx), at);
    if (usageWaiting) {
      holdClock(wd, at);
      return;
    }
    if (due(ctx)) remind(ctx);
  };

  const startTicks = () => {
    stopTicks?.();
    stopTicks = schedule(() => runWatch(ctxRef), WATCH_INTERVAL_MS);
  };
  const stopWatchdog = () => {
    stopTicks?.();
    stopTicks = undefined;
  };

  const turnOn = (ctx: ExtensionContext | undefined, note?: string) => {
    if (st?.active) return false;
    st = newAwayState(now(), note);
    hook.active = true;
    if (ctx) ctxRef = ctx;
    wd = newWatchdog();
    watchCwd = ctx?.cwd;
    observe(wd, snapshot(ctx), now());
    startTicks();
    setStatus(ctx);
    return true;
  };
  const turnOff = (ctx: ExtensionContext | undefined): string | undefined => {
    if (!st?.active) return undefined;
    const text = report(st, todoNow(ctx), now());
    st.active = false;
    hook.active = false;
    stopWatchdog();
    setStatus(ctx);
    return text;
  };

  pi.on("session_start", (_e, ctx) => {
    ctxRef = ctx;
    setStatus(ctx);
  });
  pi.on("session_shutdown", () => stopWatchdog());

  // Each reply of the agent is read for the notice flood; ten short ones in a row bring the reminder forward.
  pi.on("message_end", (event, ctx) => {
    if (!st?.active) return;
    const m = event.message as { role?: string; content?: unknown };
    noteMessage(wd, m.role, messageText(m), hasToolCall(m));
    if (wd.shortReplies >= FLOOD_NOTICES && due(ctx)) runWatch(ctx);
  });

  pi.registerTool({
    name: "afk",
    label: "afk",
    description:
      "Turn on away mode when the user says they are leaving or going away (afk, going to sleep, back later, a night run). " +
      "Never call it on your own initiative. While away you must not ask the user anything and must keep working through the todo list.",
    promptSnippet: "Turn on away mode when the user says they are leaving",
    parameters: Type.Object({ note: Type.Optional(Type.String({ description: "What the user said, or the plan for while they are away" })) }),
    async execute(_id, p, _signal, _onUpdate, ctx) {
      ctxRef = ctx;
      const fresh = turnOn(ctx, p.note);
      return { content: [{ type: "text" as const, text: `${fresh ? "Away mode is on." : "Away mode was already on."}\n${AWAY_RULES}` }], details: undefined };
    },
  });

  pi.registerCommand("afk", {
    description: "Away mode: /afk [note] while you are away (no questions, work until done or blocked), /afk off when back",
    handler: async (args, ctx) => {
      ctxRef = ctx;
      const a = args.trim();
      if (a === "off" || a === "back") {
        const text = turnOff(ctx);
        ctx.ui.notify(text ?? "Away mode is not on.", "info");
        if (text) pi.sendMessage({ customType: AWAY_MESSAGE, content: text, display: true }, { triggerTurn: false });
        return;
      }
      if (!turnOn(ctx, a || undefined)) {
        ctx.ui.notify("Away mode is already on. /afk off when you are back.", "info");
        return;
      }
      ctx.ui.notify("Away mode on. Type anything (or /afk off) when you are back.", "info");
      // The rules go in as an appended message. A list with open items starts the work right away.
      const openItems = todoNow(ctx).items.some((t) => t.status === "pending" || t.status === "in_progress");
      pi.sendMessage(
        { customType: AWAY_MESSAGE, content: `${AWAY_RULES}${a ? `\nThe user said: ${a}` : ""}`, display: true },
        { triggerTurn: openItems },
      );
    },
  });

  // No question reaches a user who is not there.
  pi.on("tool_call", (event) => {
    if (!st?.active || !ASK_TOOLS.includes(event.toolName)) return undefined;
    const q = JSON.stringify(event.input ?? {}).slice(0, 200);
    st.events.push({ at: now(), kind: "ask", text: `the agent wanted to ask ${q}: blocked, it decided itself` });
    return {
      block: true,
      reason:
        "The user is away (away mode), so nobody can answer. Pick the option you would recommend, state that assumption " +
        "in one line of your reply, and continue. The question and your choice are shown to the user when they are back.",
    };
  });

  // The run is about to end: keep it going while planned work can still move.
  pi.on("agent_settled", (event, ctx) => {
    if (!st?.active) return;
    if (jobsRunning > 0 || subagentsRunning > 0) {
      st.events.push({ at: now(), kind: "nudge", text: `held: ${jobsRunning} job(s), ${subagentsRunning} subagent(s) still running; their results wake the agent` });
      return;
    }
    if (usageWaiting) {
      st.events.push({ at: now(), kind: "nudge", text: "held: the provider's usage limit; the work resumes when it resets" });
      return;
    }
    const next = onSettled(st, todoNow(ctx ?? ctxRef), now(), Boolean((event as { aborted?: boolean }).aborted));
    if (next) pi.sendMessage({ customType: AWAY_MESSAGE, content: next, display: true }, { triggerTurn: true });
  });

  // The user typed something: they are back.
  pi.on("input", (event, ctx) => {
    if (!st?.active || (event as { source?: string }).source !== "interactive") return undefined;
    if ((event as { text?: string }).text?.trim().startsWith("/afk")) return undefined;
    const text = turnOff(ctx);
    if (text) {
      ctx?.ui?.notify?.(text, "info");
      pi.sendMessage({ customType: AWAY_MESSAGE, content: text, display: true }, { triggerTurn: false });
    }
    return undefined;
  });

  return { state: () => st, hook };
}

export default function away(pi: ExtensionAPI): void {
  createAway(pi);
}
