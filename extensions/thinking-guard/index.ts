// thinking-guard: counts streamed thinking tokens, publishes them on the bus, and stops reasoning loops.
// It aborts and steers only when a response repeats or passes an optional budget. There is no fixed thinking budget.
//
// Pi APIs used (node_modules/@earendil-works/pi-coding-agent/docs/extensions.md):
// - message_update, assistantMessageEvent.type "thinking_delta" / "thinking_end" (Agent Events: message_start / message_update / message_end)
// - ctx.abort() (ExtensionContext: "ctx.isIdle() / ctx.abort() / ctx.hasPendingMessages()")
// - message_end, message.stopReason "length" (Agent Events)
// - agent_settled, event.aborted. Work requested here runs after all settled handlers (agent_start / agent_end / agent_before_settle / agent_settled)
// - pi.sendUserMessage(text) when idle starts a run (pi.sendUserMessage)
// - before_agent_start, event.messageType "user" for sendUserMessage runs (Agent Events)
// - pi.events.emit (pi.events) and pi.registerCommand (pi.registerCommand)
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { loadConfig } from "../_shared/config.ts";
import { describeLoop, LoopWatch } from "./detect.ts";

export const CHANNEL = "spidair:thinking";
export const STEER_TEXT = "Your reasoning is repeating. Decide the next step now and call a tool.";
const CHARS_PER_TOKEN = 3.5;
const PUBLISH_EVERY_MS = 250;

export type GuardConfig = {
  enabled: boolean;
  maxThinkingTokens: number | null;
  loopCheckEveryChars: number;
  maxInterventions: number;
  loopUniqueNgramRatio: number;
};

export const DEFAULTS: GuardConfig = {
  enabled: true,
  maxThinkingTokens: null,
  loopCheckEveryChars: 2000,
  maxInterventions: 2,
  loopUniqueNgramRatio: 0.3,
};

// Accepts only sane values. Anything else falls back to the default for that key.
export function normalize(raw: GuardConfig): GuardConfig {
  const isCount = typeof raw.maxInterventions === "number" && Number.isInteger(raw.maxInterventions) && raw.maxInterventions >= 0;
  const isEvery = typeof raw.loopCheckEveryChars === "number" && Number.isFinite(raw.loopCheckEveryChars) && raw.loopCheckEveryChars > 0;
  const isRatio = typeof raw.loopUniqueNgramRatio === "number" && raw.loopUniqueNgramRatio > 0 && raw.loopUniqueNgramRatio <= 1;
  return {
    enabled: raw.enabled !== false,
    maxThinkingTokens: typeof raw.maxThinkingTokens === "number" && raw.maxThinkingTokens > 0 ? raw.maxThinkingTokens : null,
    loopCheckEveryChars: isEvery ? Math.floor(raw.loopCheckEveryChars) : DEFAULTS.loopCheckEveryChars,
    maxInterventions: isCount ? raw.maxInterventions : DEFAULTS.maxInterventions,
    loopUniqueNgramRatio: isRatio ? raw.loopUniqueNgramRatio : DEFAULTS.loopUniqueNgramRatio,
  };
}

// Token counts are estimates: characters divided by 3.5.
export function estimateTokens(chars: number): number {
  return Math.round(chars / CHARS_PER_TOKEN);
}

type Response = {
  watch: LoopWatch;
  chars: number;
  startedAt: number | undefined;
  endedAt: number | undefined;
  stopped: boolean;
};

type Block = { type: string; text?: string; thinking?: string };

