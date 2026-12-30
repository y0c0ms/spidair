import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import loopGuard, { createLoopGuard, LOOP_MESSAGE } from "./index.ts";
import {
  assistantText,
  canonicalJson,
  DEFAULTS,
  detectCycle,
  hasBrokenArgs,
  isPoll,
  keyOf,
  type LoopGuardConfig,
  type LoopState,
  newLoopState,
  normalizeConfig,
  normalizeVolatile,
  onTextDelta,
  onToolCall,
  onToolResult,
  onTurnEnd,
  resultHash,
  startMessage,
  startTurn,
  type TextVerdict,
} from "./logic.ts";

// One model turn, run the way Pi runs it: each call is decided, runs and reports its result, then the turn ends.
type Step = { tool: string; input: unknown; result?: string; isError?: boolean };
interface TurnOut {
  calls: Array<{ block?: string; steers: string[] }>;
  end: string[];
}
let seq = 0;

function runTurn(st: LoopState, steps: Step[], opts: { text?: string; now?: number; cfg?: LoopGuardConfig } = {}): TurnOut {
  const cfg = opts.cfg ?? DEFAULTS;
  const now = opts.now ?? 0;
  startTurn(st);
  const calls = steps.map((s) => {
    const toolCallId = `call-${++seq}`;
    const v = onToolCall(st, cfg, { toolCallId, toolName: s.tool, input: s.input });
    const r = onToolResult(
      st,
      cfg,
      { toolCallId, isError: v.block !== undefined || s.isError === true, content: [{ type: "text", text: v.block ?? s.result ?? "ok" }] },
      now,
    );
    return { block: v.block, steers: [...v.steers, ...r.steers] };
  });
  return { calls, end: onTurnEnd(st, cfg, opts.text ?? "").steers };
}

const all = (out: TurnOut): string[] => [...out.calls.flatMap((c) => c.steers), ...out.end];
const bash = (command: string, result?: string, isError?: boolean): Step => ({ tool: "bash", input: { command }, result, isError });
const read = (path: string, result?: string): Step => ({ tool: "read", input: { path }, result });

test("a call key is the tool and its args in canonical JSON: sorted keys at every level, undefined members dropped", () => {
  assert.equal(canonicalJson({ b: 1, a: { d: [2, { z: 1, y: undefined, x: "s" }], c: null } }), '{"a":{"c":null,"d":[2,{"x":"s","z":1}]},"b":1}');
  assert.equal(keyOf("bash", { command: "ls", timeout: 5 }), keyOf("bash", { timeout: 5, command: "ls" }));
  assert.notEqual(keyOf("bash", { command: "ls" }), keyOf("read", { command: "ls" }));
  assert.notEqual(keyOf("bash", { command: "ls" }), keyOf("bash", { command: "ls -l" }));
});

test("a repeat counts once per turn: identical calls in one response are one, and the third turn steers", () => {
  const st = newLoopState();
  const b = bash("npm test");
  assert.deepEqual(all(runTurn(st, [b, b])), [], "two identical calls in one response: count 1");
  assert.deepEqual(all(runTurn(st, [b])), [], "count 2 only observes");
  assert.match(st.log.join("\n"), /observe bash \{"command":"npm test"\} x2/);
  const third = all(runTurn(st, [b]));
  assert.equal(third.length, 1);
  assert.match(third[0], /^Loop guard: `bash \{"command":"npm test"\}` has returned the same result 3 times in a row/);
});

test("changing a tool's args resets its streak; a different tool in between does not", () => {
  const st = newLoopState();
  const test1 = bash("npm test");
  const lint = bash("npm run lint");
  for (const s of [test1, test1, lint, test1, test1]) assert.deepEqual(all(runTurn(st, [s])), [], "no steer while the streak is broken");
  assert.equal(all(runTurn(st, [test1])).length, 1, "the third in a row after the change steers");

  const st2 = newLoopState();
  assert.deepEqual(all(runTurn(st2, [test1])), []);
  runTurn(st2, [read("a.ts")]);
  assert.deepEqual(all(runTurn(st2, [test1])), [], "count 2 across a read");
  runTurn(st2, [read("b.ts")]);
  assert.equal(all(runTurn(st2, [test1])).length, 1, "count 3 across two reads of other files");
});

