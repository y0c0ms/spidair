// Away mode decisions, kept pure for tests: what to tell the agent when it stops, when to give up nudging, the
// progress watchdog (is anything moving while nobody watches), and the report the user reads on return. No Pi imports.
import type { TodoItem, TodoState } from "../todo/list.ts";

export interface AwayEvent {
  at: number;
  kind: "dialog" | "ask" | "nudge" | "stalled" | "done" | "blocked" | "watchdog";
  text: string;
}

export interface AwayState {
  active: boolean;
  since: number;
  note?: string;
  events: AwayEvent[];
  /** Fingerprint of the todo list at the last nudge, and how many nudges in a row saw it unchanged. */
  lastFingerprint?: string;
  unchanged: number;
  /** A reminder about an empty list is sent once per away period. */
  askedForList: boolean;
  /** Nudging stopped (stalled, all done, or all blocked) until the list changes. */
  resting: boolean;
}

export const MAX_UNCHANGED_NUDGES = 2;
export const DEFAULT_STALL_MINUTES = 45;
/** How often the watchdog looks at its progress signals. */
export const WATCH_INTERVAL_MS = 5 * 60_000;
/** Short replies to subagent notices in a row that bring the stall reminder forward. */
export const FLOOD_NOTICES = 10;
/** A reply shorter than this (after trimming) is an acknowledgement, not work. */
export const SHORT_REPLY_CHARS = 80;
export const MAX_FAILURE_LINES = 3;
const FAILURE_WORDS = /fan-out|exhausted|blocked|\berrors?\b|ENOSPC|no space left|refus|timed? out/i;

export function newAwayState(now: number, note?: string): AwayState {
  return { active: true, since: now, note, events: [], unchanged: 0, askedForList: false, resting: false };
}

/** A todo item still to do: pending or in progress. */
export const hasOpenItems = (s: TodoState): boolean => open(s).length > 0;

export const AWAY_RULES =
  "The user is away (away mode). Until they return:\n" +
  "- Do not ask them anything (ask_user_question is blocked). Where you would ask, pick the option you would recommend, " +
  "state the assumption in one line, and go on.\n" +
  "- Keep the planned work in the todo list and keep working through it. Do not stop while an item can still move.\n" +
  "- When an item cannot go on without the user (a decision only they can make, access, a broken dependency), set it to " +
  "status blocked with the reason in its text, and continue with the other items.\n" +
  "- Check real progress (commits, merges, the build queue) at least every 30-45 min. A notice that a child has a tool open is not progress.\n" +
  "- When a child is stuck or a budget or cap is exhausted, fix it or restart it instead of waiting.\n" +
  "- Stop only when every item is done or blocked. Then end with a short summary: done, blocked (and why), and what you assumed.";

const open = (s: TodoState) => s.items.filter((t) => t.status === "pending" || t.status === "in_progress");
const blocked = (s: TodoState) => s.items.filter((t) => t.status === "blocked");
export const todoFingerprint = (s: TodoState): string => s.items.map((t) => `${t.id}:${t.status}:${t.text}`).join("|");
const line = (t: TodoItem) => `#${t.id} ${t.text}`;

/**
 * What to do when the agent stops while the user is away. Mutates `st` (fingerprint, counters, events).
 * Returns the message that starts the next turn, or undefined to let the run end.
 */
