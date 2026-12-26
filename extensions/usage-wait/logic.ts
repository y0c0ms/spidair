// usage-wait decisions, kept pure for tests: is a failed run a usage limit, when does the work resume, what the status
// line says. No Pi extension imports (the context-overflow check is pi-ai's, the one Pi itself uses).
import { isContextOverflow, type AssistantMessage } from "@earendil-works/pi-ai";
import type { UsageWindow } from "../usage/providers.ts";

export const MAX_CYCLES = 5;
export const DEFAULT_CAP_HOURS = 8;
/** The work resumes this long after the reset, so the limit is surely gone. */
export const RESET_MARGIN_MS = 60_000;
/** Without any reset time: probe after 15 minutes, doubling each time, up to 60. */
export const PROBE_MIN_MS = 15 * 60_000;
export const PROBE_MAX_MS = 60 * 60_000;
/** A usage window at or above this percentage counts as exhausted. */
export const EXHAUSTED_PCT = 99;

const LIMIT_PATTERN = /\b429\b|rate[ _-]?limit|usage limit|too many requests|exceed your account|hit your limit|quota/i;
const TRY_AGAIN_IN = /try again in (\d+(?:\.\d+)?)\s*(seconds?|secs?|minutes?|mins?|hours?|hrs?)\b/i;
const RESET_AT = /resets?\D{0,20}?(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?)/i;

/** A failed run whose error is a usage or rate limit. Context overflow is never a limit (Pi compacts for that). */
export function isUsageLimit(message: AssistantMessage, contextWindow: number): boolean {
  if (message.stopReason !== "error" || !message.errorMessage) return false;
  if (isContextOverflow(message, contextWindow)) return false;
  return LIMIT_PATTERN.test(message.errorMessage);
}

/** The latest reset among the exhausted windows that report one, in epoch ms; undefined when none does. */
export function exhaustedResetAt(windows: UsageWindow[]): number | undefined {
  let latest: number | undefined;
  for (const w of windows) {
    if (w.utilizationPct < EXHAUSTED_PCT && w.detail !== "rate-limited") continue;
    const at = w.resetsAt ? Date.parse(w.resetsAt) : Number.NaN;
    if (Number.isFinite(at) && (latest === undefined || at > latest)) latest = at;
  }
  return latest;
}

const UNIT_MS = { s: 1_000, m: 60_000, h: 3_600_000 } as const;

/** A reset time in the error text: "try again in 2 hours", or an ISO timestamp after "reset". Epoch ms, or undefined. */
export function resetFromText(text: string, now: number): number | undefined {
  const relative = TRY_AGAIN_IN.exec(text);
  if (relative) return now + Number(relative[1]) * UNIT_MS[relative[2][0].toLowerCase() as "s" | "m" | "h"];
  const absolute = RESET_AT.exec(text);
  if (absolute) {
    const at = Date.parse(absolute[1]);
    if (Number.isFinite(at)) return at;
  }
  return undefined;
}

/** The probe delay after `resumes` resumes already sent in a row: 15 min, 30 min, then 60 min. */
export function probeDelayMs(resumes: number): number {
  return Math.min(PROBE_MIN_MS * 2 ** resumes, PROBE_MAX_MS);
}

export interface ResumePlan {
  /** When the work resumes, epoch ms. */
  at: number;
  /** Where the time came from, for the report. */
  source: "usage window" | "error text" | "probe";
}

/** The first of: the latest exhausted window's reset, a reset in the error text, a probe. The first two add the margin. */
export function planResume(input: { windows: UsageWindow[]; errorText: string; now: number; resumes: number }): ResumePlan {
  const fromWindows = exhaustedResetAt(input.windows);
  if (fromWindows !== undefined) return { at: Math.max(fromWindows, input.now) + RESET_MARGIN_MS, source: "usage window" };
  const fromText = resetFromText(input.errorText, input.now);
  if (fromText !== undefined) return { at: Math.max(fromText, input.now) + RESET_MARGIN_MS, source: "error text" };
  return { at: input.now + probeDelayMs(input.resumes), source: "probe" };
}

const pad = (n: number) => String(n).padStart(2, "0");

/** The local clock time, "14:05". */
export function clockTime(at: number): string {
  const when = new Date(at);
  return `${pad(when.getHours())}:${pad(when.getMinutes())}`;
}

/** "usage limit · resuming 14:05 (in 2h13m)": the clock time and the minutes left, rounded up. */
export function resumeStatus(at: number, now: number): string {
  const minutes = Math.max(0, Math.ceil((at - now) / 60_000));
  const hours = Math.floor(minutes / 60);
  const left = hours > 0 ? `${hours}h${minutes % 60}m` : `${minutes}m`;
  return `usage limit · resuming ${clockTime(at)} (in ${left})`;
}