test("ladder: observe at 2, steer at 3, block at 5, stop at 8 (blocked with the stop reason, and told to report)", () => {
  const st = newLoopState();
  const same = read("a.ts");
  for (let n = 1; n <= 9; n++) {
    const out = runTurn(st, [same]);
    const steers = all(out);
    const blocked = out.calls[0].block;
    if (n < 3 || n === 4) assert.deepEqual({ n, blocked, steers }, { n, blocked: undefined, steers: [] });
    if (n === 3) assert.match(steers[0], /same result 3 times/);
    if (n >= 5 && n <= 7) assert.match(blocked ?? "", new RegExp(`^Loop guard: blocked\\. .*has returned the same result ${n} times`), `n=${n}`);
    if (n === 8) {
      assert.match(blocked ?? "", /^Loop guard: stop\. .*refused as a repeat 8 times\. Do not call it again\. Stop now/);
      assert.equal(steers.length, 1, "the stop message is queued once");
      assert.match(steers[0], /Stop now and end your reply with a report of the blocker/);
    }
    if (n === 9) assert.match(blocked ?? "", /^Loop guard: stop\./, "still stopped after 8");
  }
  assert.ok(st.log.some((l) => l.startsWith("observe ")));
});

test("a two-call cycle (x, y, x, y, ...) is steered at 3 repetitions and refused at 5", () => {
  const st = newLoopState();
  const x = read("x.ts");
  const y = read("y.ts");
  const outs = [];
  for (let i = 0; i < 10; i++) outs.push(runTurn(st, [i % 2 === 0 ? x : y]));
  assert.deepEqual(all(outs[4]), [], "two repeats: no steer");
  assert.match(all(outs[5])[0], /^Loop guard: your last calls repeat a cycle of 2 calls 3 times with no change between the repeats/);
  for (let i = 6; i < 9; i++) assert.deepEqual(all(outs[i]), [], "steered once, then quiet until the block");
  assert.match(outs[9].calls[0].block ?? "", /^Loop guard: blocked\. This call is part of a cycle of 2 calls that has repeated 5 times/);
});

test("the cycle detector finds 2..5 call cycles repeated 3+ times, and nothing else", () => {
  assert.deepEqual(detectCycle(["a", "b", "a", "b", "a", "b"]), { keys: ["a", "b"], reps: 3 });
  assert.deepEqual(detectCycle(["z", "a", "b", "c", "a", "b", "c", "a", "b", "c"]), { keys: ["a", "b", "c"], reps: 3 });
  assert.equal(detectCycle(["a", "a", "a", "a"]), undefined, "one key repeated is a streak, not a cycle");
  assert.equal(detectCycle(["a", "b", "a", "b"]), undefined, "two repeats are not enough");
  assert.equal(detectCycle(["a", "b", "c", "d", "e", "f", "a", "b", "c", "d", "e", "f"]), undefined, "a 6-call cycle is out of range");
});

test("action-error loop: the same call failing with the same error is steered at 3 and refused at 5", () => {
  const st = newLoopState();
  const make = bash("make", "exit 2: missing dependency", true);
  const other = bash("true");
  const steered = [];
  for (let i = 0; i < 5; i++) {
    steered.push(all(runTurn(st, [make])));
    runTurn(st, [other]);
  }
  assert.deepEqual(steered[1], []);
  assert.match(steered[2].join("\n"), /`bash \{"command":"make"\}` failed the same way 3 times \(exit 2: missing dependency\)/);
  // The make failures are 5 now and the call is refused, even though the other command broke the streak of bash.
  const refused = runTurn(st, [make]).calls[0].block ?? "";
  assert.match(refused, /^Loop guard: blocked\. `bash \{"command":"make"\}` has failed the same way 5 times/);
});

test("monologue: the same reply text three turns running is steered, and the calls of the next turns are refused at five", () => {
  const st = newLoopState();
  const outs: TurnOut[] = [];
  for (let i = 0; i < 5; i++) outs.push(runTurn(st, [read(`f${i}.ts`)], { text: "Let me check the logs." }));
  assert.deepEqual(outs[1].end, []);
  assert.match(outs[2].end[0], /^Loop guard: your last 3 replies say the same thing: "Let me check the logs\."/);
  assert.equal(outs[4].calls[0].block, undefined, "count 5 is seen only at the end of turn 5");
  const sixth = runTurn(st, [read("g.ts")], { text: "Let me check the logs." });
  assert.match(sixth.calls[0].block ?? "", /^Loop guard: blocked\. Your last 5 replies said the same thing/);
  // A turn that says something else ends it: the call of the turn after that is not refused.
  assert.match(runTurn(st, [read("h.ts")], { text: "Found it." }).calls[0].block ?? "", /said the same thing/);
  assert.equal(runTurn(st, [read("i.ts")]).calls[0].block, undefined);
});