export function install(pi: ExtensionAPI, now: () => number = Date.now): void {
  let cfg: GuardConfig = normalize(DEFAULTS);
  let resp: Response = newResponse();
  let thinkingActive = false;
  let lastPublish = Number.NEGATIVE_INFINITY;
  let lastTokens = 0;
  let longest = 0;
  let sessionInterventions = 0;
  let turnInterventions = 0;
  let lengthSteered = false;
  let steerQueued = false;
  let steerInFlight = false;

  function newResponse(): Response {
    return {
      watch: new LoopWatch(cfg.loopCheckEveryChars, { uniqueNgramRatio: cfg.loopUniqueNgramRatio }),
      chars: 0,
      startedAt: undefined,
      endedAt: undefined,
      stopped: false,
    };
  }

  // Throttled unless forced. perSecond is measured over the thinking span of the current response.
  function publish(force: boolean): void {
    const t = now();
    if (!force && t - lastPublish < PUBLISH_EVERY_MS) return;
    lastPublish = t;
    const tokens = estimateTokens(resp.chars);
    const end = resp.endedAt ?? t;
    const seconds = resp.startedAt === undefined ? 0 : (end - resp.startedAt) / 1000;
    pi.events.emit(CHANNEL, {
      tokens,
      perSecond: seconds > 0 ? Math.round((tokens / seconds) * 10) / 10 : 0,
      active: thinkingActive,
      estimate: true,
    });
  }

  function intervene(reason: string, ctx: ExtensionContext): void {
    resp.stopped = true;
    ctx.abort();
    if (turnInterventions >= cfg.maxInterventions) {
      ctx.ui.notify(
        `thinking-guard: ${reason}. Stopped. The ${cfg.maxInterventions} interventions for this turn are used up. Send a message to continue.`,
        "warning",
      );
      return;
    }
    turnInterventions++;
    sessionInterventions++;
    steerQueued = true;
    ctx.ui.notify(`thinking-guard: ${reason}. Stopped and steering the model.`, "warning");
  }

  function onThinkingDelta(delta: string, ctx: ExtensionContext): void {
    if (resp.startedAt === undefined) resp.startedAt = now();
    thinkingActive = true;
    resp.chars += delta.length;
    lastTokens = estimateTokens(resp.chars);
    if (lastTokens > longest) longest = lastTokens;
    publish(false);
    if (resp.stopped) return;
    if (cfg.maxThinkingTokens !== null && lastTokens > cfg.maxThinkingTokens) {
      intervene(`thinking passed the ${cfg.maxThinkingTokens}-token budget (${lastTokens} tokens, estimate)`, ctx);
      return;
    }
    const report = resp.watch.push(delta);
    if (report) intervene(describeLoop(report), ctx);
  }

  pi.on("session_start", () => {
    cfg = normalize(loadConfig("thinking-guard", DEFAULTS));
    resp = newResponse();
    thinkingActive = false;
    lastTokens = 0;
    longest = 0;
    sessionInterventions = 0;
    turnInterventions = 0;
    lengthSteered = false;
    steerQueued = false;
    steerInFlight = false;
  });

  pi.on("session_shutdown", () => {
    resp = newResponse();
    thinkingActive = false;
    steerQueued = false;
  });

  pi.on("before_agent_start", (event) => {
    if (!cfg.enabled || event.messageType !== "user") return;
    // Our own steer message is a user run. It must not reset the per-turn cap.
    if (steerInFlight) {
      steerInFlight = false;
      return;
    }
    turnInterventions = 0;
    lengthSteered = false;
  });

  pi.on("message_start", (event) => {
    if (event.message.role !== "assistant") return;
    resp = newResponse();
    thinkingActive = false;
  });

  pi.on("message_update", (event, ctx) => {
    if (!cfg.enabled) return;
    const ev = event.assistantMessageEvent;
    if (ev.type === "thinking_end") {
      thinkingActive = false;
      if (resp.startedAt !== undefined) resp.endedAt = now();
      publish(true);
      return;
    }
    if (ev.type === "thinking_delta") onThinkingDelta(ev.delta, ctx);
  });

  // A response that stops at the output limit with only thinking has no text and no tool call.
  // Steer once per turn. Always tell the user the token count.
  pi.on("message_end", (event, ctx) => {
    if (!cfg.enabled || event.message.role !== "assistant") return;
    if (resp.startedAt !== undefined) {
      thinkingActive = false;
      resp.endedAt ??= now();
      publish(true);
    }
    if (event.message.stopReason !== "length") return;
    const content = event.message.content as Block[];
    const visible = content.some((c) => (c.type === "text" && (c.text ?? "").trim().length > 0) || c.type === "toolCall");
    if (visible) return;
    const thinkingChars = content.reduce((n, c) => (c.type === "thinking" ? n + (c.thinking ?? "").length : n), 0);
    const tokens = estimateTokens(thinkingChars);
    const canSteer = !lengthSteered && turnInterventions < cfg.maxInterventions;
    if (canSteer) {
      lengthSteered = true;
      turnInterventions++;
      sessionInterventions++;
      steerQueued = true;
    }
    const action = canSteer ? "Steering the model once." : "Not steering again this turn. Send a message to continue.";
    ctx.ui.notify(
      `thinking-guard: the response hit the output limit with only thinking (${tokens} thinking tokens, estimate) and no text or tool call. ${action}`,
      "warning",
    );
  });

  // Runs after the aborted or finished run, when Pi is idle. Starting a run here is safe.
  pi.on("agent_settled", () => {
    if (!cfg.enabled || !steerQueued) return;
    steerQueued = false;
    steerInFlight = true;
    pi.sendUserMessage(STEER_TEXT);
  });

  pi.registerCommand("thinking-guard", {
    description: "Show thinking tokens, guard interventions and the longest thinking so far",
    handler: async (_args, ctx) => {
      ctx.ui.notify(
        `thinking: ${lastTokens} tokens in the latest response (estimate). Interventions: ${sessionInterventions} this session, ${turnInterventions} this turn. Longest thinking: ${longest} tokens (estimate). Guard ${cfg.enabled ? "on" : "off"}, budget ${cfg.maxThinkingTokens ?? "unlimited"}.`,
        "info",
      );
    },
  });
}

export default function (pi: ExtensionAPI): void {
  install(pi);
}
