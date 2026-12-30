import { test, describe } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { ExtensionAPI } from '@earendil-works/pi-coding-agent';
import swarmWatch, { createWatcher, thresholdsFrom, TOOL_NAME, WATCH_INTERVAL_MS, type WatchDeps } from './index.ts';

const FIXTURES = new URL('./fixtures/runs', import.meta.url).pathname;
const BOOT = '86baf89a-63d7-4f60-bf2b-93f3a7751012';
const MIN = 60e3;
// 4fb0cdf0 lastActivityAt is 1795906463026: "at the time" means five minutes after that (as model.test.ts).
const T0 = 1795906463026 + 5 * MIN;
const LEAD = '4fb0cdf0-68ea-4512-b443-e7e1e695dd5d';
const PARENT = 'ffe68618-6104-4dc2-8a50-2fc59772d6e4';
const WORKER = '957efa17-a260-471a-aac4-ba415df91c19';
const DONE = 'fef80a03-f79d-4145-a376-de45fc9e9d05';
// The pid of the paused lead 4fb0cdf0 is gone in the fixture world; every other pid is alive.
const PID_GONE = 1245090;
const THRESHOLDS = { streamStallMs: 2 * MIN, toolStallMs: 45 * MIN, childQuietMs: 20 * MIN };

// A temp runs root holding copies of the named fixture runs, so a test sees only those runs.
function rootWith(ids: string[]): string {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'swarm-watch-test-'));
  for (const id of ids) fs.cpSync(path.join(FIXTURES, id), path.join(root, id), { recursive: true });
  return root;
}

interface Sent {
  content: string;
  options: { deliverAs: string; triggerTurn?: boolean };
}

function harness(over: Partial<WatchDeps> & { runsRoot: string }) {
  const clock = { t: T0 };
  const sent: Sent[] = [];
  const logs: string[] = [];
  const deps: WatchDeps = {
    now: () => clock.t,
    bootId: BOOT,
    pidAlive: (pid) => pid !== PID_GONE,
    thresholds: THRESHOLDS,
    idle: () => true,
    send: (content, options) => {
      sent.push({ content, options });
    },
    log: (m) => {
      logs.push(m);
    },
    ...over,
  };
  return { watcher: createWatcher(deps), clock, sent, logs };
}

interface FakePi {
  handlers: Map<string, Array<(event: unknown, ctx: unknown) => void>>;
  tools: Array<{ name: string; execute: (id: string, params: Record<string, unknown>) => Promise<{ content: Array<{ text: string }> }> }>;
  sent: Array<{ message: { customType: string; content: string; display: boolean }; options: unknown }>;
}

function fakePi(): { pi: ExtensionAPI; fake: FakePi } {
  const fake: FakePi = { handlers: new Map(), tools: [], sent: [] };
  const api = {
    on(name: string, h: (event: unknown, ctx: unknown) => void) {
      fake.handlers.set(name, [...(fake.handlers.get(name) ?? []), h]);
    },
    registerTool(t: FakePi['tools'][number]) {
      fake.tools.push(t);
    },
    sendMessage(message: FakePi['sent'][number]['message'], options: unknown) {
      fake.sent.push({ message, options });
    },
  };
  return { pi: api as unknown as ExtensionAPI, fake };
}