test("a wait or poll with an identical result is steered once at the 30th identical result (about 29 min here) and never blocked", () => {
  const st = newLoopState();
  const steered: Array<[number, string[]]> = [];
  for (let i = 0; i < 40; i++) {
    const out = runTurn(st, [bash("sleep 60 && pq status job-42", "job-42 running")], { now: i * 60_000 });
    assert.equal(out.calls[0].block, undefined, `poll ${i + 1} is never blocked`);
    if (all(out).length) steered.push([i + 1, all(out)]);
  }
  assert.equal(steered.length, 1, "steered once");
  assert.equal(steered[0][0], 30);
  assert.match(steered[0][1][0], /^Loop guard: you polled `bash \{"command":"sleep 60 && pq status job-42"\}` 30 times and the output did not change for about 29 min\. Check the job is alive \(pq status, the log mtime, the process\) instead of waiting\./);
});

test("a poll whose output changes never steers, however many times it runs", () => {
  const st = newLoopState();
  for (let i = 0; i < 60; i++) {
    const out = runTurn(st, [bash("pq result job-7", `step ${i}`)], { now: i * 60_000 });
    assert.deepEqual(all(out), []);
    assert.equal(out.calls[0].block, undefined);
  }
});

test("a turn of only polls is not a monologue, however often it says the same thing", () => {
  const st = newLoopState();
  for (let i = 0; i < 6; i++) {
    const out = runTurn(st, [bash("sleep 30", `build at ${i}`)], { text: "Waiting for the build.", now: i * 30_000 });
    assert.deepEqual(all(out), []);
    assert.equal(out.calls[0].block, undefined);
  }
});

test("calls with empty or broken args are steered at 2 and refused at 3", () => {
  const st = newLoopState();
  assert.deepEqual(all(runTurn(st, [{ tool: "bash", input: {} }])), []);
  assert.match(all(runTurn(st, [{ tool: "bash", input: {} }]))[0], /^Loop guard: `bash \{\}` was issued 2 times in a row with empty or broken arguments/);
  assert.match(runTurn(st, [{ tool: "bash", input: {} }]).calls[0].block ?? "", /^Loop guard: blocked\. `bash \{\}` was issued 3 times/);
});

test("an edit between two runs of the same failing command changes the steer: the fix is not reaching the cause", () => {
  const st = newLoopState();
  const failing = bash("npm test", "1 failing", true);
  const edit = (p: string): Step => ({ tool: "edit", input: { path: p, oldText: "a", newText: "b" } });
  runTurn(st, [failing]);
  runTurn(st, [edit("a.ts")]);
  assert.deepEqual(all(runTurn(st, [failing])), [], "count 2 only observes");
  runTurn(st, [edit("b.ts")]);
  const steers = all(runTurn(st, [failing]));
  assert.ok(steers.some((s) => /^Loop guard: Your changes did not change the result of `bash \{"command":"npm test"\}` \(3 times\)\. The fix is not reaching the cause/.test(s)), steers.join("\n"));
  assert.ok(steers.some((s) => /failed the same way 3 times/.test(s)), "the error loop steers too");
});

test("volatile parts (durations, pids, times, temp paths) do not make a result new; a real difference does", () => {
  assert.equal(
    resultHash("1 failing in 0.23s (pid 1234) at 10:11:12, log /tmp/run.Ab3/out"),
    resultHash("1 failing in 0.31 s (pid 9876) at 11:00:01, log /tmp/run.Zz9/out"),
  );
  assert.equal(normalizeVolatile("took 12m34s"), normalizeVolatile("took 3m5s"));
  assert.notEqual(resultHash("3 failing"), resultHash("4 failing"));
  const st = newLoopState();
  const runs = ["1 failing in 0.23s (pid 1234)", "1 failing in 0.31s (pid 9876)", "1 failing in 0.19s (pid 55)"];
  const steers = runs.map((r) => all(runTurn(st, [bash("npm test", r, true)])));
  assert.match(steers[2].join("\n"), /same result 3 times|failed the same way 3 times/);
});

