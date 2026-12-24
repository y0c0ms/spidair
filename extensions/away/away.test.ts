import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createAway, AWAY_MESSAGE } from "./index.ts";
import { MAX_UNCHANGED_NUDGES, failureLines, newAwayState, newWatchdog, noteMessage, onSettled, report, stallDue, observe } from "./logic.ts";
import { realWatchIO, WALK_MAX_DEPTH, type WatchFile, type WatchIO } from "./watch.ts";
import type { TodoState } from "../todo/list.ts";

const todo = (...items: Array<[number, string, "pending" | "in_progress" | "done" | "blocked"]>): TodoState => ({
  items: items.map(([id, text, status]) => ({ id, text, status })),
  nextId: items.length + 1,
});

test("logic: open items get a reminder; only-blocked or all-done ends the run; an unchanged list stalls after the limit", () => {
  const st = newAwayState(0);
  const list = todo([1, "port fixes", "done"], [2, "run tests", "pending"]);
  assert.match(onSettled(st, list, 1, false) ?? "", /1 todo item is open:\n- #2 run tests \(pending\)/);
  for (let i = 1; i < MAX_UNCHANGED_NUDGES; i++) assert.ok(onSettled(st, list, 2, false), "still nudging");
  assert.equal(onSettled(st, list, 3, false), undefined, "stalled");
  assert.equal(st.events.at(-1)?.kind, "stalled");
  // The list moves again: nudging resumes.
  const moved = todo([1, "port fixes", "done"], [2, "run tests", "in_progress"]);
  assert.ok(onSettled(st, moved, 4, false));
  const blocked = todo([1, "port fixes", "done"], [2, "push: needs the owner's token", "blocked"]);
  assert.equal(onSettled(st, blocked, 5, false), undefined);
  assert.match(st.events.at(-1)?.text ?? "", /everything left is blocked \(#2 push: needs the owner's token\)/);
  assert.equal(onSettled(st, blocked, 6, false), undefined, "resting until the list changes");
  const done = todo([1, "port fixes", "done"], [2, "push", "done"]);
  assert.equal(onSettled(st, done, 7, false), undefined);
  assert.equal(st.events.at(-1)?.kind, "done");
});

test("logic: no list asks once for one; an aborted run (Esc) is never pushed on", () => {
  const st = newAwayState(0);
  assert.match(onSettled(st, todo(), 1, false) ?? "", /put it in the todo list/);
  assert.equal(onSettled(st, todo(), 2, false), undefined, "asked once");
  const st2 = newAwayState(0);
  assert.equal(onSettled(st2, todo([1, "x", "pending"]), 1, true), undefined);
});

test("logic: the report lists what was answered for the user and where the work stands", () => {
  const st = newAwayState(Date.UTC(2026, 10, 25, 23, 0));
  st.events.push({ at: Date.UTC(2026, 10, 25, 23, 30), kind: "dialog", text: 'select "Cache expired": cancelled (the safe answer)' });
  const text = report(st, todo([1, "a", "done"], [2, "b", "blocked"]), Date.UTC(2026, 10, 26, 1, 0));
  assert.match(text, /^Away mode off \(away 120 min, since 23:00 UTC\)\./);
  assert.match(text, /- 23:30 select "Cache expired": cancelled/);
  assert.match(text, /Todo: 1\/2 done, blocked: #2 b\./);
});

function fakePi(branch: unknown[] = []) {
  const tools: Record<string, { execute: Function }> = {};
  const commands: Record<string, { handler: Function }> = {};
  const handlers: Record<string, Function> = {};
  const sent: Array<{ message: { customType: string; content: string }; options: { triggerTurn?: boolean } }> = [];
  const notes: string[] = [];
  const status = new Map<string, string | undefined>();
  const ctx = {
    hasUI: true,
    sessionManager: { getBranch: () => branch },
    ui: { notify: (t: string) => notes.push(t), setStatus: (k: string, v?: string) => status.set(k, v) },
  };
  const listeners: Record<string, Function> = {};
  const pi = {
    events: { on: (ch: string, h: Function) => (listeners[ch] = h), emit: (ch: string, d: unknown) => listeners[ch]?.(d) },
    on: (n: string, h: Function) => (handlers[n] = h),
    registerTool: (t: { name: string; execute: Function }) => (tools[t.name] = t),
    registerCommand: (n: string, c: { handler: Function }) => (commands[n] = c),
    sendMessage: (message: never, options: never) => sent.push({ message, options }),
  };
  return { pi, tools, commands, handlers, sent, notes, status, ctx, listeners };
}

const todoResult = (state: TodoState) => ({ type: "message", message: { role: "toolResult", toolName: "todo", details: { state } } });

test("the afk tool turns it on; dialogs are cancelled and recorded; ask_user_question is blocked; typing turns it off with a report", async () => {
  const f = fakePi([todoResult(todo([1, "build", "pending"]))]);
  createAway(f.pi as never, { now: () => Date.UTC(2026, 10, 25, 23, 0) });
  const r = await f.tools.afk.execute("1", { note: "going to sleep" }, undefined, undefined, f.ctx);
  assert.match(r.content[0].text, /^Away mode is on\.\nThe user is away/);
  assert.equal(globalThis.__spidairAway?.active, true);
  assert.match(f.status.get("spidair-away") ?? "", /afk since 23:00 UTC/);
  globalThis.__spidairAway?.record?.("select", "Cache expired 12 min ago. Compact first?");
  const blocked = f.handlers.tool_call({ toolName: "ask_user_question", input: { questions: [{ question: "Which?" }] } });
  assert.equal(blocked.block, true);
  assert.match(blocked.reason, /The user is away/);
  assert.equal(f.handlers.tool_call({ toolName: "bash", input: {} }), undefined, "other tools run");
  f.handlers.agent_settled({ aborted: false }, f.ctx);
  assert.equal(f.sent.at(-1)?.options.triggerTurn, true, "open item: the next turn starts");
  assert.equal(f.sent.at(-1)?.message.customType, AWAY_MESSAGE);
  f.handlers.input({ source: "interactive", text: "morning" }, f.ctx);
  assert.equal(globalThis.__spidairAway?.active, false);
  const rep = f.sent.at(-1)?.message.content ?? "";
  assert.match(rep, /Away mode off/);
  assert.match(rep, /select "Cache expired 12 min ago\. Compact first\?": cancelled/);
  assert.match(rep, /wanted to ask .*Which\?/);
});

test("/afk with no open work does not start a turn; /afk off reports; input from rpc or an extension does not end it", async () => {
  const f = fakePi([]);
  createAway(f.pi as never);
  await f.commands.afk.handler("", f.ctx);
  assert.equal(f.sent.at(-1)?.options.triggerTurn, false);
  f.handlers.input({ source: "extension", text: "x" }, f.ctx);
  assert.equal(globalThis.__spidairAway?.active, true);
  await f.commands.afk.handler("off", f.ctx);
  assert.equal(globalThis.__spidairAway?.active, false);
  assert.match(f.notes.at(-1) ?? "", /Away mode off/);
});

test("no reminder while a background job or a subagent is still running; reminders resume when they are done", async () => {
  const f = fakePi([todoResult(todo([1, "build", "pending"]))]);
  createAway(f.pi as never);
  await f.tools.afk.execute("1", {}, undefined, undefined, f.ctx);
  const before = f.sent.length;
  f.listeners["spidair:jobs"]({ running: 1 });
  f.handlers.agent_settled({ aborted: false }, f.ctx);
  assert.equal(f.sent.length, before, "held while the job runs");
  f.listeners["spidair:jobs"]({ running: 0 });
  f.listeners["spidair:swarm-count"]({ running: 2 });
  f.handlers.agent_settled({ aborted: false }, f.ctx);
  assert.equal(f.sent.length, before, "held while subagents run");
  f.listeners["spidair:swarm-count"]({ running: 0 });
  f.handlers.agent_settled({ aborted: false }, f.ctx);
  assert.equal(f.sent.length, before + 1, "reminder once everything is done");
  f.handlers.input({ source: "interactive", text: "back" }, f.ctx);
});

test("no reminder while a usage-limit resume is scheduled; the reminder comes back once the resume is over", async () => {
  const f = fakePi([todoResult(todo([1, "build", "pending"]))]);
  createAway(f.pi as never);
  await f.tools.afk.execute("1", {}, undefined, undefined, f.ctx);
  const before = f.sent.length;
  f.listeners["spidair:usage-wait"]({ waiting: true });
  f.handlers.agent_settled({ aborted: false }, f.ctx);
  assert.equal(f.sent.length, before, "held while the usage limit resets");
  f.listeners["spidair:usage-wait"]({ waiting: false });
  f.handlers.agent_settled({ aborted: false }, f.ctx);
  assert.equal(f.sent.length, before + 1, "reminder once the resume is over");
  f.handlers.input({ source: "interactive", text: "back" }, f.ctx);
});

// Progress watchdog. The clock, the disk and git are fakes; each tick is run by hand from the scheduled callback.
const MIN = 60_000;

function fakeWatch() {
  const w = {
    heads: new Map<string, string | undefined>(),
    files: new Map<string, WatchFile[]>(),
    tails: new Map<string, string>(),
    reads: 0,
  };
  const io: WatchIO = {
    gitHeads: (repo) => (w.reads++, w.heads.get(repo)),
    files: (root, keep) => (w.reads++, (w.files.get(root) ?? []).filter((f) => !keep || keep(f.name))),
    tail: (path) => w.tails.get(path) ?? "",
  };
  return { io, w };
}

function fakeSchedule() {
  const timers: Array<{ run: () => void; everyMs: number; cleared: boolean }> = [];
  const schedule = (run: () => void, everyMs: number) => {
    const t = { run, everyMs, cleared: false };
    timers.push(t);
    return () => (t.cleared = true);
  };
  return { schedule, timers, live: () => timers.filter((t) => !t.cleared) };
}

const reminders = (f: { sent: Array<{ message: { content: string } }> }) =>
  f.sent.map((s) => s.message.content).filter((c) => /No progress for|Second stall|Third stall/.test(c));

function setup(branch: unknown[] = [todoResult(todo([1, "build", "pending"]))]) {
  const f = fakePi(branch);
  const clock = { t: Date.UTC(2026, 10, 25, 23, 0) };
  const { io, w } = fakeWatch();
  const sched = fakeSchedule();
  w.heads.set("/repo", "aaa");
  w.files.set("/queue", [{ path: "/queue/q.log", name: "q.log", mtime: 1000 }]);
  w.files.set("/runs", [{ path: "/runs/r1/status.json", name: "status.json", mtime: 1000 }]);
  createAway(f.pi as never, {
    now: () => clock.t,
    watch: io,
    schedule: sched.schedule,
    config: { watchRepos: ["/repo"], watchPaths: ["/queue"], watchSubagentDirs: ["/runs"] },
  });
  // Runs the scheduled check every 5 minutes for `minutes`, before each check `step` may change a signal.
  const tick = (minutes: number, step: (elapsedMin: number) => void = () => {}) => {
    for (let m = 5; m <= minutes; m += 5) {
      clock.t += 5 * MIN;
      step(m);
      sched.live()[0].run();
    }
  };
  return { f, clock, w, sched, tick };
}

const afk = (f: ReturnType<typeof fakePi>) => f.tools.afk.execute("1", {}, undefined, undefined, f.ctx);

test("watchdog: no reminder while a progress signal keeps changing", async () => {
  const s = setup();
  await afk(s.f);
  // Every 30 min one of the three signals moves: a commit, the build queue, the subagent status.
  s.tick(180, (m) => {
    if (m % 30 === 0) s.w.heads.set("/repo", `commit-${m}`);
    if (m % 30 === 10) s.w.files.set("/queue", [{ path: "/queue/q.log", name: "q.log", mtime: 1000 + m }]);
    if (m % 30 === 20) s.w.files.set("/runs", [{ path: "/runs/r1/status.json", name: "status.json", mtime: 1000 + m }]);
  });
  assert.deepEqual(reminders(s.f), []);
});

test("watchdog: one reminder after 45 min with no progress, with the facts", async () => {
  const s = setup();
  await afk(s.f);
  s.tick(40);
  assert.deepEqual(reminders(s.f), [], "not yet at 40 min");
  s.tick(5);
  const got = reminders(s.f);
  assert.equal(got.length, 1);
  assert.equal(s.f.sent.at(-1)?.options.triggerTurn, true);
  assert.match(got[0], /^No progress for 45 min\. Do not just acknowledge notices\./);
  assert.match(got[0], /is the build queue running or refusing jobs, is a job hung\./);
  assert.match(got[0], /- todo list: changed 45 min ago/);
  assert.match(got[0], /- commits in \/repo: changed 45 min ago/);
  assert.match(got[0], /- files under \/queue: changed 45 min ago/);
  assert.match(got[0], /- subagent runs: changed 45 min ago/);
  assert.doesNotMatch(got[0], /Failure words/, "no failure lines to show");
  assert.equal(s.f.state?.(), undefined);
});

test("watchdog: reminders are spaced by the stall minutes and escalate to the third", async () => {
  const s = setup();
  await afk(s.f);
  s.tick(200);
  const got = reminders(s.f);
  assert.equal(got.length, 4, "at 45, 90, 135 and 180 min");
  assert.match(got[0], /^No progress for 45 min\./);
  assert.match(got[1], /^Second stall: no progress for 90 min,/);
  assert.match(got[2], /^Third stall: no progress for 135 min\./);
  assert.match(got[3], /^Third stall: no progress for 180 min\./);
});

test("watchdog: a changed signal ends the stall; the wording starts over", async () => {
  const s = setup();
  await afk(s.f);
  s.tick(50);
  assert.equal(reminders(s.f).length, 1);
  s.w.heads.set("/repo", "bbb");
  s.tick(40, (m) => m === 5 && s.w.heads.set("/repo", "ccc"));
  // The commit at 55 min restarted the clock: 40 more quiet minutes is not yet 45.
  assert.equal(reminders(s.f).length, 1);
  s.tick(10);
  const got = reminders(s.f);
  assert.equal(got.length, 2);
  assert.match(got[1], /^No progress for 45 min\./, "first reminder again, not a second stall");
});

test("watchdog: failure words in the newest subagent outputs are quoted, at most three lines", async () => {
  const s = setup();
  s.w.files.set("/runs", [
    { path: "/runs/aaa/output-0.log", name: "output-0.log", mtime: 200 },
    { path: "/runs/bbb/output-0.log", name: "output-0.log", mtime: 100 },
  ]);
  s.w.tails.set("/runs/aaa/output-0.log", "ok line\nfan-out exhausted: no more launches\nall fine\n");
  s.w.tails.set("/runs/bbb/output-0.log", "ERROR: ENOSPC on the build cache\nBLOCKED waiting for the token\n");
  await afk(s.f);
  s.tick(45);
  const [text] = reminders(s.f);
  assert.match(text, /Failure words in the newest subagent outputs:\n- aaa\/output-0\.log: fan-out exhausted: no more launches\n- bbb\/output-0\.log: BLOCKED waiting for the token\n- bbb\/output-0\.log: ERROR: ENOSPC on the build cache$/);
  assert.doesNotMatch(text, /ok line|all fine/);
});

test("watchdog: ten short replies to subagent notices in a row bring the reminder forward, once", async () => {
  const s = setup();
  await afk(s.f);
  const notice = { role: "custom", content: "Subagent needs attention: worker\nRun: abc\nSignal: a tool has been open" };
  const reply = (text: string) => ({ role: "assistant", content: [{ type: "text", text }] });
  const said = (text: string) => {
    s.f.handlers.message_end({ message: notice }, s.f.ctx);
    s.f.handlers.message_end({ message: reply(text) }, s.f.ctx);
  };
  for (let i = 0; i < 9; i++) said("expected");
  assert.deepEqual(reminders(s.f), [], "nine is not a flood");
  // A substantive reply breaks the row.
  said("I checked the queue: it is full, so I am restarting the build worker and will report the log line.");
  for (let i = 0; i < 9; i++) said("expected");
  assert.deepEqual(reminders(s.f), []);
  said("expected");
  const got = reminders(s.f);
  assert.equal(got.length, 1, "the tenth in a row, at once, without a timer tick");
  assert.match(got[0], /Notices answered with a short reply in a row: 10\./);
  for (let i = 0; i < 10; i++) said("expected");
  assert.equal(reminders(s.f).length, 1, "spaced by the stall minutes");
});

test("watchdog: a reply with a tool call does not count as an answer to the notice", async () => {
  const s = setup();
  await afk(s.f);
  const notice = { role: "custom", content: "Subagent needs attention: worker" };
  for (let i = 0; i < 10; i++) {
    s.f.handlers.message_end({ message: notice }, s.f.ctx);
    s.f.handlers.message_end({ message: { role: "assistant", content: [{ type: "toolCall", id: "t", name: "subagent", arguments: {} }] } }, s.f.ctx);
    s.f.handlers.message_end({ message: { role: "assistant", content: [{ type: "text", text: "checking" }] } }, s.f.ctx);
  }
  assert.equal(reminders(s.f).length, 1, "ten short text replies, each after its tool call");
});

test("watchdog: no timer and no reads while away mode is off; the timer stops when it ends", async () => {
  const s = setup();
  assert.equal(s.sched.timers.length, 0, "no timer before afk");
  s.f.handlers.message_end({ message: { role: "custom", content: "Subagent needs attention: x" } }, s.f.ctx);
  assert.equal(s.w.reads, 0);
  await afk(s.f);
  assert.equal(s.sched.live().length, 1);
  assert.equal(s.sched.live()[0].everyMs, 5 * MIN);
  const reads = s.w.reads;
  await s.f.commands.afk.handler("off", s.f.ctx);
  assert.equal(s.sched.live().length, 0, "cleared when away mode ends");
  s.sched.timers[0].run();
  s.f.handlers.message_end({ message: { role: "custom", content: "Subagent needs attention: x" } }, s.f.ctx);
  assert.equal(s.w.reads, reads, "no reads once away mode is off");
  await afk(s.f);
  assert.equal(s.sched.live().length, 1, "a new away period starts one timer");
  s.f.handlers.session_shutdown?.({}, s.f.ctx);
  assert.equal(s.sched.live().length, 0, "cleared on shutdown");
});

test("watchdog: no reminder while the usage limit holds the run; the clock restarts when it ends", async () => {
  const s = setup();
  await afk(s.f);
  s.f.listeners["spidair:usage-wait"]({ waiting: true });
  s.tick(180);
  assert.deepEqual(reminders(s.f), [], "held while the usage limit resets");
  s.f.listeners["spidair:usage-wait"]({ waiting: false });
  s.tick(40);
  assert.deepEqual(reminders(s.f), [], "not 45 min since the wait ended");
  s.tick(5);
  assert.equal(reminders(s.f).length, 1);
});

test("watchdog: no reminder when the open list is empty (all done or blocked)", async () => {
  const s = setup([todoResult(todo([1, "build", "done"], [2, "push", "blocked"]))]);
  await afk(s.f);
  s.tick(180);
  assert.deepEqual(reminders(s.f), []);
});

test("watchdog logic: a stall is due only when planned work is open and the last reminder is a stall apart", () => {
  const wd = newWatchdog();
  observe(wd, { "todo list": "x", "commits in /repo": "a" }, 0);
  assert.equal(stallDue(wd, 44 * MIN, { stallMs: 45 * MIN, open: true }), false);
  assert.equal(stallDue(wd, 45 * MIN, { stallMs: 45 * MIN, open: false }), false, "nothing open");
  assert.equal(stallDue(wd, 45 * MIN, { stallMs: 45 * MIN, open: true }), true);
  assert.equal(observe(wd, { "todo list": "x", "commits in /repo": "b" }, 50 * MIN).join(","), "commits in /repo");
  assert.equal(stallDue(wd, 50 * MIN, { stallMs: 45 * MIN, open: true }), false, "progress restarted the clock");
});

test("watchdog logic: a reply that is an acknowledgement counts; a tool-call turn does not close the notice", () => {
  const wd = newWatchdog();
  noteMessage(wd, "custom", "Subagent needs attention: worker", false);
  noteMessage(wd, "assistant", "", true);
  assert.equal(wd.shortReplies, 0);
  assert.equal(wd.noticeOpen, true);
  noteMessage(wd, "assistant", " expected ", false);
  assert.equal(wd.shortReplies, 1);
  assert.equal(wd.noticeOpen, false);
  noteMessage(wd, "assistant", "no notice open, not counted", false);
  assert.equal(wd.shortReplies, 1);
});

test("watchdog logic: failure lines are the newest matches, at most three", () => {
  const lines = failureLines([
    { name: "a/output-0.log", text: "blocked 1\nblocked 2\n" },
    { name: "b/output-0.log", text: "timed out\nERROR x\nrefusing jobs\n" },
  ]);
  assert.deepEqual(lines, ["a/output-0.log: blocked 2", "a/output-0.log: blocked 1", "b/output-0.log: refusing jobs"]);
});

test("watch IO: the walk stops at its depth limit and filters names; the tail drops a cut first line; heads come from git", () => {
  const root = mkdtempSync(join(tmpdir(), "away-watch-"));
  try {
    const io = realWatchIO();
    mkdirSync(join(root, "run1"), { recursive: true });
    writeFileSync(join(root, "run1", "status.json"), "{}");
    writeFileSync(join(root, "run1", "notes.txt"), "x");
    const inside = join(root, ...Array(WALK_MAX_DEPTH).fill("d"));
    mkdirSync(inside, { recursive: true });
    writeFileSync(join(inside, "output-1.log"), "in");
    const beyond = join(inside, "e");
    mkdirSync(beyond, { recursive: true });
    writeFileSync(join(beyond, "output-2.log"), "out");
    const keep = (n: string) => n === "status.json" || /^output-\d+\.log$/.test(n);
    assert.deepEqual(io.files(root, keep).map((f) => f.name).sort(), ["output-1.log", "status.json"]);
    assert.deepEqual(io.files(join(root, "missing")), []);

    const log = join(root, "log.txt");
    writeFileSync(log, "aaaa\nbbbb\ncccc\n");
    assert.equal(io.tail(log, 8), "cccc\n");
    assert.equal(io.tail(log, 1000), "aaaa\nbbbb\ncccc\n");

    const repo = join(root, "repo");
    mkdirSync(repo);
    execFileSync("git", ["init", "-q", repo]);
    assert.equal(io.gitHeads(repo), "", "no branch yet");
    execFileSync("git", ["-C", repo, "-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "one"]);
    const first = io.gitHeads(repo);
    assert.match(first ?? "", /^[0-9a-f]{40}$/);
    execFileSync("git", ["-C", repo, "-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "two"]);
    assert.notEqual(io.gitHeads(repo), first, "a commit moves the head");
    assert.equal(io.gitHeads(join(root, "no-such-dir")), undefined);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
