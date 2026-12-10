#!/usr/bin/env node
// pi-vcc baseline for the compaction replay (docs/engine/VCC-REPLAY.md). Measurement tool only.
//
//   node engine/tools/vcc-baseline.mjs [--pi-vcc DIR] [--out vcc.json] <session.jsonl>...
//
// Runs pi-vcc's own compileRanked (default DIR: ~/projects/spidair-dev/node_modules/@sting8k/pi-vcc, loaded
// with the jiti next to it, as Pi loads extensions) at every recorded compaction point, with the same cut points
// and chaining as examples/replay.rs:
//   - lineage by parentId; dropped = lineage entries between the previous compaction's firstKeptEntryId and this
//     one's (the compaction entry itself when the kept id is not on the lineage);
//   - a compaction that drops no message seeds the chain with its recorded summary and is not a point;
//   - previous summary = pi-vcc's own summary of the previous point (the previous one again when it threw);
//   - where the previous recorded summary is model-written (markdown headings, no leading [Header]), a side chain
//     starts from it; its summaries 0, 1, 5 and 20 compactions later are written as `foreign`.
// Each point is wrapped in try/catch: an exception becomes `error` (pi-vcc throws on non-string bash commands).
// Output: [{session, points: [{line, dropped, summary, ms, error, foreign: [[k, summary], ...]}]}].
// Sessions are only read; pass copies anyway (the replay example writes a recall index next to them).