test("a changed result restarts the streak: the steer comes 3 identical results after the change, not before", () => {
  const st = newLoopState();
  const run = (r: string) => all(runTurn(st, [bash("npm test", r)]));
  assert.deepEqual(run("r1"), []);
  assert.deepEqual(run("r1"), []);
  assert.deepEqual(run("r2"), [], "the third call (r2) is not the third identical result");
  assert.deepEqual(run("r2"), []);
  assert.equal(run("r2").length, 1);
});

test("the poll and monologue helpers: isPoll, hasBrokenArgs, assistantText", () => {
  assert.equal(isPoll("bash", { command: "sleep 5" }), true);
  assert.equal(isPoll("bash", { command: "echo pq status" }), true);
  assert.equal(isPoll("bash", { command: "npm test" }), false);
  assert.equal(isPoll("read", { command: "sleep 5" }), false);
  assert.equal(hasBrokenArgs({}), true);
  assert.equal(hasBrokenArgs({ command: "" }), true);
  assert.equal(hasBrokenArgs({ command: "ls" }), false);
  assert.equal(hasBrokenArgs(null), true);
  assert.equal(hasBrokenArgs("ls"), true);
  assert.equal(assistantText({ role: "assistant", content: [{ type: "text", text: "a" }, { type: "toolCall" }, { type: "text", text: "b" }] }), "a\nb");
  assert.equal(assistantText({ role: "user", content: "hi" }), "");
});

test("config: each value is checked, a bad one falls back to its default", () => {
  assert.deepEqual(
    normalizeConfig({
      enabled: "yes",
      observeAt: 0,
      steerAt: 2.5,
      blockAt: "5",
      stopAt: 9,
      brokenSteerAt: 1,
      brokenBlockAt: 4,
      pollSteerAt: 40,
      textLoop: "no",
      textChunkAt: 0,
      textSentenceAt: 3,
      textAbortAt: 1,
    }),
    { enabled: true, observeAt: 2, steerAt: 3, blockAt: 5, stopAt: 9, brokenSteerAt: 1, brokenBlockAt: 4, pollSteerAt: 40, textLoop: true, textChunkAt: 10, textSentenceAt: 3, textAbortAt: 1 },
  );
  assert.deepEqual(normalizeConfig({ enabled: false }), { ...DEFAULTS, enabled: false });
});

// Assistant text streamed in pieces, the way text_delta events arrive. Returns each piece's verdict.
function streamText(st: LoopState, cfg: LoopGuardConfig, text: string, size = 20): TextVerdict[] {
  const out: TextVerdict[] = [];
  for (let i = 0; i < text.length; i += size) out.push(onTextDelta(st, cfg, text.slice(i, i + size)));
  return out;
}

const CYCLE = "Check the cache before the build runs. Read the log for the failing step. Then retry the build once. ";

test("a reply that repeats a three-sentence cycle is steered once in its turn, and aborted at the next detection in that turn", () => {
  const st = newLoopState();
  startTurn(st);
  startMessage(st);
  const verdicts = streamText(st, DEFAULTS, "Plan: " + CYCLE.repeat(12));
  const steers = verdicts.flatMap((v) => v.steers);
  const steerAt = verdicts.findIndex((v) => v.steers.length > 0);
  const aborts = verdicts.flatMap((v, i) => (v.abort ? [i] : []));
  assert.equal(steers.length, 1, "one text-loop steer per turn");
  assert.equal(aborts.length, 1, "aborted once");
  assert.ok(aborts[0] > steerAt, "the abort comes after the steer, at a later detection");
  assert.match(steers[0], /^Loop guard: your reply repeats itself: ".*\| .*"; stop, state what you know, and take one concrete next step or report the blocker\.$/);
  assert.ok(st.log.some((l) => l.startsWith("abort: text loop")));
});

test("a numbered list of distinct items that share a prefix is not a text loop", () => {
  const st = newLoopState();
  startMessage(st);
  const items = Array.from({ length: 30 }, (_, i) => `${i + 1}. The reviewer confirms that the following item is correct: item ${i} has value ${(i * 7) % 13}.`);
  for (const v of streamText(st, DEFAULTS, items.join("\n"))) assert.deepEqual(v, { steers: [], abort: false });
});

