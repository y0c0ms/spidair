// Data for welcome screen B (welcome.ts welcomeLayout): recent sessions of this cwd, the open todos of the newest one,
// and the provider usage from the /usage cache. Read after the first paint, never on the render path:
//   sessions  file names + mtime in the session dir, then per file a small head read (header, first user message)
//             and a bounded backward tail scan (byte search for marker strings) (last session_info name, last model_change, last todo state).
//             Session files can be hundreds of MB; at most HEAD_BYTES + TAIL_BUDGET bytes are read per file.
//   usage     usage-cache.json as /usage last wrote it, and auth.json for which providers are connected. No network.
// UI only: nothing here goes to the model.
import { open, readdir, stat } from "node:fs/promises";
import { join, resolve } from "node:path";
import { CLEAR_ENTRY, stateFromBranch, TODO_TOOL, type TodoState } from "../todo/list.ts";
import { loadAuthStore, readUsageCache, resolveConnectedProviders, type ProviderUsageResult } from "../usage/providers.ts";
import { RESUME_SLOTS, type UsageSlot, type WelcomeProvider, type WelcomeSession, type WelcomeTodo, type WelcomeUsage } from "./welcome.ts";

export const HEAD_BYTES = 64 * 1024;
export const TAIL_BUDGET = 8 * 1024 * 1024;
const CHUNK = 256 * 1024;

type Entry = {
  type?: string;
  customType?: string;
  name?: string;
  modelId?: string;
  message?: { role?: string; toolName?: string; content?: unknown; details?: unknown };
};

export interface SessionSummary extends WelcomeSession {
  // The todo list at the end of the file; undefined when the scan budget ran out before finding one.
  todo?: TodoState;
}

function parse(line: string): Entry | undefined {
  try {
    const e = JSON.parse(line);
    return e && typeof e === "object" ? (e as Entry) : undefined;
  } catch {
    return undefined;
  }
}

function userText(content: unknown): string {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content
    .filter((c): c is { type: "text"; text: string } => !!c && typeof c === "object" && (c as { type?: string }).type === "text")
    .map((c) => c.text)
    .join(" ");
}

const isTodoMark = (e: Entry): boolean =>
  (e.type === "custom" && e.customType === CLEAR_ENTRY) ||
  (e.type === "message" && e.message?.role === "toolResult" && e.message.toolName === TODO_TOOL);

// Lines holding one of `markers`, from the end of the file backwards, in chunks, until `visit` returns true or
// `budget` bytes are read. Only lines with a marker are decoded (a byte search), so big tool outputs cost little.
async function scanBack(
  fh: import("node:fs/promises").FileHandle,
  size: number,
  from: number,
  budget: number,
  markers: string[],
  visit: (line: string) => boolean,
): Promise<void> {
  const needles = markers.map((m) => Buffer.from(m, "utf8"));
  let pos = size;
  let carry = Buffer.alloc(0);
  let read = 0;
  // The complete lines in all[start, end), newest first.
  const lines = (all: Buffer, start: number, end: number): boolean => {
    const hits: Array<[number, number]> = [];
    for (const n of needles) {
      let i = all.indexOf(n, start);
      while (i >= 0 && i < end) {
        const s = all.lastIndexOf(10, i) + 1;
        let e = all.indexOf(10, i);
        if (e < 0 || e > end) e = end;
        hits.push([Math.max(s, start), e]);
        i = all.indexOf(n, e);
      }
    }
    hits.sort((a, b) => b[0] - a[0]);
    let last = -1;
    for (const [s, e] of hits) {
      if (s === last) continue;
      last = s;
      if (visit(all.toString("utf8", s, e))) return true;
    }
    return false;
  };
  while (pos > from && read < budget) {
    const len = Math.min(CHUNK, pos - from);
    pos -= len;
    const buf = Buffer.alloc(len);
    await fh.read(buf, 0, len, pos);
    read += len;
    const all = Buffer.concat([buf, carry]);
    // Bytes before the first newline may belong to a line that starts in the next (earlier) chunk.
    const firstNl = pos > from ? all.indexOf(10) : -1;
    if (pos > from && firstNl < 0) {
      carry = all;
      continue;
    }
    if (lines(all, firstNl + 1, all.length)) return;
    carry = all.subarray(0, Math.max(0, firstNl + 1));
    if (pos <= from) carry = Buffer.alloc(0);
  }
}

