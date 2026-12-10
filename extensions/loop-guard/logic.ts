// loop-guard decisions, kept pure for tests: what counts as a repeat, when to steer, when to refuse a call, and what to say.
// No Pi imports. index.ts feeds it the tool calls, tool results and turn ends, and delivers what it returns.
//
// Repeats. A call's key is its tool name plus the canonical JSON of its args (sorted keys). A repeat counts once per turn:
// identical calls in one model response are one. A tool's streak grows while the same key is issued again in a later turn
// AND its result is the same as the previous one (times, durations, pids and temp paths are normalized first). A changed
// result, or a changed key of the same tool, starts a new streak. Other tools in between do not reset it.
// The ladder for a streak: observe (record only), steer (a message before the next turn), block (the call is refused, with
// the reason), stop (refused, and the agent is told to stop and report). Steers come from results, blocks from calls.
//
// Other loops. A cycle of 2..5 calls repeated 3+ times over the recent key history. The same call failing with the same
// error result. The same assistant text turn after turn (monologue). Their steer and block use steerAt and blockAt.
// Calls with empty or broken args use brokenSteerAt and brokenBlockAt.
//
// Text loops. The assistant text of a message is watched as it streams (repetition.ts): a sentence repeated 4 times in the
// last 40, a cycle of 2..4 sentences repeated 3 times, or a 50-character chunk repeated 10 times at a steady gap, all in prose
// (code blocks and table rows are left out). A text loop is steered once per turn; the next one in the same turn aborts the
// message, and index.ts resumes the agent with the steer once per user turn. Thinking is not watched here: thinking-guard owns it.
//
// Waiting is not looping. A wait or poll (sleep, pq result, pq status, until, subagent status) whose result stays identical
// is waiting: it is steered once, at pollSteerAt identical results, and never blocked. A poll with a changed result restarts.
// Cycle and monologue checks skip poll calls and polling-only turns.
import { createHash } from "node:crypto";
import { type RepeatFinding, TextLoopWatch } from "../_shared/repetition.ts";

export type LoopGuardConfig = {
  enabled: boolean;
  observeAt: number;
  steerAt: number;
  blockAt: number;
  stopAt: number;
  brokenSteerAt: number;
  brokenBlockAt: number;
  pollSteerAt: number;
  textLoop: boolean;
  /** Occurrences of one 50-character chunk of prose that make a text loop. */
  textChunkAt: number;
  /** Repeats of one sentence within the last 40 sentences that make a text loop. */
  textSentenceAt: number;
  /** Text-loop detections in one turn at which the message is aborted. */
  textAbortAt: number;
};

export const DEFAULTS: LoopGuardConfig = {
  enabled: true,
  observeAt: 2,
  steerAt: 3,
  blockAt: 5,
  stopAt: 8,
  brokenSteerAt: 2,
  brokenBlockAt: 3,
  pollSteerAt: 30,
  textLoop: true,
  textChunkAt: 10,
  textSentenceAt: 4,
  textAbortAt: 2,
};

export interface ToolCall {
  toolCallId: string;
  toolName: string;
  input: unknown;
}

export interface ToolOutcome {
  toolCallId: string;
  isError: boolean;
  content: unknown;
}

/** What the guard asks for on one event: messages to deliver before the next model call, and a reason to refuse the call. */
export interface Verdict {
  steers: string[];
  block?: string;
}

interface Turn {
  keys: Set<string>;
  issued: number;
  onlyPolls: boolean;
  textHits: number;
  textSteered: boolean;
  textAborted: boolean;
}

interface Streak {
  key: string;
  count: number;
  hash?: string;
  /** The edit/write count when this streak last had a result. An edit after that is "between" two runs. */
  edits: number;
}

interface Cycle {
  keys: string[];
  /** The same cycle seen at another starting call has the same id (see cycleId). */
  id: string;
  reps: number;
  steered: boolean;
}