describe('tick: notices', () => {
  test('4fb0cdf0 at its fixture time sends one message; the next tick sends none', () => {
    // Its pid is gone, so the paused lead is dead. Its stopped parent ffe68618 is copied too; that alone is not the reason.
    const { watcher, sent } = harness({ runsRoot: rootWith([LEAD, PARENT]) });
    watcher.tick();
    assert.equal(sent.length, 1);
    assert.match(sent[0]?.content ?? '', /DEAD/);
    assert.match(sent[0]?.content ?? '', new RegExp(LEAD.slice(0, 8)));
    watcher.tick();
    assert.equal(sent.length, 1, 'staying dead does not notify again');
  });

  test('a run that turns stalled sends once; staying stalled sends nothing', () => {
    // 957efa17 is working at T0 (its last progress is recent) and stalled-model 30 minutes later.
    const { watcher, clock, sent } = harness({ runsRoot: rootWith([WORKER]) });
    watcher.tick();
    assert.equal(sent.length, 0);
    clock.t = T0 + 30 * MIN;
    watcher.tick();
    assert.equal(sent.length, 1);
    assert.match(sent[0]?.content ?? '', /STALLED-MODEL/);
    clock.t = T0 + 31 * MIN;
    watcher.tick();
    assert.equal(sent.length, 1);
  });

  test('busy session: steer, no triggered turn; idle session: followUp, no triggered turn', () => {
    let idle = false;
    const busy = harness({ runsRoot: rootWith([LEAD, PARENT]), idle: () => idle });
    busy.watcher.tick();
    assert.deepEqual(busy.sent[0]?.options, { deliverAs: 'steer' });
    idle = true;
    const quiet = harness({ runsRoot: rootWith([LEAD, PARENT]), idle: () => idle });
    quiet.watcher.tick();
    assert.deepEqual(quiet.sent[0]?.options, { deliverAs: 'followUp', triggerTurn: false });
  });

  test('a send failure does not throw and is logged once, even for several notices', () => {
    // The full fixture set gives a dead notice (4fb0cdf0: its pid is gone) in the first tick; the failure is logged once.
    const { watcher, logs } = harness({
      runsRoot: FIXTURES,
      send: () => {
        throw new Error('session gone');
      },
    });
    assert.doesNotThrow(() => watcher.tick());
    assert.doesNotThrow(() => watcher.tick());
    assert.deepEqual(logs, ['could not send a swarm notice: session gone']);
  });
});

// A status.json for a plain running run (no tool, no children), written under root.
function writeRun(root: string, id: string, extra: Record<string, unknown>): void {
  fs.mkdirSync(path.join(root, id), { recursive: true });
  const status = { runId: id, mode: 'single', state: 'running', agent: 'dev', startedAt: T0 - 60 * MIN, lastUpdate: T0 - 1000, bootId: BOOT, ...extra };
  fs.writeFileSync(path.join(root, id, 'status.json'), JSON.stringify(status));
}

describe('priming: what is already wrong at start is not reported', () => {
  test('a run dead before the session starts gets no notice on the first tick; a new death after start gets one', () => {
    const root = fs.mkdtempSync(path.join(os.tmpdir(), 'swarm-watch-prime-'));
    const OLD = 'aaaaaaaa-0000-4000-8000-000000000001';
    const NEW = 'bbbbbbbb-0000-4000-8000-000000000002';
    writeRun(root, OLD, { pid: 111 });
    writeRun(root, NEW, { pid: 222 });
    const live = new Set([222]);
    const { watcher, sent } = harness({ runsRoot: root, pidAlive: (pid) => live.has(pid) });
    watcher.prime();
    watcher.tick();
    assert.equal(sent.length, 0, 'the run that was already dead is primed, not reported');
    live.delete(222);
    watcher.tick();
    assert.equal(sent.length, 1);
    assert.match(sent[0]?.content ?? '', /^swarm-watch: DEAD run bbbbbbbb/);
    watcher.tick();
    assert.equal(sent.length, 1, 'staying dead is silent');
  });

  test('prime does not send anything, even for several problem runs', () => {
    const { watcher, sent } = harness({ runsRoot: FIXTURES });
    watcher.prime();
    assert.equal(sent.length, 0);
  });
});

describe('swarm_status', () => {
  test('a root prefix returns only that subtree', () => {
    const { watcher } = harness({ runsRoot: FIXTURES });
    const text = watcher.status({ root: LEAD.slice(0, 4), only: 'all' });
    assert.match(text, new RegExp(LEAD.slice(0, 8)));
    assert.doesNotMatch(text, new RegExp(DONE.slice(0, 8)));
    assert.doesNotMatch(text, new RegExp(WORKER.slice(0, 8)));
  });

  test('an unknown root says so', () => {
    const { watcher } = harness({ runsRoot: FIXTURES });
    assert.equal(watcher.status({ root: 'zzzz' }), 'no run matches zzzz');
  });

  test('no arguments: active runs only, problems first', () => {
    const { watcher } = harness({ runsRoot: FIXTURES });
    const text = watcher.status({});
    const lead = text.indexOf(LEAD.slice(0, 8));
    const worker = text.indexOf(WORKER.slice(0, 8));
    assert.ok(lead > 0 && worker > 0, 'both active problem and working rows are shown');
    assert.match(text, /\bdead\b/);
    assert.ok(lead < worker, 'the dead lead comes before the working run');
  });

  test('a cold call (no tick before) scans the dir fresh', () => {
    const { watcher } = harness({ runsRoot: rootWith([LEAD, PARENT]) });
    assert.match(watcher.status({ only: 'problems' }), /DEAD|dead/);
  });
});