// Title, model and todo state of one session file. Undefined when the file is not a session or has no conversation.
export async function readSessionSummary(path: string, mtimeMs?: number): Promise<SessionSummary | undefined> {
  let fh: import("node:fs/promises").FileHandle | undefined;
  try {
    fh = await open(path, "r");
    const size = (await fh.stat()).size;
    const headLen = Math.min(size, HEAD_BYTES);
    const head = Buffer.alloc(headLen);
    await fh.read(head, 0, headLen, 0);
    const whole = headLen === size;
    const text = head.toString("utf8");
    // A cut last line in a partial head is dropped; the tail scan covers the rest.
    const lines = text.split("\n");
    const headEnd = whole ? size : Math.max(0, text.lastIndexOf("\n") + 1);
    if (!whole) lines.pop();
    let isSession = false;
    let headerTitle: string | undefined;
    let first: string | undefined;
    let name: string | undefined;
    let model: string | undefined;
    const marks: Entry[] = [];
    for (const [i, line] of lines.entries()) {
      if (!line) continue;
      const e = parse(line);
      if (!e) continue;
      if (i === 0 && e.type === "session") {
        isSession = true;
        const t = (e as { title?: unknown }).title;
        if (typeof t === "string" && t.trim()) headerTitle = t.trim();
      }
      if (e.type === "session_info" && typeof e.name === "string" && e.name.trim()) name = e.name.trim();
      if (e.type === "model_change" && typeof e.modelId === "string") model = e.modelId;
      if (e.type === "message" && e.message?.role === "user" && first === undefined) {
        const t = userText(e.message.content).replace(/\s+/g, " ").trim();
        if (t) first = t;
      }
      if (isTodoMark(e)) marks.push(e);
    }
    if (!isSession) return undefined;
    let todo: TodoState | undefined = whole || marks.length > 0 ? stateFromBranch(marks) : undefined;
    if (!whole) {
      // The newest name, model and todo state are near the end: scan back until all three are found.
      let tailName: string | undefined;
      let tailModel: string | undefined;
      let tailTodo: TodoState | undefined;
      await scanBack(fh, size, headEnd, TAIL_BUDGET, ['"session_info"', '"model_change"', CLEAR_ENTRY, `"toolName":"${TODO_TOOL}"`], (line) => {
        if (tailName === undefined && line.includes('"session_info"')) {
          const e = parse(line);
          if (e?.type === "session_info" && typeof e.name === "string" && e.name.trim()) tailName = e.name.trim();
        }
        if (tailModel === undefined && line.includes('"model_change"')) {
          const e = parse(line);
          if (e?.type === "model_change" && typeof e.modelId === "string") tailModel = e.modelId;
        }
        if (tailTodo === undefined && (line.includes(CLEAR_ENTRY) || line.includes(`"toolName":"${TODO_TOOL}"`))) {
          const e = parse(line);
          if (e && isTodoMark(e)) {
            const st = stateFromBranch([e]);
            // A failed todo call carries no state; keep looking further back.
            if (e.type === "custom" || st.items.length > 0 || hasState(e)) tailTodo = st;
          }
        }
        return tailName !== undefined && tailModel !== undefined && tailTodo !== undefined;
      });
      name = tailName ?? name;
      model = tailModel ?? model;
      // Head todo marks are only trusted when the scan covered everything after the head: otherwise the list may
      // have changed in the unread middle.
      todo = tailTodo ?? (size - headEnd <= TAIL_BUDGET ? todo : undefined);
    }
    // The header title (sessions imported from other harnesses carry one) comes after any session_info name.
    name ??= headerTitle;
    const title = name ?? first;
    if (title === undefined) return undefined;
    return { path, title, named: name !== undefined, model, mtimeMs: mtimeMs ?? (await fh.stat()).mtimeMs, todo };
  } catch {
    return undefined;
  } finally {
    await fh?.close().catch(() => {});
  }
}

function hasState(e: Entry): boolean {
  const d = e.message?.details as { state?: { items?: unknown } } | undefined;
  return Array.isArray(d?.state?.items);
}