test("a code block with repeated lines is not a text loop; the same lines outside a fence are", () => {
  const line = "    retry_budget = config.retries_value;\n";
  const fenced = newLoopState();
  startMessage(fenced);
  for (const v of streamText(fenced, DEFAULTS, "Here is the snippet.\n```python\n" + line.repeat(30) + "```\nDone.\n")) assert.deepEqual(v, { steers: [], abort: false });

  const outside = newLoopState();
  startMessage(outside);
  const steers = streamText(outside, DEFAULTS, "Here are the values.\n" + line.repeat(30)).flatMap((v) => v.steers);
  assert.equal(steers.length, 1);
  assert.match(steers[0], /repeats itself: "retry_budget = config.retries_value;"/);
});

test("text_loop off: a repeating reply is not watched", () => {
  const st = newLoopState();
  startMessage(st);
  const verdicts = streamText(st, { ...DEFAULTS, textLoop: false }, "Plan: " + CYCLE.repeat(12));
  assert.deepEqual(verdicts.filter((v) => v.steers.length || v.abort), []);
});

test("a new turn starts a fresh count: its first text-loop detection steers and does not abort", () => {
  const st = newLoopState();
  startTurn(st);
  startMessage(st);
  streamText(st, DEFAULTS, "Plan: " + CYCLE.repeat(12));
  startTurn(st);
  startMessage(st);
  const verdicts = streamText(st, DEFAULTS, "Plan: " + CYCLE.repeat(12));
  const firstSteer = verdicts.findIndex((v) => v.steers.length > 0);
  assert.ok(firstSteer >= 0);
  assert.equal(verdicts[firstSteer].abort, false);
  assert.equal(verdicts.filter((v) => v.abort).length, 1);
});

function fakePi() {
  const handlers: Record<string, Array<(event: any, ctx: unknown) => unknown>> = {};
  const sent: Array<{ message: { customType: string; content: string; display?: boolean }; options: { deliverAs?: string; triggerTurn?: boolean } }> = [];
  const pi = {
    on: (name: string, h: (event: any, ctx: unknown) => unknown) => (handlers[name] ??= []).push(h),
    sendMessage: (message: never, options: never) => sent.push({ message, options }),
  };
  const fire = (name: string, event: object, ctx: unknown = {}): unknown => {
    let last: unknown;
    for (const h of handlers[name] ?? []) last = h(event, ctx);
    return last;
  };
  return { pi, fire, sent, handlers };
}

// One turn through the Pi events: what tool_call returns, and the steer message (if any) sent at turn_end.
function piTurn(f: ReturnType<typeof fakePi>, command: string, result = "ok") {
  const toolCallId = `pi-${++seq}`;
  f.fire("turn_start", { type: "turn_start", turnIndex: 0, timestamp: 0 });
  const verdict = f.fire("tool_call", { type: "tool_call", toolCallId, toolName: "bash", input: { command } }) as { block?: boolean; reason?: string } | undefined;
  f.fire("tool_result", { type: "tool_result", toolCallId, toolName: "bash", input: { command }, content: [{ type: "text", text: verdict?.reason ?? result }], isError: verdict !== undefined });
  f.fire("turn_end", { type: "turn_end", turnIndex: 0, message: { role: "assistant", content: [] } });
  return verdict;
}

test("through Pi: a steer is one spidair-loop-guard message sent at turn_end; user input resets, extension input does not", () => {
  const f = fakePi();
  createLoopGuard(f.pi as never, { config: { ...DEFAULTS } });
  piTurn(f, "npm test");
  piTurn(f, "npm test");
  assert.equal(f.sent.length, 0);
  f.fire("input", { type: "input", text: "continue", source: "interactive" });
  piTurn(f, "npm test");
  piTurn(f, "npm test");
  f.fire("input", { type: "input", text: "more", source: "extension" });
  assert.equal(f.sent.length, 0, "no steer after one reset and two runs");
  piTurn(f, "npm test");
  assert.equal(f.sent.length, 1);
  assert.deepEqual(f.sent[0].options, { deliverAs: "steer" });
  assert.equal(f.sent[0].message.customType, LOOP_MESSAGE);
  assert.equal(f.sent[0].message.display, true);
  assert.match(f.sent[0].message.content, /same result 3 times in a row/);
});

