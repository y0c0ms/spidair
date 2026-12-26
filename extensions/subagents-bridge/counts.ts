// Turns a pi-subagents `status` reply into the counts the mascot and the status line show.
// total: active children (queued or running), from data.fleet.totalActive (foreground and background).
// blocked: active children that need attention (activityState "needs_attention" inside a queued or running run).
// running: total minus blocked. Pure, so the tests load this file directly.
export interface SubagentCounts {
  total: number;
  running: number;
  blocked: number;
}

const isObject = (v: unknown): v is Record<string, unknown> => v !== null && typeof v === "object" && !Array.isArray(v);
const ACTIVE_RUN_STATES: Record<string, true> = { queued: true, running: true };
const MAX_DEPTH = 8;

// Counts needs_attention steps under one node. Stops at MAX_DEPTH, so a malformed snapshot cannot hang the count.
function attentionUnder(node: unknown, depth: number): number {
  if (depth > MAX_DEPTH) return 0;
  if (Array.isArray(node)) return node.reduce<number>((sum, item) => sum + attentionUnder(item, depth + 1), 0);
  if (!isObject(node)) return 0;
  let n = node.activityState === "needs_attention" ? 1 : 0;
  for (const value of Object.values(node)) if (value !== null && typeof value === "object") n += attentionUnder(value, depth + 1);
  return n;
}

function attentionIn(snapshot: unknown): number {
  if (!isObject(snapshot) || !Array.isArray(snapshot.runs)) return 0;
  return snapshot.runs
    .filter((run): run is Record<string, unknown> => isObject(run) && typeof run.state === "string" && ACTIVE_RUN_STATES[run.state] === true)
    .reduce<number>((sum, run) => sum + attentionUnder(run, 0), 0);
}

/** Counts from the data of a successful status reply. A reply without a fleet counts as no children. */
export function countsFrom(data: unknown): SubagentCounts {
  const d = isObject(data) ? data : {};
  const fleet = isObject(d.fleet) ? d.fleet : {};
  const raw = fleet.totalActive;
  const total = typeof raw === "number" && Number.isSafeInteger(raw) && raw >= 0 ? raw : 0;
  const blocked = Math.min(total, attentionIn(d.asyncSnapshot));
  return { total, running: total - blocked, blocked };
}
