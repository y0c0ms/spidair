import { test } from "node:test";
import assert from "node:assert/strict";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import compactionGuard, { GUARD_SOURCE, MIN_TURNS_BETWEEN_AUTO_COMPACT } from "./index.ts";

type Handler = (event: unknown, ctx: unknown) => unknown;

function handlersFor(load: (pi: ExtensionAPI) => void): Handler[] {
  const out: Handler[] = [];
  load({ on: (name: string, fn: Handler) => name === "session_before_compact" && out.push(fn) } as unknown as ExtensionAPI);
  return out;
}

const event = (reason: "manual" | "threshold" | "overflow", willRetry = false) => ({
  type: "session_before_compact",
  reason,
  willRetry,
  preparation: {
    firstKeptEntryId: "entry-42",
    tokensBefore: 120_000,
    messagesToSummarize: [{ role: "user", content: [{ type: "text", text: "old request" }], timestamp: 0 }],
    turnPrefixMessages: [],
    isSplitTurn: false,
  },
});

// Pi's rule for session_before_compact (dist/core/extensions/runner.js emit): every handler runs in load order,
// the last non-null result is kept, and the first cancel returns at once. Emulated here so the order is tested.
function emitBeforeCompact(handlers: Handler[], ev: unknown): unknown {
  let result: { cancel?: boolean } | undefined;
  for (const fn of handlers) {
    const r = fn(ev, {}) as { cancel?: boolean } | undefined;
    if (r) {
      result = r;
      if (r.cancel) return r;
    }
  }
  return result;
}

test("the guard returns a deterministic compaction for every reason, with Pi's fields", () => {
  for (const reason of ["manual", "threshold", "overflow"] as const) {
    const [fn] = handlersFor(compactionGuard);
    const result = fn(event(reason, reason === "overflow"), {}) as { compaction: Record<string, unknown> };
    assert.match(String(result.compaction.summary), /^Compacted without a model:/);
    assert.equal(result.compaction.firstKeptEntryId, "entry-42");
    assert.equal(result.compaction.tokensBefore, 120_000);
    assert.deepEqual(result.compaction.details, { source: GUARD_SOURCE, reason });
  }
});

test("when no compaction package answers (overflow with a failed cut), the guard's result is the one used", () => {
  const packageThatReturnsNothing: Handler = () => undefined;
  const result = emitBeforeCompact([...handlersFor(compactionGuard), packageThatReturnsNothing], event("overflow", true)) as {
    compaction: { summary: string };
  };
  assert.match(result.compaction.summary, /^Compacted without a model:/, "Pi never reaches its own summariser");
});

test("a compaction package's own result replaces the guard's", () => {
  const vcc: Handler = () => ({ compaction: { summary: "pi-vcc cut", firstKeptEntryId: "e", tokensBefore: 1 } });
  const result = emitBeforeCompact([...handlersFor(compactionGuard), vcc], event("threshold")) as { compaction: { summary: string } };
  assert.equal(result.compaction.summary, "pi-vcc cut");
});

test("churn guard cancels threshold auto-compactions until MIN_TURNS_BETWEEN_AUTO_COMPACT assistant turns have ended", () => {
  const handlers = new Map<string, Handler[]>();
  compactionGuard({
    on: (name: string, fn: Handler) => handlers.set(name, [...(handlers.get(name) ?? []), fn]),
  } as unknown as ExtensionAPI);
  const fire = (name: string, ev: unknown = {}) => emitBeforeCompact(handlers.get(name) ?? [], ev);

  // First threshold compaction runs and records session_compact.
  const first = fire("session_before_compact", event("threshold")) as { compaction?: unknown; cancel?: boolean };
  assert.ok(first.compaction && !first.cancel);
  fire("session_compact");

  // Immediate second threshold compaction is cancelled to protect prompt cache.
  const churn = fire("session_before_compact", event("threshold")) as { cancel?: boolean };
  assert.equal(churn.cancel, true);

  // Manual /compact and overflow are never cancelled even during cooldown.
  assert.ok((fire("session_before_compact", event("manual")) as { compaction?: unknown }).compaction);
  assert.ok((fire("session_before_compact", event("overflow", true)) as { compaction?: unknown }).compaction);

  // agent_end is not a turn: a run that ends does not open the window.
  for (let i = 0; i < MIN_TURNS_BETWEEN_AUTO_COMPACT; i++) fire("agent_end");
  assert.equal((fire("session_before_compact", event("threshold")) as { cancel?: boolean }).cancel, true);

  // Turns count inside one long run: the window opens after MIN_TURNS_BETWEEN_AUTO_COMPACT turn_end events, with no agent_end.
  for (let i = 0; i < MIN_TURNS_BETWEEN_AUTO_COMPACT - 1; i++) fire("turn_end");
  assert.equal((fire("session_before_compact", event("threshold")) as { cancel?: boolean }).cancel, true);
  fire("turn_end");
  const afterCooldown = fire("session_before_compact", event("threshold")) as { compaction?: unknown; cancel?: boolean };
  assert.ok(afterCooldown.compaction && !afterCooldown.cancel);
});

