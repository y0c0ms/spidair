#!/usr/bin/env node
// Extracts a replay event stream (events.jsonl wire format, EXT.md section 8) from recorded Pi sessions, scrubbed.
//
// Usage: node engine/tools/ext-port/extract-scenarios.mjs --ext <away|thinking-guard|loop-guard> --out <file.jsonl>
//          [--max-sessions N] [--skip K] [--max-runs N] [--max-events N] [--sessions-dir <dir>]
//        node engine/tools/ext-port/extract-scenarios.mjs --merge <scenarios/<ext>>
//
// Reads top-level Pi session files (JSONL, entries with a `type`) under ~/.config/spidair/agent/sessions. Subagent
// child logs (entries with `recordType`) are skipped. Sessions qualify when they contain at least one tool call and
// two assistant replies. The first --skip qualifying sessions (sorted by path) are passed over; up to --max-sessions
// follow. Each session becomes one segment (session_start ... session_shutdown) in the output file.
//
// Output lines are {"event", "payload", "ctx"}. Only the events the extension subscribes to are written (the names
// from `pi.on("<name>"` in the extension source; see EXT_EVENTS). Free text is scrubbed (see scenarios/README.md).
// The scrub report goes to stdout as counts only. Message content, credentials and raw strings are never printed.
// Exit code 1 when the self-check finds any string that is neither a placeholder, a hash nor an identifier.
//
// Stdout is a JSON report. stderr carries errors only.

import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync, mkdirSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, relative, resolve } from "node:path";

// Events each extension subscribes to (pi.on names in extensions/<ext>/index.ts, read-only reference).
export const EXT_EVENTS = {
  away: ["session_start", "session_shutdown", "message_end", "tool_call", "agent_settled", "input"],
  "thinking-guard": [
    "session_start",
    "session_shutdown",
    "before_agent_start",
    "message_start",
    "message_update",
    "message_end",
    "agent_settled",
  ],
  // loop-guard: turn_start/turn_end bound each model turn; input resets its streaks on the user's own message.
  "loop-guard": [
    "session_start",
    "input",
    "turn_start",
    "message_start",
    "message_update",
    "tool_call",
    "tool_result",
    "turn_end",
    "agent_settled",
  ],
};

// Fields kept as they are: enum-like names and flags, never free text. A kept value must match IDENT or it is scrubbed.
const KEEP = new Set([
  "type", "role", "customType", "provider", "model", "modelId", "api", "stopReason", "toolName", "name", "thinkingLevel",
  "level", "previous", "kind", "source", "messageType", "reason", "mimeType", "version", "timestamp", "isError", "aborted",
]);
// Ids: replaced by a stable hash ("id-" + 12 hex of sha256). The same input gives the same hash in one run and across runs.
const IDS = new Set([
  "id", "parentId", "toolCallId", "firstKeptEntryId", "targetId", "fromId", "responseId", "providerPromptCacheKey",
  "parentSession",
]);
// Fixed values the extractor writes itself (not from the session). The self-check accepts them under these keys only.
const LITERAL_KEYS = new Set(["event", "cwd", "text", "reason", "source", "messageType", "previous"]);
const IDENT = /^[A-Za-z0-9_.:/+-]{1,64}$/;
const PLACEHOLDER = /^x{1,8}$/;
const HASHED = /^id-[0-9a-f]{12}$/;
const COMMAND = /^\/[a-z-]{1,20}$/;
const CTX = { hasUI: true, isIdle: true, cwd: "/work" };
const MAX_DEPTH = 6;
// Where a session holds free text under any key: a message's content, and the arguments of a tool call (their keys are the
// user's words too: `name`, `source`). Of a content block only its type and, for a tool call, the tool's name and the ids stay.
const ARGUMENTS = new Set(["input", "arguments"]);
const SIMPLE_KEY = /^[A-Za-z_][A-Za-z0-9_-]{0,39}$/;
const HASHED_KEY = /^key-[0-9a-f]{12}$/;

export function newStats() {
  return { scrubbedStrings: 0, keptIdentifiers: 0, keepRejected: 0, hashedIds: 0, arrayItemsDropped: 0, deepObjectsDropped: 0, leftover: 0 };
}