test("through Pi: a refused call returns { block: true, reason } from tool_call", () => {
  const f = fakePi();
  createLoopGuard(f.pi as never, { config: { ...DEFAULTS } });
  for (let i = 0; i < 4; i++) assert.equal(piTurn(f, "npm test"), undefined);
  const refused = piTurn(f, "npm test");
  assert.equal(refused?.block, true);
  assert.match(refused?.reason ?? "", /^Loop guard: blocked\. `bash \{"command":"npm test"\}` has returned the same result 5 times/);
});

test("the extension is on by default and registers nothing when the loop-guard config says enabled: false", () => {
  const dir = mkdtempSync(join(tmpdir(), "spidair-loop-guard-"));
  const path = join(dir, "config.json");
  const before = process.env.SPIDAIR_CONFIG;
  try {
    writeFileSync(path, JSON.stringify({ "loop-guard": { enabled: false } }));
    process.env.SPIDAIR_CONFIG = path;
    const off = fakePi();
    loopGuard(off.pi as never);
    assert.deepEqual(Object.keys(off.handlers), []);

    writeFileSync(path, JSON.stringify({ "loop-guard": { steerAt: 4 } }));
    const on = fakePi();
    loopGuard(on.pi as never);
    assert.ok(on.handlers.tool_call?.length === 1 && on.handlers.turn_end?.length === 1 && on.handlers.input?.length === 1);
  } finally {
    if (before === undefined) delete process.env.SPIDAIR_CONFIG;
    else process.env.SPIDAIR_CONFIG = before;
    rmSync(dir, { recursive: true, force: true });
  }
});

test("through Pi: a looping reply is aborted at the second detection, and its steer goes out with the resume at agent_settled", () => {
  const f = fakePi();
  createLoopGuard(f.pi as never, { config: { ...DEFAULTS } });
  let aborted = 0;
  const ctx = { abort: () => (aborted += 1) };
  const message = { role: "assistant", content: [] };
  f.fire("turn_start", { type: "turn_start", turnIndex: 0, timestamp: 0 });
  f.fire("message_start", { type: "message_start", message });
  const text = "Plan: " + CYCLE.repeat(12);
  for (let i = 0; i < text.length; i += 20) {
    f.fire("message_update", { type: "message_update", message, assistantMessageEvent: { type: "text_delta", contentIndex: 0, delta: text.slice(i, i + 20), partial: message } }, ctx);
  }
  assert.equal(aborted, 1);
  assert.equal(f.sent.length, 0, "the steer waits for turn_end");
  f.fire("turn_end", { type: "turn_end", turnIndex: 0, message: { role: "assistant", content: [], stopReason: "aborted" } });
  assert.equal(f.sent.length, 0, "the steer is held until the aborted run settles");
  settled(f, true);
  assert.equal(f.sent.length, 1);
  assert.deepEqual(f.sent[0].options, { deliverAs: "steer", triggerTurn: true });
  assert.match(f.sent[0].message.content, /^Loop guard: your reply repeats itself: /);
});

// One assistant message that streams the looping text until the guard aborts it (or the text ends), then its turn ends.
function loopingTurn(f: ReturnType<typeof fakePi>, ctx: { abort: () => void }, text = "Plan: " + CYCLE.repeat(12)) {
  const message = { role: "assistant", content: [] };
  f.fire("turn_start", { type: "turn_start", turnIndex: 0, timestamp: 0 });
  f.fire("message_start", { type: "message_start", message });
  for (let i = 0; i < text.length; i += 20) {
    f.fire("message_update", { type: "message_update", message, assistantMessageEvent: { type: "text_delta", contentIndex: 0, delta: text.slice(i, i + 20), partial: message } }, ctx);
  }
  f.fire("turn_end", { type: "turn_end", turnIndex: 0, message: { role: "assistant", content: [], stopReason: "aborted" } });
}

// Pi's agent_settled for a run: aborted says whether the run ended by an abort.
function settled(f: ReturnType<typeof fakePi>, aborted: boolean) {
  f.fire("agent_settled", { type: "agent_settled", aborted });
}

const resumes = (f: ReturnType<typeof fakePi>) => f.sent.filter((s) => s.options.triggerTurn === true);