interface Pending {
  key: string;
  tool: string;
  poll: boolean;
  broken: boolean;
  counted: boolean;
  count: number;
  edited: boolean;
  blocked: boolean;
}

interface Polled {
  hash: string;
  count: number;
  since: number;
  steered: boolean;
}

/** What the guard does with streamed text: a steer to queue for the turn's end, and whether to abort the message now. */
export interface TextVerdict {
  steers: string[];
  abort: boolean;
}

export interface LoopState {
  turn: Turn;
  edits: number;
  streaks: Map<string, Streak>;
  history: string[];
  cycle?: Cycle;
  errors: Map<string, { hash: string; count: number }>;
  polls: Map<string, Polled>;
  monologue: { text: string; count: number };
  /** The assistant text of the message being streamed. Replaced by startMessage. */
  text: TextLoopWatch;
  /** Calls issued in the current turn, waiting for their results. */
  calls: Map<string, Pending>;
  /** What the guard did, newest last. For diagnosis and tests. */
  log: string[];
}

const MIN_CYCLE_LEN = 2;
const MAX_CYCLE_LEN = 5;
const MIN_CYCLE_REPS = 3;
const HISTORY_MAX = 40;
const LOG_MAX = 100;
const LABEL_MAX = 160;
const EDIT_TOOLS = ["edit", "write"];
const POLL_MARKERS = ["pq result", "pq status", "until ", "subagent status"];
const DURATION = /\b\d+(?:\.\d+)?\s?(?:milliseconds|ms|seconds|second|secs|sec|s|minutes|minute|mins|min|m|hours|hour|hrs|hr|h)(?![A-Za-z])(?:\s?\d+(?:\.\d+)?(?:ms|s|m|h)(?![A-Za-z]))*/g;

export function newLoopState(): LoopState {
  return {
    turn: newTurn(),
    edits: 0,
    streaks: new Map(),
    history: [],
    errors: new Map(),
    polls: new Map(),
    monologue: { text: "", count: 0 },
    text: new TextLoopWatch(),
    calls: new Map(),
    log: [],
  };
}

function newTurn(): Turn {
  return { keys: new Set(), issued: 0, onlyPolls: true, textHits: 0, textSteered: false, textAborted: false };
}

/** The config with every value checked: a count must be a whole number of at least 1, else the default. */
export function normalizeConfig(raw: Record<string, unknown>): LoopGuardConfig {
  const count = (key: Exclude<keyof LoopGuardConfig, "enabled" | "textLoop">): number => {
    const v = raw[key];
    return typeof v === "number" && Number.isInteger(v) && v >= 1 ? v : DEFAULTS[key];
  };
  return {
    enabled: typeof raw.enabled === "boolean" ? raw.enabled : DEFAULTS.enabled,
    observeAt: count("observeAt"),
    steerAt: count("steerAt"),
    blockAt: count("blockAt"),
    stopAt: count("stopAt"),
    brokenSteerAt: count("brokenSteerAt"),
    brokenBlockAt: count("brokenBlockAt"),
    pollSteerAt: count("pollSteerAt"),
    textLoop: typeof raw.textLoop === "boolean" ? raw.textLoop : DEFAULTS.textLoop,
    textChunkAt: count("textChunkAt"),
    textSentenceAt: count("textSentenceAt"),
    textAbortAt: count("textAbortAt"),
  };
}