import { closeSync, createReadStream, openSync, readSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { homedir } from "node:os";
import { basename, join } from "node:path";
import { createInterface } from "node:readline";

const LATER = [0, 1, 5, 20];
const BRIEF = { budget: 1100, ceiling: 2000, perBlock: 15 }; // hooks/before-compact.ts RANKED_BRIEF_*

const args = process.argv.slice(2);
let piVcc = join(homedir(), "projects/spidair-dev/node_modules/@sting8k/pi-vcc");
let out = "vcc.json";
const sessions = [];
for (let i = 0; i < args.length; i++) {
  if (args[i] === "--pi-vcc") piVcc = args[++i];
  else if (args[i] === "--out") out = args[++i];
  else sessions.push(args[i]);
}
if (sessions.length === 0) {
  console.error("usage: vcc-baseline.mjs [--pi-vcc DIR] [--out vcc.json] <session.jsonl>...");
  process.exit(2);
}

const { createJiti } = createRequire(join(piVcc, "package.json"))("jiti");
const jiti = createJiti(join(piVcc, "index.ts"));
const { compileRanked } = await jiti.import(join(piVcc, "src/core/summarize.ts"));
const { toLiveMessage, toSummaryMessage } = await jiti.import(join(piVcc, "src/core/summary-messages.ts"));
const { calibrateCharsPerToken, estimateMessageContentChars } = await jiti.import(
  join(piVcc, "src/core/token-estimate.ts"),
);

/** Entries without their messages (those are re-read by offset). */
async function load(path) {
  const entries = [];
  const ids = new Map();
  let offset = 0;
  let messageIndex = 0;
  const rl = createInterface({ input: createReadStream(path), crlfDelay: Infinity });
  for await (const line of rl) {
    const len = Buffer.byteLength(line) + 1;
    let v = null;
    try {
      v = JSON.parse(line);
    } catch {}
    const e = { off: offset, len, type: v?.type, parentId: v?.parentId ?? null };
    if (typeof v?.id === "string") ids.set(v.id, entries.length);
    if (e.type === "message") e.globalIndex = messageIndex++;
    if (e.type === "compaction") {
      e.firstKept = v.firstKeptEntryId;
      e.summary = typeof v.summary === "string" ? v.summary : "";
      e.tokensBefore = v.tokensBefore;
    }
    entries.push(e);
    offset += len;
  }
  for (const e of entries) e.parent = e.parentId != null && ids.has(e.parentId) ? ids.get(e.parentId) : null;
  for (const e of entries) if (e.type === "compaction") e.firstKeptIdx = ids.get(e.firstKept);
  return entries;
}

function lineage(entries, i) {
  const path = [i];
  while (entries[path[path.length - 1]].parent != null && path.length <= entries.length) {
    path.push(entries[path[path.length - 1]].parent);
  }
  return path.reverse();
}

function plan(entries, c) {
  const path = lineage(entries, c);
  const at = path.length - 1;
  const cutOf = (pos) => {
    const k = entries[path[pos]].firstKeptIdx;
    const p = k == null ? -1 : path.slice(0, pos).indexOf(k);
    return p < 0 ? null : p;
  };
  let prevPos = -1;
  for (let p = at - 1; p >= 0; p--) {
    if (entries[path[p]].type === "compaction") {
      prevPos = p;
      break;
    }
  }
  const prevCut = prevPos < 0 ? 0 : (cutOf(prevPos) ?? prevPos);
  const cut = Math.max(cutOf(at) ?? at, prevCut);
  return { path, prevCut, cut, at, prev: prevPos < 0 ? null : path[prevPos] };
}

/** The messages of `lines` (message and custom_message entries) with their global indices. */
function messagesOf(fd, entries, lines) {
  const out = [];
  for (const i of lines) {
    const e = entries[i];
    if (e.type !== "message" && e.type !== "custom_message") continue;
    const buf = Buffer.alloc(e.len);
    readSync(fd, buf, 0, e.len, e.off);
    let v;
    try {
      v = JSON.parse(buf.toString("utf8"));
    } catch {
      continue;
    }
    const m = toLiveMessage(v);
    if (m) out.push({ message: m, index: e.globalIndex });
  }
  return out;
}

const isForeign = (s) => {
  const first = s.split("\n").find((l) => l.trim() !== "") ?? "";
  return !first.startsWith("[") && /^#{1,4} /m.test(s);
};
const hasConstraints = (s) => /^#{1,4} .*constraint/im.test(s);

const PATH_KEYS = ["path", "file_path", "filePath", "file"];
/** Pi's preparation.fileOps, from the dropped messages' tool calls. */
function fileOps(live) {
  const read = new Set();
  const modified = new Set();
  for (const { message } of live) {
    if (message.role !== "assistant" || !Array.isArray(message.content)) continue;
    for (const b of message.content) {
      if (b?.type !== "toolCall" || !b.arguments || typeof b.arguments !== "object") continue;
      const p = PATH_KEYS.map((k) => b.arguments[k]).find((x) => typeof x === "string");
      if (!p) continue;
      if (b.name === "read") read.add(p);
      if (b.name === "edit" || b.name === "write") modified.add(p);
    }
  }
  return { readFiles: [...read], modifiedFiles: [...modified] };
}

/** compileRanked as hooks/before-compact.ts calls it; `calib` = chars of the whole live window + summary. */
function vcc(live, previousSummary, calibChars, tokensBefore) {
  const converted = [];
  for (const { message, index } of live) {
    const m = toSummaryMessage(message);
    if (m) converted.push({ message: m, index });
  }
  const { charsPerToken } = calibrateCharsPerToken(calibChars + (previousSummary?.length ?? 0), tokensBefore);
  const start = performance.now();
  try {
    const summary = compileRanked({
      messages: converted.map((x) => x.message),
      sourceIndices: converted.map((x) => x.index),
      previousSummary,
      fileOps: fileOps(live),
      ranking: {
        maxBriefChars: Math.round(BRIEF.budget * charsPerToken),
        maxBriefCharsCeiling: Math.round(BRIEF.ceiling * charsPerToken),
        briefCharsPerBlock: Math.round(BRIEF.perBlock * charsPerToken),
      },
    });
    return { summary, ms: performance.now() - start, error: null };
  } catch (err) {
    return { summary: null, ms: performance.now() - start, error: String(err?.message ?? err) };
  }
}

const chars = (live) => live.reduce((n, { message }) => n + estimateMessageContentChars(message.content), 0);

async function run(path) {
  const entries = await load(path);
  const fd = openSync(path, "r");
  const ours = new Map();
  const chains = [];
  const points = [];
  for (let c = 0; c < entries.length; c++) {
    if (entries[c].type !== "compaction") continue;
    const p = plan(entries, c);
    const live = messagesOf(fd, entries, p.path.slice(p.prevCut, p.cut));
    if (live.length === 0) {
      ours.set(c, entries[c].summary);
      continue;
    }
    const calib = chars(live) + chars(messagesOf(fd, entries, p.path.slice(p.cut, p.at)));
    const tokensBefore = entries[c].tokensBefore;
    const prevOurs = p.prev == null ? undefined : ours.get(p.prev);
    const r = vcc(live, prevOurs, calib, tokensBefore);
    const point = { line: c, dropped: live.length, summary: r.summary ?? "", ms: r.ms, error: r.error, foreign: [] };
    for (const ch of chains.filter((ch) => ch.last === p.prev && ch.step < LATER[3])) {
      const next = vcc(live, ch.summary, calib, tokensBefore);
      ch.step += 1;
      ch.last = c;
      ch.summary = next.summary ?? ch.summary;
      if (LATER.includes(ch.step)) ch.point.foreign.push([ch.step, ch.summary]);
    }
    const prevRecorded = p.prev == null ? "" : entries[p.prev].summary;
    if (p.prev != null && isForeign(prevRecorded)) {
      const first = vcc(live, prevRecorded, calib, tokensBefore);
      point.foreign.push([0, first.summary ?? ""]);
      if (hasConstraints(prevRecorded)) chains.push({ last: c, step: 0, summary: first.summary ?? "", point });
    }
    points.push(point);
    ours.set(c, r.summary ?? prevOurs ?? "");
  }
  closeSync(fd);
  return { session: basename(path), points };
}

const results = [];
for (const s of sessions) {
  const start = performance.now();
  const r = await run(s);
  const errors = r.points.filter((p) => p.error).length;
  console.error(`${r.session}: ${r.points.length} points, ${errors} errors, ${((performance.now() - start) / 1000).toFixed(1)}s`);
  results.push(r);
}
writeFileSync(out, JSON.stringify(results));