export function todoSummary(state: TodoState | undefined): WelcomeTodo | null {
  if (!state || state.items.length === 0) return null;
  const open = state.items
    .filter((i) => i.status !== "done")
    .map((i) => ({ text: i.text, status: i.status === "in_progress" ? ("in_progress" as const) : ("pending" as const) }));
  if (open.length === 0) return null;
  return { done: state.items.length - open.length, total: state.items.length, open };
}

const samePath = (a: string, b: string): boolean =>
  process.platform === "win32" ? resolve(a).toLowerCase() === resolve(b).toLowerCase() : resolve(a) === resolve(b);

// The newest sessions in `dir` (not recursive; subfolders hold subagent artifacts), without `exclude` (the current
// session), and the open todos of the newest one.
export async function readRecentSessions(
  dir: string,
  opts: { exclude?: string; limit?: number } = {},
): Promise<{ sessions: WelcomeSession[]; todo: WelcomeTodo | null }> {
  const limit = opts.limit ?? RESUME_SLOTS;
  let names: string[];
  try {
    names = (await readdir(dir, { withFileTypes: true })).filter((d) => d.isFile() && d.name.endsWith(".jsonl")).map((d) => d.name);
  } catch {
    return { sessions: [], todo: null };
  }
  const files = (
    await Promise.all(
      names.map(async (n) => {
        const path = join(dir, n);
        try {
          return { path, mtimeMs: (await stat(path)).mtimeMs };
        } catch {
          return undefined;
        }
      }),
    )
  )
    .filter((f): f is { path: string; mtimeMs: number } => f !== undefined && !(opts.exclude && samePath(f.path, opts.exclude)))
    .sort((a, b) => b.mtimeMs - a.mtimeMs);
  const found: SessionSummary[] = [];
  // Empty or broken files are skipped, so a few more than `limit` are looked at.
  for (const f of files.slice(0, limit * 3)) {
    if (found.length >= limit) break;
    const s = await readSessionSummary(f.path, f.mtimeMs);
    if (s) found.push(s);
  }
  return {
    sessions: found.map(({ todo: _todo, ...s }) => s),
    todo: todoSummary(found[0]?.todo),
  };
}

const SLOT_PATTERNS = [/^5h/i, /7d|week/i, /month|30d/i];

function slotsOf(result: ProviderUsageResult | undefined): WelcomeProvider["slots"] {
  const windows = result?.windows ?? [];
  const pick = (re: RegExp): UsageSlot | undefined => {
    const w = windows.find((x) => re.test(x.label));
    return w ? { pct: w.utilizationPct, resetsAt: w.resetsAt, limited: /rate.?limit/i.test(w.detail ?? "") } : undefined;
  };
  return [pick(SLOT_PATTERNS[0]), pick(SLOT_PATTERNS[1]), pick(SLOT_PATTERNS[2])];
}

// Every connected provider with its cached windows. Providers without a cache entry say so; with no provider
// connected (no auth found), whatever the cache holds is shown.
export function readWelcomeUsage(opts: { cachePath: string; authPath: string; env: Record<string, string | undefined> }): WelcomeUsage {
  const cache = readUsageCache(opts.cachePath);
  let connected: Array<{ id: string; label: string }> = [];
  try {
    connected = resolveConnectedProviders(loadAuthStore(opts.authPath), opts.env);
  } catch {}
  const ids = connected.length > 0 ? connected.map((p) => p.id) : Object.keys(cache);
  let fetchedAt: number | undefined;
  const providers = ids.map((id): WelcomeProvider => {
    const entry = cache[id];
    if (entry && typeof entry.fetchedAt === "number") fetchedAt = Math.max(fetchedAt ?? 0, entry.fetchedAt);
    const result = entry?.result;
    const label = connected.find((p) => p.id === id)?.label ?? result?.label ?? id;
    const slots = slotsOf(result);
    const note = !result ? "no data · /usage" : (result.balance ?? result.note ?? (result.windows ?? []).map((w) => `${w.label} ${w.utilizationPct}%`).join(" · ")) || undefined;
    return { label, slots, note };
  });
  return { fetchedAt, providers };
}