/** Stable JSON: object keys sorted at every level, undefined members dropped (as JSON.stringify does). */
export function canonicalJson(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map((v) => canonicalJson(v)).join(",")}]`;
  if (value !== null && typeof value === "object") {
    const obj = value as Record<string, unknown>;
    const members = Object.keys(obj)
      .sort()
      .filter((k) => obj[k] !== undefined)
      .map((k) => `${JSON.stringify(k)}:${canonicalJson(obj[k])}`);
    return `{${members.join(",")}}`;
  }
  return JSON.stringify(value) ?? "null";
}

export function keyOf(tool: string, input: unknown): string {
  return `${tool} ${canonicalJson(input)}`;
}

/** A bash wait or poll: sleep, or a command that reads a job's state. Other tools never poll. */
export function isPoll(tool: string, input: unknown): boolean {
  if (tool !== "bash") return false;
  const command = (input as { command?: unknown } | null)?.command;
  if (typeof command !== "string") return false;
  const c = command.trim();
  return /^sleep\b/.test(c) || POLL_MARKERS.some((m) => c.includes(m));
}

/** Args that cannot be a real call: not an object, no args, or a missing or empty value. */
export function hasBrokenArgs(input: unknown): boolean {
  if (input === null || typeof input !== "object" || Array.isArray(input)) return true;
  const values = Object.values(input);
  return values.length === 0 || values.some((v) => v === null || v === undefined || v === "");
}

/** Replaces the parts of a result that change on every run without changing its meaning. */
export function normalizeVolatile(text: string): string {
  return text
    .replace(/\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?Z?/g, "<time>")
    .replace(/\b\d{1,2}:\d{2}(?::\d{2}(?:\.\d+)?)?\b/g, "<time>")
    .replace(DURATION, "<duration>")
    .replace(/\bpid[\s=:]*\d+/gi, "pid <n>")
    .replace(/\/tmp\/[^\s'"`)]*/g, "/tmp/<path>");
}

function textOf(content: unknown): string {
  if (!Array.isArray(content)) return JSON.stringify(content) ?? "";
  return content.map((b: { type?: unknown; text?: unknown }) => (b?.type === "text" ? String(b.text ?? "") : `<${String(b?.type)}>`)).join("\n");
}

/** Hash of a tool result with the volatile parts normalized: two runs with the same outcome hash the same. */
export function resultHash(content: unknown): string {
  return createHash("sha1").update(normalizeVolatile(textOf(content))).digest("hex");
}

/** The first line of the error text, for the message to the agent. */
export function errorSummary(content: unknown): string {
  const first = textOf(content).split("\n").find((l) => l.trim() !== "") ?? "";
  return short(first.trim(), 160);
}

/** The text of an assistant message (tool-only turns have none). */
export function assistantText(message: unknown): string {
  const m = message as { role?: unknown; content?: unknown } | undefined;
  if (m?.role !== "assistant") return "";
  if (typeof m.content === "string") return m.content;
  if (!Array.isArray(m.content)) return "";
  return m.content
    .filter((b: { type?: unknown }) => b?.type === "text")
    .map((b: { text?: unknown }) => String(b.text ?? ""))
    .join("\n");
}

/** The shortest cycle (2..5 calls) that ends the history and repeats 3+ times, with the most repetitions. */
export function detectCycle(history: string[]): { keys: string[]; reps: number } | undefined {
  let best: { keys: string[]; reps: number } | undefined;
  for (let len = MIN_CYCLE_LEN; len <= MAX_CYCLE_LEN; len++) {
    const tail = history.length - len;
    if (tail < 0) break;
    let reps = 1;
    while (tail - reps * len >= 0 && sameRun(history, tail - reps * len, tail, len)) reps++;
    const keys = history.slice(tail);
    if (reps >= MIN_CYCLE_REPS && new Set(keys).size > 1 && (!best || reps > best.reps)) best = { keys, reps };
  }
  return best;
}

function sameRun(h: string[], a: number, b: number, len: number): boolean {
  for (let i = 0; i < len; i++) if (h[a + i] !== h[b + i]) return false;
  return true;
}

/** The cycle's identity, the same wherever the repeats start: its smallest rotation. */
function cycleId(keys: string[]): string {
  let best = "";
  keys.forEach((_, i) => {
    const rotation = [...keys.slice(i), ...keys.slice(0, i)].join("\n");
    if (i === 0 || rotation < best) best = rotation;
  });
  return best;
}