test("a cancel from a package stops the compaction, as before", () => {
  const cancel: Handler = () => ({ cancel: true });
  const result = emitBeforeCompact([...handlersFor(compactionGuard), cancel], event("manual")) as { cancel?: boolean; compaction?: unknown };
  assert.equal(result.cancel, true);
  assert.equal(result.compaction, undefined);
});

// --- Assistant notes on a package's (pi-vcc's) compaction: stored once, injected in place, byte-identical. ---
import { readFileSync } from "node:fs";
import { buildSessionContext, convertToLlm } from "@earendil-works/pi-coding-agent";
import { NOTES_ENTRY, storedNotes } from "./index.ts";
import { buildNotes, NOTES_HEADER } from "./notes.ts";

type Entry = Record<string, unknown> & { id: string; type: string };
const fixture = (): Entry[] =>
  readFileSync(new URL("./fixtures/session.jsonl", import.meta.url), "utf8")
    .split("\n")
    .filter(Boolean)
    .map((l) => JSON.parse(l))
    .filter((e) => e.type !== "session");

/** A session with the fixture branch, a pi-vcc compaction keeping e14 onward, and a fake Pi wired to the guard. */
function harness(branch: Entry[]) {
  const handlers = new Map<string, Handler[]>();
  const pi = {
    on: (name: string, fn: Handler) => handlers.set(name, [...(handlers.get(name) ?? []), fn]),
    appendEntry: (customType: string, data: unknown) => {
      const last = branch[branch.length - 1];
      branch.push({ type: "custom", id: `x${branch.length}`, parentId: last?.id ?? null, timestamp: "2026-11-25T11:00:00.000Z", customType, data });
    },
  } as unknown as ExtensionAPI;
  compactionGuard(pi);
  const ctx = { sessionManager: { getBranch: () => branch } };
  const fire = (name: string, ev: unknown) => {
    for (const fn of handlers.get(name) ?? []) fn(ev, ctx);
  };
  // Pi's emitContext: a deep copy of the context messages, handlers may edit in place; the payload is what convertToLlm sends.
  const payload = () => {
    const leaf = branch[branch.length - 1].id;
    const messages = structuredClone(buildSessionContext(branch as never, leaf).messages);
    const before = messages.slice();
    fire("context", { type: "context", messages });
    assert.equal(messages.length, before.length);
    messages.forEach((m, i) => assert.equal(m, before[i], "the message array is unchanged (edited in place only)"));
    return JSON.stringify(convertToLlm(messages));
  };
  return { fire, payload };
}

function compactWithVcc(branch: Entry[]): Entry {
  const last = branch[branch.length - 1];
  const comp: Entry = {
    type: "compaction", id: "c1", parentId: last.id, timestamp: "2026-11-25T10:59:00.000Z",
    summary: "[User Messages]\n- plan the port move\n\n---\n\nvcc brief", firstKeptEntryId: "e14", tokensBefore: 9000,
    details: { compactor: "pi-vcc" }, fromHook: true,
  };
  branch.push(comp);
  return comp;
}

