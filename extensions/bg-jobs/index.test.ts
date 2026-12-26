import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { barText, completionText, JobManager, parseJobCommand, pollGuard, stateOf } from "./jobs.ts";
import { createBgJobs, HEADLESS_STOP, JOB_MESSAGE } from "./index.ts";

function fakePi() {
  const tools: Record<string, { execute: Function }> = {};
  const handlers: Record<string, Function> = {};
  const sent: Array<{ message: { customType: string; content: string; details: { state: string } }; options: Record<string, unknown> }> = [];
  const widgets = new Map<string, unknown>();
  const inputs = new Set<(data: string) => { consume?: boolean } | undefined>();
  const ctx = {
    cwd: process.cwd(),
    hasUI: true,
    isIdle: () => true,
    sessionManager: { getSessionId: () => "t", getSessionFile: () => undefined, getSessionDir: () => undefined },
    model: undefined,
    ui: {
      setWidget: (k: string, f: unknown) => (f === undefined ? widgets.delete(k) : widgets.set(k, f)),
      notify() {},
      onTerminalInput: (h: (data: string) => { consume?: boolean } | undefined) => (inputs.add(h), () => inputs.delete(h)),
    },
  };
  const pi = {
    on: (n: string, h: Function) => (handlers[n] = h),
    registerTool: (t: { name: string; execute: Function }) => (tools[t.name] = t),
    registerCommand() {},
    registerMessageRenderer() {},
    sendMessage: (message: never, options: never) => sent.push({ message, options }),
  };
  // Feeds raw terminal input to the extension listeners, as the TUI does before the editor sees it.
  const press = (data: string) => [...inputs].map((h) => h(data));
  return { pi, tools, handlers, sent, widgets, ctx, inputs, press };
}

const node = (js: string) => `node -e "${js}"`;