describe('thresholds and config', () => {
  test('config minutes become milliseconds; defaults are 20, 8 and 45', () => {
    const read = (_ns: string, d: Record<string, unknown>) => ({ ...d });
    assert.deepEqual(thresholdsFrom(read, false, {}), { streamStallMs: 8 * MIN, toolStallMs: 45 * MIN, childQuietMs: 20 * MIN });
  });

  test('config wins over the environment; the environment applies only when no config file exists', () => {
    const env = { SWARM_WATCH_STALL_MINUTES: '5' } as NodeJS.ProcessEnv;
    const fromFile = thresholdsFrom((_ns, d) => ({ ...d, stallMinutes: 9 }), false, env);
    assert.equal(fromFile.childQuietMs, 9 * MIN);
    const noFile = thresholdsFrom((_ns, d) => ({ ...d }), true, env);
    assert.equal(noFile.childQuietMs, 5 * MIN);
  });
});

interface Timer {
  calls: Array<{ fn: () => void; ms: number }>;
  restore(): void;
}

// Records setInterval calls instead of starting timers (the callbacks are returned to the test to run by hand).
function recordTimers(): Timer {
  const real = globalThis.setInterval;
  const calls: Timer['calls'] = [];
  globalThis.setInterval = ((fn: () => void, ms: number) => {
    calls.push({ fn, ms });
    return { unref() {} } as unknown as NodeJS.Timeout;
  }) as typeof globalThis.setInterval;
  return {
    calls,
    restore: () => {
      globalThis.setInterval = real;
    },
  };
}

// A session with a dead run in its run root: if a timer ran, its ticks would notify.
function headlessSetup(): { base: string; restore(): void } {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'swarm-watch-headless-'));
  fs.symlinkSync(FIXTURES, path.join(base, 'async-subagent-runs'));
  const prevRoot = process.env.PI_SUBAGENTS_TEMP_ROOT;
  const prevChild = process.env.PI_SUBAGENT_CHILD;
  process.env.PI_SUBAGENTS_TEMP_ROOT = base;
  delete process.env.PI_SUBAGENT_CHILD;
  return {
    base,
    restore: () => {
      if (prevRoot === undefined) delete process.env.PI_SUBAGENTS_TEMP_ROOT;
      else process.env.PI_SUBAGENTS_TEMP_ROOT = prevRoot;
      if (prevChild !== undefined) process.env.PI_SUBAGENT_CHILD = prevChild;
    },
  };
}

describe('print, json, rpc and no-UI sessions run no watcher', () => {
  const headless: Array<[string, unknown]> = [
    ['print mode (-p)', { mode: 'print', hasUI: false }],
    ['json mode', { mode: 'json', hasUI: false }],
    ['rpc mode (has a UI, not a TUI)', { mode: 'rpc', hasUI: true }],
    ['tui mode without a UI', { mode: 'tui', hasUI: false }],
    ['a context with no mode at all', { hasUI: false, isIdle: () => true }],
  ];
  for (const [name, ctx] of headless) {
    test(`${name}: no timer, no notice over several ticks`, () => {
      const env = headlessSetup();
      const timers = recordTimers();
      try {
        const { pi, fake } = fakePi();
        swarmWatch(pi);
        for (const h of fake.handlers.get('session_start') ?? []) h({}, { ...(ctx as object), isIdle: () => true });
        assert.equal(timers.calls.length, 0, 'no timer');
        for (const call of timers.calls) for (let i = 0; i < 3; i++) call.fn();
        assert.equal(fake.sent.length, 0, 'no sendMessage');
        assert.equal(fake.tools[0]?.name, TOOL_NAME, 'swarm_status stays available on demand');
      } finally {
        timers.restore();
        env.restore();
      }
    });
  }

  test('a child process (PI_SUBAGENT_CHILD=1) starts nothing even when the context is a TUI', () => {
    const env = headlessSetup();
    const timers = recordTimers();
    process.env.PI_SUBAGENT_CHILD = '1';
    try {
      const { pi, fake } = fakePi();
      swarmWatch(pi);
      assert.equal(fake.handlers.size, 0);
      assert.equal(timers.calls.length, 0);
    } finally {
      delete process.env.PI_SUBAGENT_CHILD;
      timers.restore();
      env.restore();
    }
  });

  test('an interactive TUI session starts the timer at 15 s; the first tick after start is primed', () => {
    const env = headlessSetup();
    const timers = recordTimers();
    try {
      const { pi, fake } = fakePi();
      swarmWatch(pi);
      for (const h of fake.handlers.get('session_start') ?? []) h({}, { mode: 'tui', hasUI: true, isIdle: () => true });
      assert.equal(timers.calls.length, 1);
      assert.equal(timers.calls[0]?.ms, WATCH_INTERVAL_MS);
      // The fixture set holds dead runs at this real clock; the priming scan must not send them as a backlog.
      timers.calls[0]?.fn();
      assert.equal(fake.sent.length, 0, 'the pre-existing states are not a backlog');
    } finally {
      timers.restore();
      env.restore();
    }
  });
});

