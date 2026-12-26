// herdr integration. Reports spidair state, resume command and presentation to herdr.
// Active only inside herdr (HERDR_ENV=1 with HERDR_PANE_ID and HERDR_BIN_PATH). Otherwise a no-op.
// Pi API used (docs in node_modules/@earendil-works/pi-coding-agent/docs/extensions.md):
//   session_start, session_shutdown ("Session Events"), agent_start and agent_settled ("Agent Events"),
//   ui_prompt_start and ui_prompt_end ("Agent Events", notes on blocking extension UI prompts),
//   input ("Input Events"), model_select ("Model Events"), pi.events ("pi.events"),
//   pi.getSessionName ("pi.getSessionName()"), pi.exec ("pi.exec(command, args, options?)"),
//   pi.registerCommand ("pi.registerCommand(name, options)"), ctx.sessionManager.getSessionId.
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import {
  clean,
  herdrEnv,
  Lane,
  makeSeq,
  metadataArgs,
  paneDirFor,
  releaseArgs,
  removePaneFile,
  writePaneFile,
  resumeArgv,
  stateArgs,
  type AgentState,
} from "./reporter.ts";

export interface HerdrOptions {
  env?: NodeJS.ProcessEnv;
  now?: () => number;
  // Kill timeout for one herdr command.
  timeoutMs?: number;
  // Metadata refresh limit.
  metadataIntervalMs?: number;
  // Where pane files go (reporter.ts paneDirFor). Default: from the environment; none when it has no HOME.
  paneDir?: string;
  // The pid a pane file names. Default: this process.
  pid?: number;
}

export interface AgentRow {
  name: string;
  state: string;
  pane: string;
}

type Obj = Record<string, unknown>;
const isObj = (v: unknown): v is Obj => typeof v === "object" && v !== null;

// First string or number value among keys, or "-".
function pick(o: Obj, keys: string[]): string {
  for (const k of keys) {
    const v = o[k];
    if (typeof v === "string" || typeof v === "number") return String(v);
  }
  return "-";
}

// Accepts a bare number or an object with pct, percent or value. Returns a rounded 0..100 value.
export function percentOf(v: unknown): number | undefined {
  const raw = typeof v === "number" ? v : isObj(v) ? (v.pct ?? v.percent ?? v.value) : undefined;
  if (typeof raw !== "number" || !Number.isFinite(raw)) return undefined;
  return Math.min(100, Math.max(0, Math.round(raw)));
}

// Parses `herdr agent list` JSON. The exact shape is not documented, so several keys are tried.
export function parseAgents(stdout: string): AgentRow[] {
  let data: unknown;
  try {
    data = JSON.parse(stdout);
  } catch {
    return [];
  }
  const top: Obj = isObj(data) ? data : {};
  const result: Obj = isObj(top.result) ? top.result : {};
  const list: unknown = Array.isArray(data) ? data : (result.agents ?? top.agents ?? result.agent_list ?? []);
  if (!Array.isArray(list)) return [];
  return list.filter(isObj).map((a) => ({
    name: pick(a, ["name", "agent_name", "agent"]),
    state: pick(a, ["agent_status", "state", "status"]),
    pane: pick(a, ["pane_id", "pane"]),
  }));
}

export function formatAgents(rows: AgentRow[]): string {
  if (rows.length === 0) return "no herdr agents";
  const head = ["NAME", "STATE", "PANE"];
  const all = [head, ...rows.map((r) => [r.name, r.state, r.pane])];
  const width = head.map((_, i) => Math.max(...all.map((cols) => (cols[i] ?? "").length)));
  const line = (cols: string[]) =>
    cols
      .map((c, i) => c.padEnd(width[i] ?? 0))
      .join("  ")
      .trimEnd();
  return all.map(line).join("\n");
}