test("job bookkeeping: states, bar text and completion text", async () => {
  let t = 0;
  const m = new JobManager(() => t);
  let finish!: (r: { text: string; isError: boolean }) => void;
  const job = m.start("npm test --silent", new AbortController(), new Promise((r) => (finish = r)));
  t = 72_000;
  assert.equal(barText(m.running(), t), "1 command running in the background · #1 npm test --silent 1m12s");
  finish({ text: "ok\nall good", isError: false });
  await job.done;
  assert.equal(job.state, "done");
  assert.match(completionText(job), /^Background job #1 finished after 1m12s: npm test --silent\nok\nall good/);
  assert.equal(stateOf({ text: "x\nCommand timed out after 5 seconds", isError: true }, false), "timeout");
  assert.equal(stateOf({ text: "Command aborted", isError: true }, true), "cancelled");
});

test("a quick command returns in the foreground, as plain bash", async () => {
  const f = fakePi();
  createBgJobs(f.pi as never, { thresholdSec: 5 });
  f.handlers.session_start({}, f.ctx);
  const r = await f.tools.bash.execute("1", { command: node("console.log(42)") }, undefined, undefined, f.ctx);
  assert.match(r.content[0].text, /42/);
  assert.equal(f.sent.length, 0);
});

test("a slow command is backgrounded, the bar shows it, and the result is sent as a message", { timeout: 30_000 }, async () => {
  const f = fakePi();
  const { jobs } = createBgJobs(f.pi as never, { thresholdSec: 1 })!;
  f.handlers.session_start({}, f.ctx);
  const t0 = Date.now();
  const r = await f.tools.bash.execute("1", { command: node("setTimeout(()=>console.log('slow done'),3000)") }, undefined, undefined, f.ctx);
  assert.ok(Date.now() - t0 < 2500, "returned before the command ended");
  assert.match(r.content[0].text, /Moved to background as job #1/);
  assert.match(r.content[0].text, /spidair-job cancel 1/);
  assert.ok(f.widgets.has("spidair-jobs"), "bar shown");
  await jobs.get(1)!.done;
  await new Promise((res) => setTimeout(res, 50));
  assert.equal(f.sent.length, 1);
  assert.equal(f.sent[0].message.customType, JOB_MESSAGE);
  assert.match(f.sent[0].message.content, /finished after \ds: .*\nslow done/);
  assert.deepEqual(f.sent[0].options, { triggerTurn: true });
  assert.ok(!f.widgets.has("spidair-jobs"), "bar gone once nothing runs");
});

test("background: true returns at once; spidair-job cancel stops it; status and list answer without a shell", { timeout: 30_000 }, async () => {
  const f = fakePi();
  const logDir = mkdtempSync(join(tmpdir(), "bgjobs-"));
  const { jobs } = createBgJobs(f.pi as never, { thresholdSec: 30, logDir })!;
  f.handlers.session_start({}, f.ctx);
  const r = await f.tools.bash.execute("1", { command: node("console.log('first line');setTimeout(()=>{},20000)"), background: true }, undefined, undefined, f.ctx);
  assert.match(r.content[0].text, /Moved to background as job #1 after 0s/);
  assert.match(r.content[0].text, new RegExp(`Output so far: ${join(logDir, "1.log").replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}`));
  assert.ok(existsSync(join(logDir, "1.log")));
  const l = await f.tools.bash.execute("2", { command: "spidair-job list" }, undefined, undefined, f.ctx);
  assert.match(l.content[0].text, /^#1 running/);
  const st = await f.tools.bash.execute("3", { command: "spidair-job status 1" }, undefined, undefined, f.ctx);
  assert.match(st.content[0].text, /#1 running[\s\S]*arrives as a message by itself/);
  const c = await f.tools.bash.execute("4", { command: "spidair-job cancel #1" }, undefined, undefined, f.ctx);
  assert.match(c.content[0].text, /Cancelling job #1/);
  await jobs.get(1)!.done;
  assert.equal(jobs.get(1)!.state, "cancelled");
  await f.tools.bash.execute("5", { command: node("process.exit(3)"), background: true }, undefined, undefined, f.ctx);
  await jobs.get(2)!.done;
  assert.equal(jobs.get(2)!.state, "failed");
  assert.match(readFileSync(join(logDir, "2.log"), "utf8"), /exited with code 3/);
  assert.match((await f.tools.bash.execute("6", { command: "spidair-job status 9" }, undefined, undefined, f.ctx)).content[0].text, /No job #9/);
});

test("there is no job tool any more", () => {
  const f = fakePi();
  createBgJobs(f.pi as never, { thresholdSec: 30 });
  assert.equal(f.tools.job, undefined);
  assert.ok(f.tools.bash);
});

test("parseJobCommand and pollGuard: sleeping for a job is refused, one peek is allowed, other commands run", () => {
  assert.deepEqual(parseJobCommand("spidair-job cancel 3"), { verb: "cancel", id: 3 });
  assert.deepEqual(parseJobCommand(" spidair-job list "), { verb: "list", id: undefined });
  assert.equal(parseJobCommand("spidair-job cancel 3; rm -rf x"), undefined, "never part of a larger command");
  const m = new JobManager();
  const j = m.start("npm test", new AbortController(), new Promise(() => {}));
  j.logPath = "/tmp/spidair-jobs/1/1.log";
  const running = m.running();
  assert.match(pollGuard("sleep 30", running) ?? "", /Not run: job #1 is still running/);
  assert.match(pollGuard("sleep 10 && tail -n 20 /tmp/spidair-jobs/1/1.log", running) ?? "", /Not run/);
  assert.match(pollGuard("sleep 5; ps aux", running) ?? "", /Not run/);
  assert.equal(pollGuard("tail -n 20 /tmp/spidair-jobs/1/1.log", running), undefined, "one look at the log is fine");
  assert.equal(pollGuard("sleep 2 && curl localhost:8080", running), undefined, "a sleep before real work runs");
  assert.equal(pollGuard("sleep 30", []), undefined, "no job running: plain sleep is the user's business");
});

test("headless: the run does not end while a job runs; its result arrives as the next turn", { timeout: 30_000 }, async () => {
  const f = fakePi();
  f.ctx.hasUI = false;
  const { jobs } = createBgJobs(f.pi as never, { thresholdSec: 30, logDir: mkdtempSync(join(tmpdir(), "bgjobs-")) })!;
  await f.tools.bash.execute("1", { command: node("setTimeout(()=>console.log('tests passed'),800)"), background: true }, undefined, undefined, f.ctx);
  const t0 = Date.now();
  await f.handlers.agent_settled({ type: "agent_settled" }, f.ctx);
  assert.ok(Date.now() - t0 >= 500, "agent_settled held the run open until the job ended");
  assert.equal(jobs.get(1)!.state, "done");
  await new Promise((res) => setTimeout(res, 50));
  assert.equal(f.sent.length, 1);
  assert.match(f.sent[0].message.content, /finished[\s\S]*tests passed/);
});

test("headless: past the wait limit the job is stopped and the message says why", { timeout: 30_000 }, async () => {
  const f = fakePi();
  f.ctx.hasUI = false;
  const { jobs } = createBgJobs(f.pi as never, { thresholdSec: 30, headlessWaitMs: 300, logDir: mkdtempSync(join(tmpdir(), "bgjobs-")) })!;
  await f.tools.bash.execute("1", { command: node("setTimeout(()=>{},20000)"), background: true }, undefined, undefined, f.ctx);
  await f.handlers.agent_settled({ type: "agent_settled" }, f.ctx);
  assert.equal(jobs.get(1)!.state, "cancelled");
  await new Promise((res) => setTimeout(res, 50));
  assert.match(f.sent[0].message.content, new RegExp(`cancelled \\(${HEADLESS_STOP}\\)`));
});

test("interactive: agent_settled never waits for jobs", { timeout: 10_000 }, async () => {
  const f = fakePi();
  createBgJobs(f.pi as never, { thresholdSec: 30, logDir: mkdtempSync(join(tmpdir(), "bgjobs-")) });
  f.handlers.session_start({}, f.ctx);
  await f.tools.bash.execute("1", { command: node("setTimeout(()=>{},3000)"), background: true }, undefined, undefined, f.ctx);
  const t0 = Date.now();
  await f.handlers.agent_settled({ type: "agent_settled" }, f.ctx);
  assert.ok(Date.now() - t0 < 200);
});

test("snapshots replace the kept output instead of piling up", () => {
  const m = new JobManager();
  const j = m.start("x", new AbortController(), new Promise(() => {}));
  m.setOutput(j.id, "a\n");
  m.setOutput(j.id, "a\nb\n");
  assert.equal(j.output, "a\nb\n");
});

test("a busy agent gets the result as a steer message", { timeout: 20_000 }, async () => {
  const f = fakePi();
  f.ctx.isIdle = () => false;
  const { jobs } = createBgJobs(f.pi as never, { thresholdSec: 0 })!;
  f.handlers.session_start({}, f.ctx);
  await f.tools.bash.execute("1", { command: node("console.log(1)") }, undefined, undefined, f.ctx);
  await jobs.get(1)!.done;
  await new Promise((res) => setTimeout(res, 50));
  assert.deepEqual(f.sent[0].options, { triggerTurn: true, deliverAs: "steer" });
});