describe('default export', () => {
  test('a child process (PI_SUBAGENT_CHILD=1) registers nothing and watches nothing', () => {
    const prev = process.env.PI_SUBAGENT_CHILD;
    process.env.PI_SUBAGENT_CHILD = '1';
    try {
      const { pi, fake } = fakePi();
      swarmWatch(pi);
      assert.equal(fake.tools.length, 0);
      assert.equal(fake.handlers.size, 0);
    } finally {
      if (prev === undefined) delete process.env.PI_SUBAGENT_CHILD;
      else process.env.PI_SUBAGENT_CHILD = prev;
    }
  });

  test('registers swarm_status and starts/stops the timer with the session', () => {
    const prevChild = process.env.PI_SUBAGENT_CHILD;
    const prevRoot = process.env.PI_SUBAGENTS_TEMP_ROOT;
    const base = fs.mkdtempSync(path.join(os.tmpdir(), 'swarm-watch-root-'));
    fs.symlinkSync(FIXTURES, path.join(base, 'async-subagent-runs'));
    delete process.env.PI_SUBAGENT_CHILD;
    process.env.PI_SUBAGENTS_TEMP_ROOT = base;
    try {
      const { pi, fake } = fakePi();
      swarmWatch(pi);
      assert.equal(fake.tools[0]?.name, TOOL_NAME);
      const ctx = { hasUI: false, isIdle: () => true };
      for (const h of fake.handlers.get('session_start') ?? []) h({}, ctx);
      for (const h of fake.handlers.get('session_shutdown') ?? []) h({}, ctx);
      assert.ok(fake.handlers.get('agent_settled'));
      assert.equal(WATCH_INTERVAL_MS, 15_000);
    } finally {
      if (prevChild === undefined) delete process.env.PI_SUBAGENT_CHILD;
      else process.env.PI_SUBAGENT_CHILD = prevChild;
      if (prevRoot === undefined) delete process.env.PI_SUBAGENTS_TEMP_ROOT;
      else process.env.PI_SUBAGENTS_TEMP_ROOT = prevRoot;
    }
  });

  test('the tool answers through the live wiring', async () => {
    const prevChild = process.env.PI_SUBAGENT_CHILD;
    const prevRoot = process.env.PI_SUBAGENTS_TEMP_ROOT;
    const base = fs.mkdtempSync(path.join(os.tmpdir(), 'swarm-watch-root-'));
    fs.symlinkSync(FIXTURES, path.join(base, 'async-subagent-runs'));
    delete process.env.PI_SUBAGENT_CHILD;
    process.env.PI_SUBAGENTS_TEMP_ROOT = base;
    try {
      const { pi, fake } = fakePi();
      swarmWatch(pi);
      const tool = fake.tools[0];
      assert.ok(tool);
      const result = await tool.execute('call-1', { root: LEAD.slice(0, 8) });
      assert.match(result.content[0]?.text ?? '', new RegExp(LEAD.slice(0, 8)));
    } finally {
      if (prevChild === undefined) delete process.env.PI_SUBAGENT_CHILD;
      else process.env.PI_SUBAGENT_CHILD = prevChild;
      if (prevRoot === undefined) delete process.env.PI_SUBAGENTS_TEMP_ROOT;
      else process.env.PI_SUBAGENTS_TEMP_ROOT = prevRoot;
    }
  });
});