export function onSettled(st: AwayState, todo: TodoState, now: number, aborted: boolean): string | undefined {
  if (!st.active || aborted) return undefined;
  const fp = todoFingerprint(todo);
  if (st.resting) {
    if (fp === st.lastFingerprint) return undefined;
    st.resting = false;
    st.unchanged = 0;
  }
  if (todo.items.length === 0) {
    if (st.askedForList) return undefined;
    st.askedForList = true;
    st.lastFingerprint = fp;
    st.events.push({ at: now, kind: "nudge", text: "asked for a todo list of the remaining work" });
    return (
      "Away mode: the user is still away. If any planned work is left, put it in the todo list now (blocked items as " +
      "status blocked) and continue. If everything is finished, reply with a short summary and stop."
    );
  }
  const left = open(todo);
  if (left.length === 0) {
    st.resting = true;
    st.lastFingerprint = fp;
    const b = blocked(todo);
    st.events.push(
      b.length
        ? { at: now, kind: "blocked", text: `stopped: everything left is blocked (${b.map(line).join("; ")})` }
        : { at: now, kind: "done", text: "all todo items done" },
    );
    return undefined;
  }
  st.unchanged = fp === st.lastFingerprint ? st.unchanged + 1 : 0;
  st.lastFingerprint = fp;
  if (st.unchanged >= MAX_UNCHANGED_NUDGES) {
    st.resting = true;
    st.events.push({ at: now, kind: "stalled", text: `stopped nudging: the list did not change after ${MAX_UNCHANGED_NUDGES} reminders (${left.map(line).join("; ")})` });
    return undefined;
  }
  st.events.push({ at: now, kind: "nudge", text: `${left.length} open: ${left.map(line).join("; ")}` });
  return (
    `Away mode: the user is still away and ${left.length} todo item${left.length === 1 ? " is" : "s are"} open:\n` +
    left.map((t) => `- ${line(t)} (${t.status})`).join("\n") +
    "\nContinue with the next one. If an item cannot go on without the user, set it to blocked with the reason, then go on with the rest."
  );
}

export interface Watchdog {
  /** The last value seen per progress signal (keyed by its label) and when that value last changed. */
  signals: Record<string, { value: string; changedAt: number }>;
  /** When the last stall reminder was sent, and how many were sent since the last progress. */
  lastStallAt?: number;
  stalls: number;
  /** A subagent notice was seen and the agent's reply to it is not in yet. */
  noticeOpen: boolean;
  /** Short replies to subagent notices in a row, since the last progress or reminder. */
  shortReplies: number;
}

export function newWatchdog(): Watchdog {
  return { signals: {}, stalls: 0, noticeOpen: false, shortReplies: 0 };
}

/**
 * Records what the progress signals read now. A signal whose value changed is progress: its clock restarts, the
 * stall count and the notice count start over. The first value of a signal is a baseline, not progress.
 */
export function observe(wd: Watchdog, snapshot: Record<string, string>, now: number): string[] {
  const changed: string[] = [];
  for (const [label, value] of Object.entries(snapshot)) {
    const prev = wd.signals[label];
    if (prev?.value === value) continue;
    wd.signals[label] = { value, changedAt: now };
    if (prev) changed.push(label);
  }
  if (changed.length) {
    wd.stalls = 0;
    wd.shortReplies = 0;
  }
  return changed;
}

/** Minutes since each signal last changed, in signal order. */
export function signalAges(wd: Watchdog, now: number): Array<{ label: string; minutes: number }> {
  return Object.entries(wd.signals).map(([label, s]) => ({ label, minutes: Math.floor((now - s.changedAt) / 60_000) }));
}

/** While the usage limit holds the run, nothing is expected to move: the clock restarts instead of counting. */
export function holdClock(wd: Watchdog, now: number): void {
  for (const s of Object.values(wd.signals)) s.changedAt = now;
}

/**
 * Whether a stall reminder is due now: planned work is open, the last reminder is at least stallMs ago, and either no
 * progress signal changed for stallMs, or the notices were answered with short replies FLOOD_NOTICES times in a row.
 */
export function stallDue(wd: Watchdog, now: number, opts: { stallMs: number; open: boolean }): boolean {
  if (!opts.open) return false;
  if (wd.lastStallAt !== undefined && now - wd.lastStallAt < opts.stallMs) return false;
  // Quiet means no signal changed: the newest change of any signal is the one that must be old enough.
  const times = Object.values(wd.signals).map((s) => s.changedAt);
  if (times.length && now - Math.max(...times) >= opts.stallMs) return true;
  return wd.shortReplies >= FLOOD_NOTICES;
}

/** Counts a reminder that is being sent. Returns its number in the row (1 for the first). */
export function recordStall(wd: Watchdog, now: number): number {
  wd.lastStallAt = now;
  wd.stalls += 1;
  wd.shortReplies = 0;
  return wd.stalls;
}

export const isSubagentNotice = (text: string): boolean =>
  text.trimStart().startsWith("Subagent needs attention") || text.includes("pi_subagents_notice");

/**
 * Follows the agent's replies to subagent notices. A reply is an assistant message without tool calls: its text short
 * enough to be an acknowledgement counts as a short reply, a longer one resets the row.
 */