interface Rungs {
  observe?: number;
  steer: number;
  block: number;
  stop?: number;
}

// Broken args skip observe and stop: they are either fixed quickly or refused.
function rungsFor(broken: boolean, cfg: LoopGuardConfig): Rungs {
  return broken
    ? { steer: cfg.brokenSteerAt, block: cfg.brokenBlockAt }
    : { observe: cfg.observeAt, steer: cfg.steerAt, block: cfg.blockAt, stop: cfg.stopAt };
}

export function startTurn(st: LoopState): void {
  st.turn = newTurn();
  st.calls.clear();
}

/** An assistant message starts streaming: its text is watched from the first character. */
export function startMessage(st: LoopState): void {
  st.text = new TextLoopWatch();
}

/**
 * A chunk of assistant text streamed. A text loop is steered once per turn. The next detection in the same turn aborts
 * the message, and the run stops. Each check that still ends in a repeat counts as a detection.
 */
export function onTextDelta(st: LoopState, cfg: LoopGuardConfig, delta: string): TextVerdict {
  const verdict: TextVerdict = { steers: [], abort: false };
  if (!cfg.textLoop) return verdict;
  const found = st.text.push(delta, { chunkRepeats: cfg.textChunkAt, sentenceRepeats: cfg.textSentenceAt });
  if (!found) return verdict;
  st.turn.textHits += 1;
  record(st, `text loop ${found.kind} x${found.count}: ${short(found.text, 80)}`);
  if (!st.turn.textSteered) {
    st.turn.textSteered = true;
    verdict.steers.push(textLoopSteerText(found));
  }
  if (st.turn.textHits >= cfg.textAbortAt && !st.turn.textAborted) {
    st.turn.textAborted = true;
    verdict.abort = true;
    record(st, `abort: text loop, detection ${st.turn.textHits} in this turn`);
  }
  return verdict;
}

/** A tool call is about to run. Decides a refusal, and counts the call toward its streak and the cycle history. */
export function onToolCall(st: LoopState, cfg: LoopGuardConfig, call: ToolCall): Verdict {
  const key = keyOf(call.toolName, call.input);
  const label = short(key, LABEL_MAX);
  const poll = isPoll(call.toolName, call.input);
  const broken = hasBrokenArgs(call.input);
  const counted = !st.turn.keys.has(key);
  st.turn.keys.add(key);
  st.turn.issued += 1;
  if (!poll) st.turn.onlyPolls = false;

  const streak = st.streaks.get(call.toolName);
  const prior = streak?.key === key ? streak : undefined;
  // Provisional: the streak if this call's result matches the last one. The result decides at onToolResult.
  const count = poll ? 0 : counted ? (prior ? prior.count + 1 : 1) : prior ? prior.count : 0;
  const edited = prior !== undefined && st.edits > prior.edits;
  if (EDIT_TOOLS.includes(call.toolName)) st.edits += 1;

  const pending: Pending = { key, tool: call.toolName, poll, broken, counted, count, edited, blocked: false };
  const verdict: Verdict = { steers: [] };
  if (!poll && counted) {
    const cycleSteer = recordHistory(st, cfg, key);
    if (cycleSteer) verdict.steers.push(cycleSteer);
  }

  const rungs = rungsFor(broken, cfg);
  const stopped = !poll && rungs.stop !== undefined && count >= rungs.stop;
  if (stopped && counted && count === rungs.stop) verdict.steers.push(stopText(label, count));
  if (!poll && counted && count === rungs.observe) record(st, `observe ${label} x${count}`);
  const block = [
    stopped ? stopText(label, count) : undefined,
    errorBlock(st, cfg, key, label),
    cycleBlock(st, cfg, key, poll),
    !poll && count >= rungs.block ? repeatBlockText(label, count, edited, broken) : undefined,
    !poll && st.monologue.count >= cfg.blockAt ? monologueBlockText(st.monologue.count) : undefined,
  ].find((text) => text !== undefined);

  if (block !== undefined) {
    pending.blocked = true;
    record(st, `block ${label}: ${block}`);
    // A refused repeat still counts: the model is re-issuing the call after the last result it saw.
    if (!poll && counted) st.streaks.set(call.toolName, { key, count, hash: prior?.hash, edits: st.edits });
  }
  st.calls.set(call.toolCallId, pending);
  return { steers: verdict.steers, block };
}