const digest = (v) => createHash("sha256").update(String(v)).digest("hex").slice(0, 12);
const hashId = (v) => `id-${digest(v)}`;
const placeholder = (s) => (s === "" ? "" : "x".repeat(Math.min(s.length, 8)));

/** The arguments of a tool call: every string is a placeholder, and a key that is not a plain word is hashed. */
function scrubArguments(v, stats, depth) {
  if (typeof v === "string") {
    stats.scrubbedStrings++;
    return placeholder(v);
  }
  if (Array.isArray(v)) {
    if (v.length > 4) stats.arrayItemsDropped += v.length - 4;
    return v.slice(0, 4).map((x) => scrubArguments(x, stats, depth + 1));
  }
  if (v && typeof v === "object") {
    if (depth > MAX_DEPTH) {
      stats.deepObjectsDropped++;
      return {};
    }
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [SIMPLE_KEY.test(k) ? k : `key-${digest(k)}`, scrubArguments(x, stats, depth + 1)]));
  }
  return v;
}

/** One block of a message's content. */
function scrubBlock(block, stats, depth) {
  if (!block || typeof block !== "object" || Array.isArray(block)) return scrubArguments(block, stats, depth);
  const kept = block.type === "toolCall" ? ["type", "name", "id"] : ["type"];
  return Object.fromEntries(
    Object.entries(block).map(([k, x]) =>
      kept.includes(k) && typeof x === "string" ? [k, scrubValue(x, k, stats, depth)] : [SIMPLE_KEY.test(k) ? k : `key-${digest(k)}`, scrubArguments(x, stats, depth + 1)]),
  );
}

// Scrub one value under its key. Strings: ids hashed, KEEP identifiers kept, everything else a placeholder of the same
// length class (1 to 8 x). Arrays keep their first 4 items; objects deeper than 6 levels become {}. Keys stay.
export function scrubValue(v, key, stats, depth = 0) {
  if (ARGUMENTS.has(key)) return scrubArguments(v, stats, depth);
  if (key === "content") return Array.isArray(v) ? v.slice(0, 4).map((b) => scrubBlock(b, stats, depth + 1)) : scrubArguments(v, stats, depth);
  if (typeof v === "string") {
    if (IDS.has(key)) {
      stats.hashedIds++;
      return v === "" ? "" : hashId(v);
    }
    if (KEEP.has(key)) {
      if (IDENT.test(v)) {
        stats.keptIdentifiers++;
        return v;
      }
      stats.keepRejected++;
    }
    stats.scrubbedStrings++;
    return placeholder(v);
  }
  if (Array.isArray(v)) {
    if (v.length > 4) stats.arrayItemsDropped += v.length - 4;
    return v.slice(0, 4).map((x) => scrubValue(x, key, stats, depth + 1));
  }
  if (v && typeof v === "object") {
    if (depth > MAX_DEPTH) {
      stats.deepObjectsDropped++;
      return {};
    }
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, scrubValue(x, k, stats, depth + 1)]));
  }
  return v;
}

/** Counts what the self-check finds in the arguments of a tool call: a string that says something, or a key that may. */
function argumentLeftovers(v, acc) {
  if (typeof v === "string") acc.n += v === "" || PLACEHOLDER.test(v) ? 0 : 1;
  else if (v && typeof v === "object") {
    for (const [k, x] of Object.entries(v)) {
      if (!Array.isArray(v) && !SIMPLE_KEY.test(k) && !HASHED_KEY.test(k)) acc.n++;
      argumentLeftovers(x, acc);
    }
  }
}

/** The same for a message's content: beside the arguments, a block says its type and, for a tool call, its tool and id. */
function contentLeftovers(v, acc) {
  if (!Array.isArray(v)) {
    argumentLeftovers(v, acc);
    return;
  }
  for (const block of v) {
    const { type, ...rest } = block && typeof block === "object" ? block : { rest: block };
    if (type !== undefined && !IDENT.test(type)) acc.n++;
    if (type === "toolCall") {
      const { name, id, ...others } = rest;
      if (name !== undefined && !IDENT.test(name) && !PLACEHOLDER.test(name)) acc.n++;
      if (id !== undefined && !HASHED.test(id) && id !== "") acc.n++;
      argumentLeftovers(others, acc);
    } else argumentLeftovers(rest, acc);
  }
}