export function createHerdrExtension(opts: HerdrOptions = {}) {
  return function (pi: ExtensionAPI) {
    const env = herdrEnv(opts.env);
    if (!env) return;
    const pane = env.pane;
    const paneDir = opts.paneDir ?? paneDirFor(opts.env ?? process.env);
    const pid = opts.pid ?? process.pid;

    const now = opts.now ?? Date.now;
    const seq = makeSeq(now);
    const timeoutMs = opts.timeoutMs ?? 2000;
    const metaIntervalMs = opts.metadataIntervalMs ?? 5000;
    const stateLane = new Lane(env.bin, timeoutMs);
    const metaLane = new Lane(env.bin, timeoutMs);

    let sessionId: string | undefined;
    let model: string | undefined;
    let firstPrompt: string | undefined;
    let runActive = false;
    let promptOpen = 0;
    let promptTitle: string | undefined;
    let ctxPct: number | undefined;
    let cachePct: number | undefined;
    let lastSent: string | undefined;
    let lastMetaAt = Number.NEGATIVE_INFINITY;
    let metaTimer: NodeJS.Timeout | undefined;
    let stopped = false;

    // Blocked while a dialog is open, otherwise working during a run, otherwise idle.
    const stateNow = (): AgentState => (promptOpen > 0 ? "blocked" : runActive ? "working" : "idle");

    // Sends only on change, unless forced. A change in model or session re-sends the resume command.
    function reportState(force = false): void {
      if (stopped) return;
      const state = stateNow();
      const message = state === "blocked" ? `waiting: ${promptTitle ?? "decision"}` : undefined;
      const key = [state, message ?? "", sessionId ?? "", model ?? ""].join("|");
      if (!force && key === lastSent) return;
      lastSent = key;
      const resume = sessionId ? resumeArgv(sessionId, model) : undefined;
      stateLane.send(stateArgs(pane, state, seq(), message, resume));
    }

    // Presentation only. Throttled to one report per metaIntervalMs. A trailing report fires at the window end.
    function sendMeta(force = false): void {
      if (stopped || !sessionId) return;
      const elapsed = now() - lastMetaAt;
      if (!force && elapsed < metaIntervalMs) {
        if (!metaTimer) {
          metaTimer = setTimeout(() => {
            metaTimer = undefined;
            sendMeta(true);
          }, metaIntervalMs - elapsed);
          metaTimer.unref?.();
        }
        return;
      }
      if (metaTimer) {
        clearTimeout(metaTimer);
        metaTimer = undefined;
      }
      lastMetaAt = now();
      metaLane.send(
        metadataArgs({
          pane,
          seq: seq(),
          title: pi.getSessionName() || firstPrompt,
          displayAgent: `spidair: ${model ?? "no model"}`,
          ctxPct,
          cachePct,
        }),
      );
    }

    pi.on("session_start", (_event, ctx: ExtensionContext) => {
      stopped = false;
      sessionId = ctx.sessionManager.getSessionId();
      model = ctx.model ? `${ctx.model.provider}/${ctx.model.id}` : undefined;
      runActive = false;
      promptOpen = 0;
      promptTitle = undefined;
      reportState(true);
      sendMeta(true);
      if (paneDir && sessionId) {
        const sessionFile = ctx.sessionManager.getSessionFile?.() || undefined;
        writePaneFile(paneDir, { pane, pid, sessionId, sessionFile });
      }
    });

    pi.on("session_shutdown", async (event) => {
      if (stopped) return;
      stopped = true;
      if (metaTimer) {
        clearTimeout(metaTimer);
        metaTimer = undefined;
      }
      // Herdr docs: release only when the user quits. Other reasons start a new session that reports itself.
      if (event.reason === "quit") {
        if (paneDir) removePaneFile(paneDir, pane);
        stateLane.send(releaseArgs(pane, seq()));
        await stateLane.drain(2000);
      }
    });

    pi.on("agent_start", () => {
      runActive = true;
      reportState();
    });

    pi.on("agent_settled", () => {
      runActive = false;
      reportState();
      sendMeta();
    });

    // Covers every extension dialog (confirm, select, input, editor, custom), including permission gates.
    pi.on("ui_prompt_start", (event) => {
      promptOpen += 1;
      promptTitle = event.title ? clean(event.title, 60) : undefined;
      reportState();
    });

    pi.on("ui_prompt_end", () => {
      promptOpen = Math.max(0, promptOpen - 1);
      if (promptOpen === 0) promptTitle = undefined;
      reportState();
    });

    pi.on("input", (event) => {
      if (!firstPrompt && typeof event.text === "string" && event.text.trim()) {
        firstPrompt = clean(event.text, 60);
        sendMeta();
      }
      return undefined;
    });

    pi.on("model_select", (event) => {
      model = event.model ? `${event.model.provider}/${event.model.id}` : undefined;
      reportState();
      sendMeta();
    });

    pi.events.on("spidair:ctx", (v: unknown) => {
      const p = percentOf(v);
      if (p === undefined) return;
      ctxPct = p;
      sendMeta();
    });

    pi.events.on("spidair:cache-stats", (v: unknown) => {
      const p = percentOf(v);
      if (p === undefined) return;
      cachePct = p;
      sendMeta();
    });
  };
}

export default createHerdrExtension();