/** A tool call finished. Commits its streak step, error and poll state, and the steers they earn. */
export function onToolResult(st: LoopState, cfg: LoopGuardConfig, outcome: ToolOutcome, now: number): Verdict {
  const verdict: Verdict = { steers: [] };
  const p = st.calls.get(outcome.toolCallId);
  if (!p) return verdict;
  st.calls.delete(outcome.toolCallId);
  if (p.blocked || !p.counted) return verdict;
  const hash = resultHash(outcome.content);
  const label = short(p.key, LABEL_MAX);

  if (!p.poll) {
    const streak = st.streaks.get(p.tool);
    const same = streak?.key === p.key && streak.hash === hash;
    const count = same ? p.count : 1;
    st.streaks.set(p.tool, { key: p.key, count, hash, edits: st.edits });
    const rungs = rungsFor(p.broken, cfg);
    if (count === rungs.observe) record(st, `observe ${label} x${count}`);
    if (count === rungs.steer) verdict.steers.push(repeatSteerText(label, count, p.edited, p.broken));
  }

  if (outcome.isError) {
    const prev = st.errors.get(p.key);
    const count = prev?.hash === hash ? prev.count + 1 : 1;
    st.errors.set(p.key, { hash, count });
    if (count === cfg.steerAt) verdict.steers.push(errorSteerText(label, count, errorSummary(outcome.content)));
    return verdict;
  }
  st.errors.delete(p.key);
  if (!p.poll) return verdict;

  const prev = st.polls.get(p.key);
  const entry: Polled =
    prev !== undefined && prev.hash === hash ? { ...prev, count: prev.count + 1 } : { hash, count: 1, since: now, steered: false };
  st.polls.set(p.key, entry);
  if (entry.count >= cfg.pollSteerAt && !entry.steered) {
    entry.steered = true;
    record(st, `poll ${label} x${entry.count}`);
    verdict.steers.push(pollSteerText(label, entry.count, minutesSince(entry.since, now)));
  }
  return verdict;
}

/** The assistant turn ended. Scores the monologue and returns its steer. A waiting turn (polls only) is not scored. */
export function onTurnEnd(st: LoopState, cfg: LoopGuardConfig, text: string): Verdict {
  st.calls.clear();
  const verdict: Verdict = { steers: [] };
  if (st.turn.issued > 0 && st.turn.onlyPolls) return verdict;
  const said = text.replace(/\s+/g, " ").trim();
  if (said === "") {
    st.monologue = { text: "", count: 0 };
    return verdict;
  }
  const count = said === st.monologue.text ? st.monologue.count + 1 : 1;
  st.monologue = { text: said, count };
  if (count === cfg.steerAt) verdict.steers.push(monologueSteerText(count, said));
  return verdict;
}

function recordHistory(st: LoopState, cfg: LoopGuardConfig, key: string): string | undefined {
  st.history.push(key);
  if (st.history.length > HISTORY_MAX) st.history.splice(0, st.history.length - HISTORY_MAX);
  const found = detectCycle(st.history);
  if (!found) {
    st.cycle = undefined;
    return undefined;
  }
  const id = cycleId(found.keys);
  if (!st.cycle || st.cycle.id !== id) st.cycle = { keys: found.keys, id, reps: found.reps, steered: false };
  st.cycle.reps = found.reps;
  if (st.cycle.steered || found.reps < cfg.steerAt) return undefined;
  st.cycle.steered = true;
  record(st, `cycle x${found.reps}: ${found.keys.join(" -> ")}`);
  return cycleSteerText(found.keys, found.reps);
}