// Self-check: every string left in an emitted line must be a placeholder, a hash, an identifier under a KEEP key, or a
// literal the extractor wrote under a LITERAL_KEYS key. Anything else counts as leftover. The arguments of a tool call and the
// content of a message have the stricter rules above, written apart from the scrub so that a fault in it is found.
export function leftovers(v, key = "", acc = { n: 0 }) {
  if (key === "input" || key === "arguments") {
    argumentLeftovers(v, acc);
    return acc;
  }
  if (key === "content") {
    contentLeftovers(v, acc);
    return acc;
  }
  if (typeof v === "string") {
    const ok =
      v === "" ||
      PLACEHOLDER.test(v) ||
      HASHED.test(v) ||
      (KEEP.has(key) && IDENT.test(v)) ||
      (LITERAL_KEYS.has(key) && (IDENT.test(v) || COMMAND.test(v)));
    if (!ok) acc.n++;
    return acc;
  }
  if (Array.isArray(v)) {
    for (const x of v) leftovers(x, key, acc);
    return acc;
  }
  if (v && typeof v === "object") {
    for (const [k, x] of Object.entries(v)) leftovers(x, k, acc);
  }
  return acc;
}

// Reads one session file. Returns main-session entries only (subagent child-log lines have recordType and are dropped).
export function readEntries(file) {
  const out = [];
  for (const line of readFileSync(file, "utf8").split("\n")) {
    if (!line.trim()) continue;
    let e;
    try {
      e = JSON.parse(line);
    } catch {
      continue;
    }
    if (e && typeof e.type === "string" && !("recordType" in e)) out.push(e);
  }
  return out;
}

const blocksOf = (m) => (Array.isArray(m.content) ? m.content : typeof m.content === "string" ? [{ type: "text", text: m.content }] : []);
const isToolCall = (b) => b && b.type === "toolCall";
const hasToolCall = (m) => m.role === "assistant" && blocksOf(m).some(isToolCall);

// A session qualifies when it has a tool call, at least two assistant replies (turns) and at least two user messages
// (two runs, so a segment can end on a run boundary).
export function qualifies(entries) {
  const msgs = entries.filter((e) => e.type === "message").map((e) => e.message ?? {});
  return msgs.some(hasToolCall) && msgs.filter((m) => m.role === "assistant").length >= 2 && msgs.filter((m) => m.role === "user").length >= 2;
}