test("on a package's compaction the notes are stored once in a custom entry keyed by the compaction id", () => {
  const branch = fixture();
  const { fire } = harness(branch);
  const comp = compactWithVcc(branch);
  fire("session_compact", { type: "session_compact", compactionEntry: comp, fromExtension: true, reason: "threshold", willRetry: false });
  const stored = branch.filter((e) => e.type === "custom" && e.customType === NOTES_ENTRY);
  assert.equal(stored.length, 1);
  assert.equal(storedNotes(branch, "c1"), buildNotes(branch.slice(0, branch.indexOf(comp)), "e14"));
  assert.match(storedNotes(branch, "c1")!, /Todo list \(latest state\):\n\[x\] #1 Read server config/);
});

test("the stored notes reach the model inside the summary, the custom entry itself does not", () => {
  const branch = fixture();
  const { fire, payload } = harness(branch);
  const comp = compactWithVcc(branch);
  fire("session_compact", { type: "session_compact", compactionEntry: comp, fromExtension: true, reason: "threshold", willRetry: false });
  const sent = JSON.parse(payload()) as Array<{ role: string; content: Array<{ text?: string }> }>;
  const summaryText = sent[0].content[0].text!;
  assert.ok(summaryText.includes(`vcc brief\n\n${NOTES_HEADER}\n`), "appended to the summary text");
  assert.ok(summaryText.includes(storedNotes(branch, "c1")!));
  const all = JSON.stringify(sent);
  assert.equal(all.split(NOTES_HEADER).length, 2, "notes appear once: the custom entry is not sent");
  assert.ok(all.includes("now the retry client"), "the kept tail is untouched");
});

test("two context calls and a resume give byte-identical payloads, and the stored text wins over a rebuild", () => {
  const branch = fixture();
  const first = harness(branch);
  const comp = compactWithVcc(branch);
  first.fire("session_compact", { type: "session_compact", compactionEntry: comp, fromExtension: true, reason: "threshold", willRetry: false });
  // Pretend notes.ts changed since: the stored bytes must still be the ones injected.
  const entry = branch.find((e) => e.customType === NOTES_ENTRY)!;
  (entry.data as { text: string }).text = `${NOTES_HEADER}\nstored text from an older notes.ts`;
  const a = first.payload();
  const b = first.payload();
  assert.equal(a, b);
  const resumed = harness(branch); // a fresh extension instance over the same session file
  resumed.fire("session_start", { type: "session_start" });
  assert.equal(resumed.payload(), a);
  assert.ok(a.includes("stored text from an older notes.ts"));
  assert.equal(branch.filter((e) => e.customType === NOTES_ENTRY).length, 1, "no second entry");
});

test("a compaction made before this change gets its notes built and stored on first use, then stays stable", () => {
  const branch = fixture();
  const { payload } = harness(branch);
  compactWithVcc(branch); // no session_compact seen by the guard
  const a = payload();
  assert.equal(branch.filter((e) => e.customType === NOTES_ENTRY).length, 1);
  assert.ok(a.includes("Todo list (latest state)"));
  assert.equal(payload(), a);
  assert.equal(harness(branch).payload(), a);
  assert.equal(branch.filter((e) => e.customType === NOTES_ENTRY).length, 1);
});

test("the guard's own summary carries the notes in the stored text and nothing is injected again", () => {
  const branch = fixture();
  const { fire, payload } = harness(branch);
  let result: { compaction: { summary: string; firstKeptEntryId: string; details: unknown } } | undefined;
  const ev = {
    ...event("overflow", true),
    branchEntries: branch.slice(),
    preparation: { ...event("overflow").preparation, firstKeptEntryId: "e14" },
  };
  for (const fn of handlersFor(compactionGuard)) result = fn(ev, {}) as typeof result;
  const summary = result!.compaction.summary;
  assert.match(summary, /^Compacted without a model:/);
  assert.ok(summary.includes(`\n\n${buildNotes(branch, "e14")}`), summary);
  const comp: Entry = { type: "compaction", id: "g1", parentId: branch[branch.length - 1].id, timestamp: "2026-11-25T10:59:00.000Z", summary, firstKeptEntryId: "e14", tokensBefore: 1, details: result!.compaction.details };
  branch.push(comp);
  fire("session_compact", { type: "session_compact", compactionEntry: comp, fromExtension: true, reason: "overflow", willRetry: true });
  assert.equal(branch.filter((e) => e.customType === NOTES_ENTRY).length, 0);
  assert.equal(payload().split("[Assistant Notes]").length, 2);
});

test("no compaction in context: the context hook leaves every message alone", () => {
  const branch = fixture();
  const { payload } = harness(branch);
  const sent = payload();
  assert.doesNotMatch(sent, /Assistant Notes/);
  assert.equal(branch.filter((e) => e.customType === NOTES_ENTRY).length, 0);
});