function errorBlock(st: LoopState, cfg: LoopGuardConfig, key: string, label: string): string | undefined {
  const err = st.errors.get(key);
  return err && err.count >= cfg.blockAt ? errorBlockText(label, err.count) : undefined;
}

function cycleBlock(st: LoopState, cfg: LoopGuardConfig, key: string, poll: boolean): string | undefined {
  const cyc = st.cycle;
  if (poll || !cyc || cyc.reps < cfg.blockAt || !cyc.keys.includes(key)) return undefined;
  return cycleBlockText(cyc.keys.length, cyc.reps);
}

function record(st: LoopState, text: string): void {
  st.log.push(text);
  if (st.log.length > LOG_MAX) st.log.splice(0, st.log.length - LOG_MAX);
}

const short = (s: string, max: number): string => (s.length > max ? `${s.slice(0, max - 3)}...` : s);
const minutesSince = (since: number, now: number): number => Math.max(1, Math.round((now - since) / 60_000));

// The messages. The agent reads them as user-side notes, so they say what is repeated and what to do instead.
function repeatBody(label: string, n: number, edited: boolean, broken: boolean): string {
  if (broken) return `\`${label}\` was issued ${n} times in a row with empty or broken arguments. Fix the arguments before calling it again.`;
  if (edited) {
    return `Your changes did not change the result of \`${label}\` (${n} times). The fix is not reaching the cause: re-read the error, check that you edit the right file, or ask for help.`;
  }
  return `\`${label}\` has returned the same result ${n} times in a row. The result will not change; try a different approach or report the blocker.`;
}

export function repeatSteerText(label: string, n: number, edited: boolean, broken: boolean): string {
  return `Loop guard: ${repeatBody(label, n, edited, broken)}`;
}

function repeatBlockText(label: string, n: number, edited: boolean, broken: boolean): string {
  return `Loop guard: blocked. ${repeatBody(label, n, edited, broken)}`;
}

function stopText(label: string, n: number): string {
  return `Loop guard: stop. \`${label}\` has been refused as a repeat ${n} times. Do not call it again. Stop now and end your reply with a report of the blocker.`;
}

function errorSteerText(label: string, n: number, summary: string): string {
  return `Loop guard: \`${label}\` failed the same way ${n} times (${summary}). Change the arguments or the approach, or report the blocker.`;
}

function errorBlockText(label: string, n: number): string {
  return `Loop guard: blocked. \`${label}\` has failed the same way ${n} times. Change the arguments or the approach, or report the blocker.`;
}

function cycleSteerText(keys: string[], reps: number): string {
  const chain = keys.map((k) => short(k, 60)).join(" -> ");
  return `Loop guard: your last calls repeat a cycle of ${keys.length} calls ${reps} times with no change between the repeats: ${chain}. Try a different approach or report the blocker.`;
}

function cycleBlockText(len: number, reps: number): string {
  return `Loop guard: blocked. This call is part of a cycle of ${len} calls that has repeated ${reps} times. Try a different approach or report the blocker.`;
}

function monologueSteerText(n: number, said: string): string {
  return `Loop guard: your last ${n} replies say the same thing: "${short(said, 120)}". Say what is different now and act on it, or report the blocker.`;
}

function monologueBlockText(n: number): string {
  return `Loop guard: blocked. Your last ${n} replies said the same thing and no progress followed. Say what is different now and act on it, or report the blocker.`;
}

function textLoopSteerText(found: RepeatFinding): string {
  return `Loop guard: your reply repeats itself: "${short(found.text, 100)}"; stop, state what you know, and take one concrete next step or report the blocker.`;
}

function pollSteerText(label: string, n: number, minutes: number): string {
  return `Loop guard: you polled \`${label}\` ${n} times and the output did not change for about ${minutes} min. Check the job is alive (pq status, the log mtime, the process) instead of waiting.`;
}