// The Pi wire order per run, as the extension would see it:
//   input, before_agent_start, agent_start, turn_start, message_start, [message_update thinking_end], message_end,
//   tool_call (per tool call), tool_execution_start, tool_result, tool_execution_end, message_start, message_end,
//   turn_end, ... agent_end, agent_settled.
// A session entry sequence is mapped in file order (branches are not followed). Recorded thinking text has no deltas,
// so only thinking_end is emitted: thinking-guard's delta and loop paths are covered by the hand-written streams.
export function mapSession(entries, stats) {
  const out = [];
  // ctx is attached only where a handler reads it (session_start, agent_settled); other lines carry none.
  const emit = (event, payload, ctx) => out.push(ctx ? { event, payload, ctx } : { event, payload });
  let run = false;
  let turn = false;
  let level = null;
  const s = (v, key) => scrubValue(v, key, stats);

  const closeTurn = () => {
    if (turn) emit("turn_end", {});
    turn = false;
  };
  const closeRun = (aborted = false) => {
    closeTurn();
    if (run) {
      emit("agent_end", {});
      emit("agent_settled", { aborted }, CTX);
    }
    run = false;
  };
  const ensureRun = () => {
    if (!run) {
      emit("agent_start", {});
      run = true;
    }
  };
  const ensureTurn = () => {
    ensureRun();
    if (!turn) {
      emit("turn_start", {});
      turn = true;
    }
  };

  emit("session_start", { reason: "startup" }, CTX);
  entries.forEach((e, i) => {
    const next = entries[i + 1];
    if (e.type === "message") {
      const m = e.message ?? {};
      if (m.role === "user") {
        closeRun();
        const text = blocksOf(m).filter((b) => b.type === "text").map((b) => b.text ?? "").join("\n");
        const command = COMMAND.test(text.trim().split(/\s/)[0] ?? "") ? text.trim().split(/\s/)[0] : undefined;
        emit("input", { text: command ?? placeholder(text), source: "interactive" });
        emit("before_agent_start", { messageType: "user" });
        ensureRun();
        emit("message_start", { message: { role: "user" } });
        emit("message_end", { message: { role: "user", content: s(m.content, "content") } });
      } else if (m.role === "assistant") {
        ensureTurn();
        const thinking = blocksOf(m).some((b) => b.type === "thinking");
        emit("message_start", { message: { role: "assistant" } });
        if (thinking) emit("message_update", { assistantMessageEvent: { type: "thinking_end" } });
        emit("message_end", {
          message: { role: "assistant", content: s(m.content, "content"), stopReason: s(m.stopReason, "stopReason"), provider: s(m.provider, "provider"), model: s(m.model, "model") },
        });
        for (const b of blocksOf(m).filter(isToolCall)) {
          emit("tool_call", { toolName: s(b.name, "toolName"), toolCallId: s(b.id, "toolCallId"), input: s(b.arguments ?? {}, "input") });
        }
        if (!hasToolCall(m)) {
          closeRun(m.stopReason === "aborted");
        }
      } else if (m.role === "toolResult") {
        ensureTurn();
        const name = s(m.toolName, "toolName");
        const id = s(m.toolCallId, "toolCallId");
        emit("tool_execution_start", { toolName: name, toolCallId: id });
        emit("tool_result", { toolName: name, toolCallId: id, isError: m.isError === true, content: s(m.content, "content") });
        emit("tool_execution_end", { toolName: name, toolCallId: id, isError: m.isError === true });
        emit("message_start", { message: { role: "toolResult" } });
        emit("message_end", { message: { role: "toolResult", content: s(m.content, "content") } });
        if (!next || next.type !== "message" || next.message?.role !== "toolResult") closeTurn();
      }
    } else if (e.type === "model_change") {
      emit("model_select", { provider: s(e.provider, "provider"), modelId: s(e.modelId, "model") });
    } else if (e.type === "thinking_level_change") {
      emit("thinking_level_select", { previous: level, level: s(e.thinkingLevel, "thinkingLevel") });
      level = e.thinkingLevel;
    } else if (e.type === "compaction") {
      closeRun();
      emit("session_before_compact", {});
      emit("session_compact", {});
    }
  });
  closeRun();
  emit("session_shutdown", { reason: "quit" });
  return out;
}

// Keeps the first maxRuns runs (cut after the maxRuns-th agent_settled), and never more than maxEvents lines. The cut
// is always at a run boundary when one fits inside maxEvents; otherwise the segment ends at the last boundary inside it.
export function capAtRunEnd(events, maxEvents, maxRuns) {
  const settled = events.map((l, i) => (l.event === "agent_settled" ? i : -1)).filter((i) => i >= 0);
  let end = events.length;
  if (settled.length >= maxRuns) end = settled[maxRuns - 1] + 1;
  if (end > maxEvents) {
    const boundaries = settled.filter((i) => i < maxEvents);
    end = boundaries.length ? boundaries.at(-1) + 1 : maxEvents;
  }
  return events.slice(0, end);
}