test("through Pi: a text-loop abort resumes the agent once, with the steer, at agent_settled", () => {
  const f = fakePi();
  createLoopGuard(f.pi as never, { config: { ...DEFAULTS } });
  let aborted = 0;
  const ctx = { abort: () => (aborted += 1) };
  loopingTurn(f, ctx);
  assert.equal(aborted, 1);
  assert.equal(f.sent.length, 0, "the steer is held: an aborted run would not poll for it");
  settled(f, true);
  assert.equal(f.sent.length, 1, "one message: the held steer, not also queued at turn_end");
  assert.deepEqual(f.sent[0].options, { deliverAs: "steer", triggerTurn: true });
  assert.equal(f.sent[0].message.customType, LOOP_MESSAGE);
  assert.match(f.sent[0].message.content, /^Loop guard: your reply repeats itself: ".*"; stop, state what you know, and take one concrete next step or report the blocker\.$/);

  // The resumed run is a normal run: it settles without a second resume.
  f.fire("turn_start", { type: "turn_start", turnIndex: 0, timestamp: 0 });
  f.fire("turn_end", { type: "turn_end", turnIndex: 0, message: { role: "assistant", content: [] } });
  settled(f, false);
  assert.equal(f.sent.length, 1);
});

test("through Pi: a second text loop in the same user turn aborts and does not resume", () => {
  const f = fakePi();
  createLoopGuard(f.pi as never, { config: { ...DEFAULTS } });
  let aborted = 0;
  const ctx = { abort: () => (aborted += 1) };
  f.fire("input", { type: "input", text: "go", source: "interactive" });
  loopingTurn(f, ctx);
  settled(f, true);
  assert.equal(resumes(f).length, 1);

  loopingTurn(f, ctx);
  assert.equal(aborted, 2, "the stubborn loop is aborted again");
  settled(f, true);
  assert.equal(resumes(f).length, 1, "no second resume in this user turn");
  assert.equal(f.sent.length, 2);
  assert.deepEqual(f.sent[1].options, { deliverAs: "steer" }, "the steer is queued for the user's next message");
  assert.match(f.sent[1].message.content, /^Loop guard: your reply repeats itself: /);

  // A new user message starts a new user turn, which may resume once.
  f.fire("input", { type: "input", text: "again", source: "interactive" });
  loopingTurn(f, ctx);
  settled(f, true);
  assert.equal(resumes(f).length, 2);
});

test("through Pi: an abort loop-guard did not make (the user's Esc, or another extension) is not resumed, even with a steer queued", () => {
  const f = fakePi();
  createLoopGuard(f.pi as never, { config: { ...DEFAULTS } });
  // Three identical bash calls: the steer at 3 is queued at turn_end and sent as usual.
  for (let i = 0; i < 3; i++) piTurn(f, "npm test");
  assert.equal(f.sent.length, 1);
  // The next run is aborted by the user (Esc) or another extension. loop-guard did not abort it, so nothing starts a run.
  f.fire("turn_start", { type: "turn_start", turnIndex: 0, timestamp: 0 });
  f.fire("turn_end", { type: "turn_end", turnIndex: 0, message: { role: "assistant", content: [], stopReason: "aborted" } });
  settled(f, true);
  assert.equal(f.sent.length, 1);
  assert.equal(resumes(f).length, 0);
});

test("through Pi: a stop-rung steer is consumed in its run and is not resumed at agent_settled", () => {
  const f = fakePi();
  createLoopGuard(f.pi as never, { config: { ...DEFAULTS } });
  // The stop rung (stopAt 8) is refused at the eighth repeat and steered at turn_end; Pi polls steers after a normal turn_end.
  for (let i = 0; i < 8; i++) piTurn(f, "npm test");
  assert.equal(f.sent.length, 2, "the steer at 3 and the stop at 8");
  assert.match(f.sent[1].message.content, /^Loop guard: stop\. /);
  assert.deepEqual(f.sent[1].options, { deliverAs: "steer" });
  settled(f, false);
  assert.equal(f.sent.length, 2, "no resume: the stop steer reaches the model in the same run");
  assert.equal(resumes(f).length, 0);
});

test("through Pi: thinking deltas are not watched by loop-guard", () => {
  const f = fakePi();
  createLoopGuard(f.pi as never, { config: { ...DEFAULTS } });
  let aborted = 0;
  const message = { role: "assistant", content: [] };
  f.fire("message_start", { type: "message_start", message });
  for (let i = 0; i < 12; i++) {
    f.fire("message_update", { type: "message_update", message, assistantMessageEvent: { type: "thinking_delta", contentIndex: 0, delta: CYCLE, partial: message } }, { abort: () => (aborted += 1) });
  }
  assert.equal(aborted, 0);
});