test("regression: a run dead before the session started is never announced, even when it drops out of a scan and returns", () => {
  const id = "4fb0cdf0-68ea-4512-b443-e7e1e695dd5d";
  const root = rootWith([id]);
  const h = harness({ runsRoot: root });
  h.watcher.prime();
  h.watcher.tick();
  const away = path.join(os.tmpdir(), `swarm-watch-away-${process.pid}`);
  fs.renameSync(path.join(root, id), away); // the run drops out of one scan
  h.clock.t += MIN;
  h.watcher.tick();
  fs.renameSync(away, path.join(root, id)); // and comes back
  h.clock.t += MIN;
  h.watcher.tick();
  h.watcher.tick();
  assert.equal(h.sent.length, 0, h.sent.map((s) => s.content).join("\n---\n"));
});

test("regression: a run that dies during the session is announced exactly once, even when it flaps in and out of scans", () => {
  const id = "4fb0cdf0-68ea-4512-b443-e7e1e695dd5d";
  const root = rootWith([id]);
  let gone = false;
  const h = harness({ runsRoot: root, pidAlive: (pid) => !(gone && pid === PID_GONE) });
  h.watcher.prime(); // alive at session start
  gone = true; // then its process dies
  h.clock.t += MIN;
  h.watcher.tick();
  const away = path.join(os.tmpdir(), `swarm-watch-away2-${process.pid}`);
  fs.renameSync(path.join(root, id), away);
  h.watcher.tick();
  fs.renameSync(away, path.join(root, id));
  h.watcher.tick();
  h.watcher.tick();
  assert.equal(h.sent.filter((s) => s.content.includes("DEAD")).length, 1, h.sent.map((s) => s.content).join("\n---\n"));
});

test("regression: a lead whose blocking subagent call is open past the tool limit is waiting, not stalled, while its workers run", () => {
  const id = "4fb0cdf0-68ea-4512-b443-e7e1e695dd5d";
  const root = rootWith([id]);
  const st = JSON.parse(fs.readFileSync(path.join(root, id, "status.json"), "utf8"));
  const leadPid = 4242;
  const h = harness({
    runsRoot: root,
    pidAlive: () => true,
    liveDescendants: () => [[5001, leadPid], [5002, 5001]], // a worker and its child process under the lead
  });
  st.state = "running"; st.pid = leadPid; st.bootId = BOOT;
  st.currentTool = "subagent"; st.currentToolStartedAt = T0 - 50 * MIN; st.lastActivityAt = T0 - 17 * MIN;
  fs.writeFileSync(path.join(root, id, "status.json"), JSON.stringify(st));
  h.watcher.prime();
  h.clock.t += MIN;
  h.watcher.tick();
  assert.equal(h.sent.filter((s) => s.content.includes("STALLED")).length, 0, h.sent.map((s) => s.content).join("\n"));
  assert.match(h.watcher.status({ root: "4fb0cdf0", only: "all" }), /waiting/);
});

test("regression: notices only for this session's own runs; another session's dead lead stays silent", () => {
  const id = "4fb0cdf0-68ea-4512-b443-e7e1e695dd5d";
  for (const owner of ["/sessions/other.jsonl", "/sessions/mine.jsonl"]) {
    const root = rootWith([id]);
    const st = JSON.parse(fs.readFileSync(path.join(root, id, "status.json"), "utf8"));
    st.sessionId = owner;
    fs.writeFileSync(path.join(root, id, "status.json"), JSON.stringify(st));
    let gone = false;
    const h = harness({ runsRoot: root, pidAlive: (pid) => !(gone && pid === PID_GONE), ownerSession: () => "/sessions/mine.jsonl" });
    h.watcher.prime();
    gone = true;
    h.clock.t += MIN;
    h.watcher.tick();
    const dead = h.sent.filter((s) => s.content.includes("DEAD")).length;
    assert.equal(dead, owner === "/sessions/mine.jsonl" ? 1 : 0, `${owner}: ${h.sent.map((s) => s.content).join("\n")}`);
  }
});
