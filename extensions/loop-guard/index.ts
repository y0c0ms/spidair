// loop-guard: an agent (main or subagent child) that repeats itself without progress is steered, then refused, then told to
// stop and report. The rules are in logic.ts. Nothing is kept across sessions.
// Pi APIs used (node_modules/@earendil-works/pi-coding-agent/docs/extensions.md):
//   tool_call ("#### tool_call"): returns { block: true, reason } to refuse a call before it runs.
//   tool_result ("#### tool_result"): sees isError and content; this extension only observes and returns nothing.
//   turn_start / turn_end ("#### turn_start / turn_end"): a turn is one model response and its tool calls. The turn's
//     assistant text (event.message) feeds the monologue check.
//   pi.sendMessage(message, { deliverAs: "steer" }) ("pi.sendMessage(message, options?)"): the steers of a turn are queued
//     while the run streams and reach the model before its next call. Sent at turn_end, one message per turn.
//   input ("#### input"): event.source "interactive" or "rpc" is the user's own message and starts a clean slate.
//     "extension" input is not the user, so it does not reset.
//   message_start / message_update: an assistant message's text (assistantMessageEvent "text_delta") is watched as it streams.
//     A text loop is steered at turn_end, and the next one in the same turn calls ctx.abort() (ExtensionContext, "ctx.abort()").
//     Thinking is thinking-guard's.
//   agent_settled ("agent_start / agent_end / agent_before_settle / agent_settled"): the run is over and Pi is idle. An aborted
//     run does not poll for steers, so after a text-loop abort the steer is held and sent here with triggerTurn ("pi.sendMessage"),
//     which starts a run. Once per user turn; a second text loop in the same user turn is aborted without a resume.
//   session_start: a new session starts with no streaks.
// Config: the "loop-guard" namespace (extensions/_shared/config.ts). Children load it too (lib/subagents/config.mjs).
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { loadConfig } from "../_shared/config.ts";
import {
  assistantText,
  DEFAULTS,
  newLoopState,
  normalizeConfig,
  onTextDelta,
  onToolCall,
  onToolResult,
  onTurnEnd,
  startMessage,
  startTurn,
  type LoopGuardConfig,
  type LoopState,
  type Verdict,
} from "./logic.ts";

export const LOOP_MESSAGE = "spidair-loop-guard";

export function createLoopGuard(pi: ExtensionAPI, opts: { config: LoopGuardConfig; now?: () => number }): void {
  const cfg = opts.config;
  const now = opts.now ?? Date.now;
  let st: LoopState = newLoopState();
  // Steers collected during the run, sent together at turn_end.
  const steers: string[] = [];
  const collect = (v: Verdict) => steers.push(...v.steers);
  // Set when loop-guard aborts the run for a text loop. Only our own abort resumes: a user's or another extension's does not.
  let textAbortArmed = false;
  // The agent was resumed after a text-loop abort in this user turn. A second resume is not allowed.
  let resumedThisTurn = false;
  const reset = () => {
    st = newLoopState();
    steers.length = 0;
    textAbortArmed = false;
    resumedThisTurn = false;
  };
  const loopMessage = (content: string) => ({ customType: LOOP_MESSAGE, content, display: true });

  pi.on("session_start", () => reset());
  pi.on("turn_start", () => startTurn(st));

  pi.on("message_start", (event) => {
    if (event.message.role === "assistant") startMessage(st);
  });

  pi.on("message_update", (event, ctx) => {
    const ev = event.assistantMessageEvent;
    if (ev.type !== "text_delta") return undefined;
    const v = onTextDelta(st, cfg, ev.delta);
    collect(v);
    if (v.abort) {
      textAbortArmed = true;
      ctx.abort();
    }
    return undefined;
  });

  pi.on("tool_call", (event) => {
    const v = onToolCall(st, cfg, { toolCallId: event.toolCallId, toolName: event.toolName, input: event.input });
    collect(v);
    return v.block === undefined ? undefined : { block: true, reason: v.block };
  });

  pi.on("tool_result", (event) => {
    collect(onToolResult(st, cfg, { toolCallId: event.toolCallId, isError: event.isError, content: event.content }, now()));
    return undefined;
  });

  pi.on("turn_end", (event) => {
    collect(onTurnEnd(st, cfg, assistantText(event.message)));
    // The aborted run will not poll for steers: the held steer goes out at agent_settled.
    if (textAbortArmed && !resumedThisTurn) return;
    if (steers.length === 0) return;
    pi.sendMessage(loopMessage(steers.splice(0).join("\n\n")), { deliverAs: "steer" });
  });

  pi.on("agent_settled", () => {
    if (!textAbortArmed) return;
    textAbortArmed = false;
    if (steers.length === 0) return;
    resumedThisTurn = true;
    pi.sendMessage(loopMessage(steers.splice(0).join("\n\n")), { deliverAs: "steer", triggerTurn: true });
  });

  // The user typed something: a new request starts with no streaks. Extension input is not the user.
  pi.on("input", (event) => {
    if (event.source !== "extension") reset();
    return undefined;
  });
}

export default function loopGuard(pi: ExtensionAPI): void {
  const config = normalizeConfig(loadConfig("loop-guard", DEFAULTS));
  if (config.enabled) createLoopGuard(pi, { config });
}