export function noteMessage(wd: Watchdog, role: string | undefined, text: string, hasToolCalls: boolean): void {
  if (role !== "assistant") {
    if (isSubagentNotice(text)) wd.noticeOpen = true;
    return;
  }
  if (!wd.noticeOpen || hasToolCalls) return;
  wd.noticeOpen = false;
  wd.shortReplies = text.trim().length < SHORT_REPLY_CHARS ? wd.shortReplies + 1 : 0;
}

/** Lines that name a failure, newest file first and newest line first, at most MAX_FAILURE_LINES. */
export function failureLines(files: ReadonlyArray<{ name: string; text: string }>): string[] {
  const out: string[] = [];
  for (const f of files) {
    const lines = f.text.split("\n");
    for (let i = lines.length - 1; i >= 0 && out.length < MAX_FAILURE_LINES; i--) {
      if (FAILURE_WORDS.test(lines[i])) out.push(`${f.name}: ${lines[i].trim().slice(0, 200)}`);
    }
    if (out.length >= MAX_FAILURE_LINES) break;
  }
  return out;
}

const STALL_WORDING = [
  (n: number) =>
    `No progress for ${n} min. Do not just acknowledge notices. Check: are subagents alive and producing commits ` +
    '(status, their outputs: look for "fan-out", "exhausted", "blocked", "BLOCKED", errors), is the build queue running ' +
    "or refusing jobs, is a job hung. Fix the cause or mark the item blocked.",
  (n: number) =>
    `Second stall: no progress for ${n} min, and the last reminder changed nothing. Act now: restart or cancel the stuck ` +
    "child or job, or set the items it blocks to blocked with the reason, then say what you did.",
  (n: number) =>
    `Third stall: no progress for ${n} min. Stop answering notices with acknowledgements. Restart what is stuck, or mark ` +
    "what it blocks as blocked and go on with the rest. Do not wait for it to clear by itself.",
];

/** The stall reminder. `level` is the count in the row (1, 2, 3...); the wording escalates up to the third. */
export function stallText(p: {
  quietMin: number;
  level: number;
  signals: Array<{ label: string; minutes: number }>;
  shortReplies: number;
  failures: string[];
}): string {
  const wording = STALL_WORDING[Math.min(p.level, STALL_WORDING.length) - 1](p.quietMin);
  const out = [wording, "Last change per signal:", ...p.signals.map((s) => `- ${s.label}: changed ${s.minutes} min ago`)];
  if (p.shortReplies > 0) out.push(`Notices answered with a short reply in a row: ${p.shortReplies}.`);
  if (p.failures.length) out.push("Failure words in the newest subagent outputs:", ...p.failures.map((f) => `- ${f}`));
  return out.join("\n");
}

const hhmm = (ms: number) => new Date(ms).toISOString().slice(11, 16);

/** What the user reads on return: how long, what was answered for them, and where the work stands. */
export function report(st: AwayState, todo: TodoState, now: number): string {
  const mins = Math.round((now - st.since) / 60_000);
  const out = [`Away mode off (away ${mins} min, since ${hhmm(st.since)} UTC).`];
  const auto = st.events.filter((e) => e.kind === "dialog" || e.kind === "ask");
  if (auto.length) {
    out.push("Answered for you:");
    for (const e of auto) out.push(`- ${hhmm(e.at)} ${e.text}`);
  } else out.push("Nothing was answered for you.");
  const end = st.events.filter((e) => e.kind === "stalled" || e.kind === "done" || e.kind === "blocked").at(-1);
  if (end) out.push(`Last state: ${end.text}.`);
  const nudges = st.events.filter((e) => e.kind === "nudge").length;
  if (nudges) out.push(`Reminders sent to keep going: ${nudges}.`);
  const stalls = st.events.filter((e) => e.kind === "watchdog");
  if (stalls.length) out.push(`Progress watchdog: ${stalls.length} stall reminder(s); last: ${stalls.at(-1)?.text}.`);
  if (todo.items.length) {
    const d = todo.items.filter((t) => t.status === "done").length;
    const b = blocked(todo);
    out.push(`Todo: ${d}/${todo.items.length} done${b.length ? `, blocked: ${b.map(line).join("; ")}` : ""}.`);
  }
  return out.join("\n");
}