// Extracts up to maxSessions qualifying sessions. Returns { segments: [{id, events}], sessions: [...], stats }.
export function extract({ ext, sessionsDir, maxSessions = 1, skip = 0, maxEvents = 200, maxRuns = 2 }) {
  if (!EXT_EVENTS[ext]) throw new Error(`unknown --ext ${ext}`);
  const files = listSessions(sessionsDir);
  const stats = newStats();
  const wanted = new Set(EXT_EVENTS[ext]);
  const leak = { n: 0 };
  const segments = [];
  let qualifying = 0;
  let passed = 0;
  for (const f of files) {
    const entries = readEntries(f);
    if (!qualifies(entries)) continue;
    qualifying++;
    const all = mapSession(entries, stats);
    // The self-check covers every mapped line, not only the ones this extension subscribes to.
    for (const line of all) leftovers(line, "", leak);
    const events = capAtRunEnd(all.filter((line) => wanted.has(line.event)), maxEvents, maxRuns);
    // A segment must end on a run boundary inside the cap. Sessions whose first run is longer are passed over.
    if (!events.some((l) => l.event === "agent_settled")) continue;
    if (passed++ < skip) continue;
    if (segments.length >= maxSessions) break;
    segments.push({ id: hashId(relative(sessionsDir, f)), events });
  }
  stats.leftover = leak.n;
  return { segments, qualifying, stats };
}

export function listSessions(dir) {
  const out = [];
  const walk = (d) => {
    if (!existsSync(d)) return;
    for (const name of readdirSync(d).sort()) {
      const p = join(d, name);
      const st = statSync(p);
      if (st.isDirectory()) walk(p);
      else if (name.endsWith(".jsonl")) out.push(p);
    }
  };
  walk(dir);
  return out;
}

// Writes the scrubbed lines and returns the counts. Refuses to write when the self-check finds a leftover string.
export function writeSegments({ ext, outFile, segments, stats }) {
  const lines = [];
  for (const seg of segments) for (const line of seg.events) lines.push(JSON.stringify(line));
  if (stats.leftover > 0) throw new Error(`self-check failed: ${stats.leftover} string(s) not scrubbed`);
  mkdirSync(dirname(outFile), { recursive: true });
  writeFileSync(outFile, `${lines.join("\n")}\n`);
  return { ext, file: outFile, lines: lines.length, segments: segments.map((s) => ({ session: s.id, events: s.events.length })), stats };
}

// Concatenates scenarios/<ext>/segments/*.jsonl (sorted by name) into scenarios/<ext>/events.jsonl.
export function merge(dir) {
  const segDir = join(dir, "segments");
  const files = readdirSync(segDir).filter((f) => f.endsWith(".jsonl")).sort();
  const parts = files.map((f) => readFileSync(join(segDir, f), "utf8").replace(/\n*$/, "\n"));
  writeFileSync(join(dir, "events.jsonl"), parts.join(""));
  return { ext: basename(dir), segments: files, lines: parts.join("").split("\n").length - 1 };
}

function parseArgs(argv) {
  const opts = { sessionsDir: join(homedir(), ".config/spidair/agent/sessions"), maxSessions: 1, skip: 0, maxEvents: 200, maxRuns: 2 };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      const v = argv[++i];
      if (v === undefined) throw new Error(`${a} needs a value`);
      return v;
    };
    if (a === "--ext") opts.ext = next();
    else if (a === "--out") opts.out = next();
    else if (a === "--max-sessions") opts.maxSessions = Number(next());
    else if (a === "--skip") opts.skip = Number(next());
    else if (a === "--max-events") opts.maxEvents = Number(next());
    else if (a === "--max-runs") opts.maxRuns = Number(next());
    else if (a === "--sessions-dir") opts.sessionsDir = resolve(next());
    else if (a === "--merge") opts.merge = next();
    else throw new Error(`unknown argument ${a}`);
  }
  return opts;
}

// Entry point (not run on import).
if (import.meta.url === `file://${process.argv[1]}`) {
  try {
    const opts = parseArgs(process.argv.slice(2));
    if (opts.merge) {
      process.stdout.write(`${JSON.stringify(merge(resolve(opts.merge)))}\n`);
    } else {
      if (!opts.ext || !opts.out) throw new Error("usage: --ext <away|thinking-guard|loop-guard> --out <file.jsonl> [--max-sessions N] [--skip K] [--max-runs N] [--max-events N]");
      const r = extract(opts);
      const written = writeSegments({ ext: opts.ext, outFile: resolve(opts.out), segments: r.segments, stats: r.stats });
      process.stdout.write(`${JSON.stringify({ ...written, qualifyingSessions: r.qualifying })}\n`);
    }
  } catch (err) {
    process.stderr.write(`extract-scenarios: ${err.message}\n`);
    process.exit(1);
  }
}
