import { test, describe } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {
  buildForest,
  liveEnv,
  newScanCache,
  notify,
  scanRuns,
  ACTIVE_RUN_INDEX_DIR,
  TERMINAL_RECHECK_MS,
  type Env,
  flatten,
  type Node,
  type RunInfo,
} from './model.ts';

const FIXTURES = new URL('./fixtures/runs', import.meta.url).pathname;
const BOOT = '86baf89a-63d7-4f60-bf2b-93f3a7751012';
const MIN = 60e3;
// 4fb0cdf0 lastActivityAt is 1795906463026: "at the time" means five minutes after that.
const LEAD_AT_TIME = 1795906463026 + 5 * MIN;
const PAUSED_LEAD = '4fb0cdf0-68ea-4512-b443-e7e1e695dd5d';
const PID_OF_PAUSED_LEAD = 1245090;
// 7bae5b42: a lead whose parent workflow a86bac63 is stopped, pid 87468 alive. Its stored time is lastUpdate.
const ORPHAN_ROOT = new URL('./fixtures/orphan-runs', import.meta.url).pathname;
const QUIET_LEAD = '7bae5b42-3384-42e5-9669-350cf6dea35d';
const QUIET_PARENT = 'a86bac63-c27d-4fe9-bea5-35a4da220ff5';
const PID_OF_QUIET_LEAD = 87468;
const QUIET_STORED_AT = 1795910344788;

function env(over: Partial<Env> = {}): Env {
  return {
    now: LEAD_AT_TIME,
    bootId: BOOT,
    pidAlive: () => true,
    streamStallMs: 2 * MIN,
    toolStallMs: 45 * MIN,
    childQuietMs: 20 * MIN,
    ...over,
  };
}

function info(over: Partial<RunInfo> & { runId: string }): RunInfo {
  return {
    mode: 'single',
    state: 'running',
    kind: 'lead',
    lastChangeMs: LEAD_AT_TIME,
    childIds: [],
    resumeRefused: false,
    ...over,
  };
}

function nodeFor(runs: RunInfo[], id: string, e: Env): Node {
  const found = buildForest(runs, e).flatMap(function walk(n: Node): Node[] {
    return [n, ...n.children.flatMap(walk)];
  });
  const hit = found.find((n) => n.info.runId === id);
  assert.ok(hit, `no node ${id}`);
  return hit;
}

function fixtureRuns() {
  return scanRuns(FIXTURES).runs;
}

function orphanRuns() {
  return scanRuns(ORPHAN_ROOT).runs;
}

// Env at a time, with the given pid probe and the real thresholds (childQuietMs = stallMinutes, default 20).
const at = (now: number, over: Partial<Env> = {}): Env => env({ now, bootId: BOOT, ...over });

describe('scanRuns on the fixture set', () => {
  test('reads the eight copied run dirs, all with status.json', () => {
    const runs = fixtureRuns();
    assert.equal(runs.length, 8);
    assert.deepEqual(
      runs.map((r) => r.runId).sort(),
      fs.readdirSync(FIXTURES).sort(),
    );
  });

  test('links parents: workers to workflow, workflow to owner lead, leads to their workflow', () => {
    const byId = new Map(fixtureRuns().map((r) => [r.runId, r] as const));
    const parentOf = (id: string) => byId.get(id)?.parentId?.slice(0, 8);
    assert.equal(parentOf(PAUSED_LEAD), 'ffe68618');
    assert.equal(parentOf('957efa17-a260-471a-aac4-ba415df91c19'), 'a0bb5ec9');
    assert.equal(parentOf('a0bb5ec9-959c-46c6-b2a0-7bf5aee1f3ab'), 'fef80a03');
    assert.equal(byId.get('fef80a03-f79d-4145-a376-de45fc9e9d05')?.parentId, undefined);
    assert.equal(byId.get('ffe68618-6104-4dc2-8a50-2fc59772d6e4')?.parentId, undefined);
  });

  test('kinds and states come from the real values', () => {
    const byId = new Map(fixtureRuns().map((r) => [r.runId, r] as const));
    assert.equal(byId.get('ffe68618-6104-4dc2-8a50-2fc59772d6e4')?.kind, 'workflow');
    assert.equal(byId.get(PAUSED_LEAD)?.kind, 'lead');
    assert.equal(byId.get('957efa17-a260-471a-aac4-ba415df91c19')?.kind, 'worker');
    assert.equal(byId.get(PAUSED_LEAD)?.state, 'paused');
    assert.equal(byId.get(PAUSED_LEAD)?.parentState, 'stopped');
    assert.equal(byId.get('957efa17-a260-471a-aac4-ba415df91c19')?.branch, 'demo-area-w1');
    assert.equal(byId.get('957efa17-a260-471a-aac4-ba415df91c19')?.worktree, '~/src/dev/demo-area-w1');
  });

  test('the stopped workflow lists its four leads as children, in step order', () => {
    const wf = fixtureRuns().find((r) => r.runId.startsWith('ffe68618'));
    assert.deepEqual(
      wf?.childIds.map((id) => id.slice(0, 8)),
      ['20c473f1', 'cb76b33f', '4fb0cdf0', 'c230bd2f'],
    );
    assert.equal(wf?.resumeRefused, true);
  });

  test('the parent workflow of 7bae5b42 is stopped; the fixture reads the pid, the boot and the parent state', () => {
    const quiet = orphanRuns().find((r) => r.runId === QUIET_LEAD);
    assert.equal(quiet?.parentId, QUIET_PARENT);
    assert.equal(quiet?.parentState, 'stopped');
    assert.equal(quiet?.pid, PID_OF_QUIET_LEAD);
    assert.equal(quiet?.bootId, BOOT);
  });

  test('the lead task comes from the session name when the prompt is redacted', () => {
    const lead = fixtureRuns().find((r) => r.runId === PAUSED_LEAD);
    assert.match(lead?.task ?? '', /^spidair-lead: Read ~\/projects\/demo-repo/);
  });
});

describe('scanRuns on temp dirs', () => {
  let root: string;
  test.beforeEach(() => {
    root = fs.mkdtempSync(path.join(os.tmpdir(), 'swarm-watch-'));
  });
  test.afterEach(() => {
    fs.rmSync(root, { recursive: true, force: true });
  });

  const runDir = (id: string) => {
    fs.mkdirSync(path.join(root, id), { recursive: true });
    return path.join(root, id, 'status.json');
  };
  const status = (state: string, extra: Record<string, unknown> = {}) =>
    JSON.stringify({ runId: 'x', mode: 'single', state, startedAt: 1, lastUpdate: 2, pid: 7, bootId: BOOT, ...extra });

  test('skips dot dirs and plain files', () => {
    fs.mkdirSync(path.join(root, '.active-runs'));
    fs.writeFileSync(path.join(root, 'stray.txt'), 'x');
    fs.writeFileSync(runDir('a1'), status('running'));
    const { runs } = scanRuns(root);
    assert.deepEqual(runs.map((r) => r.runId), ['a1']);
  });

  test('re-uses the cached entry while status.json is unchanged, re-reads it after a change', () => {
    fs.writeFileSync(runDir('a1'), status('running'));
    const cache = newScanCache();
    scanRuns(root, cache);
    const first = cache.entries.get('a1');
    scanRuns(root, cache);
    assert.equal(cache.entries.get('a1'), first);
    fs.writeFileSync(runDir('a1'), status('complete', { endedAt: 3 }));
    const { runs } = scanRuns(root, cache);
    assert.equal(runs[0]?.state, 'complete');
  });

  test('keeps the old entry when status.json is a partial write', () => {
    fs.writeFileSync(runDir('a1'), status('running'));
    const cache = newScanCache();
    scanRuns(root, cache);
    fs.writeFileSync(runDir('a1'), '{"runId": "a1", "state": "runn');
    const { runs } = scanRuns(root, cache);
    assert.equal(runs.length, 1);
    assert.equal(runs[0]?.state, 'running');
  });

  // The rail scans every 1.5 s and the async run folder keeps every run ever made, so a terminal run must not be
  // stat'ed again: only the slow re-check in TERMINAL_RECHECK_MS can see a resumed run.
  test('a terminal run is not re-read until TERMINAL_RECHECK_MS passes, not even after its file changed', () => {
    fs.writeFileSync(runDir('a1'), status('complete', { endedAt: 3 }));
    const cache = newScanCache();
    const at = 1_000_000;
    assert.equal(scanRuns(root, cache, at).runs[0]?.state, 'complete');
    fs.writeFileSync(runDir('a1'), status('running'));
    assert.equal(scanRuns(root, cache, at + TERMINAL_RECHECK_MS - 1).runs[0]?.state, 'complete');
    assert.equal(scanRuns(root, cache, at + TERMINAL_RECHECK_MS).runs[0]?.state, 'running');
  });

  // A resumed run is listed in pi-subagents' active-run index at once, so the rail shows it running on the next tick
  // without stat'ing every finished run to find out.
  test('a terminal run listed in the active-run index is read again at once', () => {
    fs.writeFileSync(runDir('a1'), status('complete', { endedAt: 3 }));
    fs.mkdirSync(path.join(root, ACTIVE_RUN_INDEX_DIR));
    const cache = newScanCache();
    const at = 1_000_000;
    assert.equal(scanRuns(root, cache, at).runs[0]?.state, 'complete');
    fs.writeFileSync(runDir('a1'), status('running'));
    assert.equal(scanRuns(root, cache, at + 1000).runs[0]?.state, 'complete', 'not listed: not looked at');
    fs.writeFileSync(path.join(root, ACTIVE_RUN_INDEX_DIR, 'a1'), '');
    assert.equal(scanRuns(root, cache, at + 2000).runs[0]?.state, 'running', 'listed: read on this scan');
  });

  test('resume-refused.json is looked up once per entry, not on every scan of a terminal run', () => {    fs.writeFileSync(runDir('a1'), status('complete', { endedAt: 3 }));
    fs.writeFileSync(path.join(root, 'a1', 'resume-refused.json'), '{}');
    const cache = newScanCache();
    const at = 1_000_000;
    assert.equal(scanRuns(root, cache, at).runs[0]?.resumeRefused, true);
    fs.rmSync(path.join(root, 'a1', 'resume-refused.json'));
    assert.equal(scanRuns(root, cache, at + 1000).runs[0]?.resumeRefused, true);
    assert.equal(scanRuns(root, cache, at + TERMINAL_RECHECK_MS).runs[0]?.resumeRefused, false);
  });

  test('reads the open tool from the events tail and drops it when the tool ends', () => {
    fs.writeFileSync(runDir('a1'), status('running', { lastActivityAt: 5 }));
    const events = path.join(root, 'a1', 'events.jsonl');
    const start = {
      type: 'tool_execution_start',
      toolCallId: 'c1',
      toolName: 'bash',
      args: { command: 'eb tools/gate.sh fast' },
      observedAt: 1000,
    };
    fs.writeFileSync(events, `${JSON.stringify(start)}\n`);
    const cache = newScanCache();
    assert.deepEqual(scanRuns(root, cache).runs[0]?.currentTool, {
      name: 'bash',
      preview: 'eb tools/gate.sh fast',
      sinceMs: 1000,
    });
    fs.appendFileSync(events, `${JSON.stringify({ type: 'tool_execution_end', toolCallId: 'c1' })}\n`);
    assert.equal(scanRuns(root, cache).runs[0]?.currentTool, undefined);
  });

  test('a bash call carries its timeout in seconds; the tail keeps the last progress and last event times', () => {
    fs.writeFileSync(runDir('a1'), status('running'));
    const lines = [
      { type: 'message_start', observedAt: 100 },
      { type: 'tool_execution_start', toolCallId: 'c1', toolName: 'bash', args: { command: 'make', timeout: 30 }, observedAt: 200 },
      { type: 'subagent.control', ts: 300 },
    ];
    fs.writeFileSync(path.join(root, 'a1', 'events.jsonl'), lines.map((l) => JSON.stringify(l)).join('\n') + '\n');
    const run = scanRuns(root).runs[0];
    assert.equal(run?.currentTool?.timeoutMs, 30_000);
    assert.equal(run?.streamMs, 200);
    assert.equal(run?.streamType, 'tool_execution_start');
    assert.equal(run?.lastEventMs, 300);
  });

  test('a finished run has no current tool', () => {
    fs.writeFileSync(runDir('a1'), status('complete'));
    fs.writeFileSync(path.join(root, 'a1', 'events.jsonl'), `${JSON.stringify({ type: 'tool_execution_start', toolCallId: 'c', toolName: 'bash', args: { command: 'x' } })}\n`);
    assert.equal(scanRuns(root).runs[0]?.currentTool, undefined);
  });

  test('a run whose parent workflow is gone becomes a root', () => {
    fs.writeFileSync(runDir('a1'), status('running', { parentWorkflowRunId: 'nope' }));
    assert.equal(scanRuns(root).runs[0]?.parentId, undefined);
  });
});

describe('DEAD', () => {
  test('dead pid: the process is gone', () => {
    const run = info({ runId: 'a1', pid: 4242, bootId: BOOT });
    const node = nodeFor([run], 'a1', env({ pidAlive: (pid) => pid !== 4242 }));
    assert.equal(node.state, 'dead');
    assert.equal(node.reason, 'pid 4242 is gone');
    assert.equal(node.pidAlive, false);
  });

  test('a stopped parent alone is not death: a paused lead under a stopped workflow with a live pid is idle', () => {
    const node = nodeFor(fixtureRuns(), PAUSED_LEAD, env({ pidAlive: () => true }));
    assert.equal(node.state, 'idle');
    assert.equal(node.reason, undefined);
    assert.equal(node.info.parentState, 'stopped');
  });

  test('boot mismatch: the run belongs to another boot', () => {
    const run = info({ runId: 'a1', bootId: 'old-boot-0000-0000-0000-000000000000', pid: 9 });
    const node = nodeFor([run], 'a1', env({ pidAlive: () => true }));
    assert.equal(node.state, 'dead');
    assert.equal(node.reason, 'run belongs to boot old-boot, current boot is 86baf89a');
  });

  test('a done run is never DEAD, even with a dead pid; a finished run has no pid probe', () => {
    const run = info({ runId: 'a1', state: 'complete', pid: 9, lastChangeMs: 0 });
    const node = nodeFor([run], 'a1', env({ pidAlive: () => false }));
    assert.equal(node.state, 'done');
    assert.equal(node.pidAlive, undefined);
  });
});

describe('DEAD and ORPHANED: the parent workflow state is a reason only with silence', () => {
  // The parent stopped; the run is active; its own change was 'quietMin' minutes before 'now'.
  const stoppedChild = (quietMin: number, over: Partial<RunInfo> = {}) =>
    info({ runId: 'a1', pid: 9, bootId: BOOT, parentId: 'wf', parentState: 'stopped', lastChangeMs: LEAD_AT_TIME - quietMin * MIN, ...over });

  test('(a) 7bae5b42 at its stored time, pid alive, recent activity: not dead, not orphaned; the parent is not the reason', () => {
    const node = nodeFor(orphanRuns(), QUIET_LEAD, at(QUIET_STORED_AT));
    assert.notEqual(node.state, 'dead');
    assert.notEqual(node.state, 'orphaned');
    assert.equal(node.info.parentState, 'stopped');
    assert.doesNotMatch(node.reason ?? '', /parent/);
    assert.equal(node.pidAlive, true);
  });

  test('(a) recent activity keeps the normal state and no notice: a working child of a stopped workflow', () => {
    const run = stoppedChild(0, { streamMs: LEAD_AT_TIME - 30e3, streamType: 'message_end' });
    const forest = buildForest([run], env());
    assert.equal(forest[0]?.state, 'working');
    assert.deepEqual(notify(forest, new Map()).notices, []);
  });

  test('(b) parent stopped and the pid is gone: DEAD, with the pid as the reason', () => {
    const node = nodeFor(orphanRuns(), QUIET_LEAD, at(QUIET_STORED_AT, { pidAlive: (pid) => pid !== PID_OF_QUIET_LEAD }));
    assert.equal(node.state, 'dead');
    assert.equal(node.reason, 'pid 87468 is gone');
  });

  test('(c) parent stopped, pid alive, quiet 25 minutes: ORPHANED with one notice; staying orphaned is silent', () => {
    const at25 = at(QUIET_STORED_AT + 25 * MIN);
    const forest = buildForest(orphanRuns(), at25);
    const node = flatten(forest).find((n) => n.id === QUIET_LEAD);
    assert.equal(node?.state, 'orphaned');
    assert.equal(node?.reason, 'parent workflow a86bac63 stopped and no activity for 25m');
    const first = notify(forest, new Map());
    assert.deepEqual(first.notices.map((n) => [n.key, n.cls]), [[`${QUIET_LEAD}:orphaned`, 'orphaned']]);
    assert.match(first.notices[0]?.text ?? '', /^swarm-watch: ORPHANED lead 7bae5b42 · spidair-lead \(task-2\)\n/);
    assert.match(first.notices[0]?.text ?? '', /parent workflow a86bac63 stopped and no activity for 25m/);
    const later = notify(buildForest(orphanRuns(), at(QUIET_STORED_AT + 40 * MIN)), first.nextMap);
    assert.deepEqual(later.notices, [], 'staying orphaned: no second notice');
  });

  test('(c) orphaned is a state of its own, not dead', () => {
    const node = nodeFor([stoppedChild(25)], 'a1', env());
    assert.equal(node.state, 'orphaned');
    assert.equal(node.info.parentState, 'stopped');
    assert.equal(node.pidAlive, true);
  });

  test('(d) boot mismatch: DEAD, whatever the pid says', () => {
    const node = nodeFor(orphanRuns(), QUIET_LEAD, at(QUIET_STORED_AT, { bootId: 'ffffffff-0000-4000-8000-000000000000' }));
    assert.equal(node.state, 'dead');
    assert.equal(node.reason, 'run belongs to boot 86baf89a, current boot is ffffffff');
  });

  test('(e) parent stopped, own change 60 minutes ago, a descendant changed 5 minutes ago: not orphaned', () => {
    const runs = [
      info({ runId: 'lead', pid: 9, bootId: BOOT, parentId: 'wf', parentState: 'stopped', lastChangeMs: LEAD_AT_TIME - 60 * MIN, childIds: ['w'] }),
      info({ runId: 'w', kind: 'worker', parentId: 'lead', lastChangeMs: LEAD_AT_TIME - 5 * MIN, streamMs: LEAD_AT_TIME - 5 * MIN, streamType: 'message_end' }),
    ];
    const lead = nodeFor(runs, 'lead', env());
    assert.notEqual(lead.state, 'orphaned');
    assert.equal(lead.state, 'waiting-child');
    assert.equal(lead.subtreeAgeMs, 5 * MIN);
  });

  test('orphaned is a problem for the table and ranks right after dead', () => {
    const node = nodeFor([stoppedChild(25)], 'a1', env());
    assert.equal(node.subtreeProblem, true);
    assert.equal(node.rank, 1);
  });
});

describe('states of an active node', () => {
  const working = (over: Partial<RunInfo> = {}) => info({ runId: 'a1', streamMs: LEAD_AT_TIME - 30e3, streamType: 'message_end', ...over });

  test('working: the model reported progress within 2 minutes', () => {
    const node = nodeFor([working()], 'a1', env());
    assert.equal(node.state, 'working');
    assert.equal(node.activity, 'thinking');
  });

  test('stalled-model: a 3 minute gap with no progress event while the model runs', () => {
    const node = nodeFor([working({ streamMs: LEAD_AT_TIME - 3 * MIN })], 'a1', env());
    assert.equal(node.state, 'stalled');
    assert.equal(node.stallKind, 'model');
    assert.equal(node.reason, 'no model or tool progress for 3m');
  });

  test('without any stream timestamp the last event decides; without events, the last change', () => {
    assert.equal(nodeFor([working({ streamMs: undefined, lastEventMs: LEAD_AT_TIME - 5 * MIN })], 'a1', env()).state, 'stalled');
    assert.equal(nodeFor([info({ runId: 'a1', lastChangeMs: LEAD_AT_TIME - 5 * MIN })], 'a1', env()).stallKind, 'model');
  });

  test('tool: an open bash call of 30 minutes with no timeout is not stalled', () => {
    const bash = { name: 'bash', preview: 'make', sinceMs: LEAD_AT_TIME - 30 * MIN };
    const node = nodeFor([info({ runId: 'a1', currentTool: bash })], 'a1', env());
    assert.equal(node.state, 'tool');
    assert.equal(node.activity, 'bash: make (open 30m)');
  });

  test('stalled-tool: an open bash call older than 45 minutes without its own timeout', () => {
    const bash = { name: 'bash', preview: 'make', sinceMs: LEAD_AT_TIME - 50 * MIN };
    const node = nodeFor([info({ runId: 'a1', currentTool: bash })], 'a1', env());
    assert.equal(node.state, 'stalled');
    assert.equal(node.stallKind, 'tool');
    assert.equal(node.reason, 'open tool bash: make for 50m (limit 45m)');
  });

  test('a tool timeout (seconds in the call args, here 30 s) replaces the 45 minute limit', () => {
    const bash = { name: 'bash', preview: 'sleep 99', sinceMs: LEAD_AT_TIME - 40e3, timeoutMs: 30e3 };
    assert.equal(nodeFor([info({ runId: 'a1', currentTool: bash })], 'a1', env()).stallKind, 'tool');
    const longer = { ...bash, timeoutMs: 2 * 60 * MIN };
    assert.equal(nodeFor([info({ runId: 'a1', currentTool: { ...longer, sinceMs: undefined } })], 'a1', env()).state, 'tool');
  });

  test('waiting-child: an open subagent call with live children is a wait, not a tool', () => {
    const runs = [
      info({ runId: 'lead', currentTool: { name: 'subagent', preview: '', sinceMs: LEAD_AT_TIME - 90 * MIN }, childIds: ['w'] }),
      info({ runId: 'w', kind: 'worker', parentId: 'lead', streamMs: LEAD_AT_TIME - MIN, streamType: 'message_end' }),
    ];
    const lead = nodeFor(runs, 'lead', env());
    assert.equal(lead.state, 'waiting-child');
    assert.equal(lead.activity, 'waiting for 1 children');
  });

  test('waiting-child is not stalled while a descendant changed in the last 20 minutes', () => {
    const runs = [
      info({ runId: 'lead', lastChangeMs: LEAD_AT_TIME - 60 * MIN, childIds: ['w'] }),
      info({ runId: 'w', kind: 'worker', lastChangeMs: LEAD_AT_TIME - MIN, streamMs: LEAD_AT_TIME - MIN, streamType: 'message_end', parentId: 'lead' }),
    ];
    const lead = nodeFor(runs, 'lead', env());
    assert.equal(lead.state, 'waiting-child');
    assert.equal(lead.ownAgeMs, 60 * MIN);
    assert.equal(lead.subtreeAgeMs, MIN);
  });

  test('stalled-children: every descendant quiet for 25 minutes', () => {
    const runs = [
      info({ runId: 'lead', childIds: ['w'] }),
      info({ runId: 'w', kind: 'worker', parentId: 'lead', lastChangeMs: LEAD_AT_TIME - 25 * MIN, streamMs: LEAD_AT_TIME - 25 * MIN }),
    ];
    const lead = nodeFor(runs, 'lead', env());
    assert.equal(lead.state, 'stalled');
    assert.equal(lead.stallKind, 'children');
    assert.equal(lead.reason, 'no change under this node for 25m; 1 children alive');
  });

  test('idle: a paused run with nothing open and no children', () => {
    const node = nodeFor([info({ runId: 'a1', state: 'paused', lastChangeMs: LEAD_AT_TIME - 3 * 60 * MIN })], 'a1', env());
    assert.equal(node.state, 'idle');
    assert.equal(node.activity, 'paused');
  });

  test('done and failed: complete is done; failed, error, aborted, cancelled and stopped are failed', () => {
    assert.equal(nodeFor([info({ runId: 'a1', state: 'complete', lastChangeMs: 0 })], 'a1', env()).state, 'done');
    for (const state of ['failed', 'error', 'aborted', 'cancelled', 'stopped']) {
      assert.equal(nodeFor([info({ runId: 'a1', state, lastChangeMs: 0 })], 'a1', env()).state, 'failed', state);
    }
  });

  test('the tree rank puts a dead run first and a subtree with a working child at its child rank', () => {
    const rank = (id: string) => nodeFor(fixtureRuns(), id, env({ pidAlive: (pid) => pid !== PID_OF_PAUSED_LEAD })).rank;
    assert.equal(rank(PAUSED_LEAD), 0);
    assert.equal(rank('fef80a03-f79d-4145-a376-de45fc9e9d05'), 4);
  });
});

// One minute after the newest fixture change (957efa17): its last progress event is 3 s older than the change.
const FIXTURE_AT = 1795907306210 + MIN;

describe('fixture states at the frozen clock', () => {
  test('the paused lead is dead (its pid is gone); its paused sibling under the same stopped workflow is idle', () => {
    const forest = buildForest(fixtureRuns(), env({ now: FIXTURE_AT, pidAlive: (pid) => pid !== PID_OF_PAUSED_LEAD }));
    const states = Object.fromEntries(flatten(forest).map((n) => [n.id.slice(0, 8), n.state]));
    assert.deepEqual(states, {
      ffe68618: 'failed',
      '4fb0cdf0': 'dead',
      c230bd2f: 'idle',
      '20c473f1': 'failed',
      cb76b33f: 'failed',
      fef80a03: 'done',
      a0bb5ec9: 'waiting-child',
      '957efa17': 'working',
    });
  });

  test('tokens: from status totalTokens, or the sum of the steps', () => {
    const forest = buildForest(fixtureRuns(), env({ now: FIXTURE_AT }));
    const tokens = Object.fromEntries(flatten(forest).map((n) => [n.id.slice(0, 8), n.tokens]));
    assert.equal(tokens['4fb0cdf0'], 21770);
    assert.equal(tokens.ffe68618, 22327);
    assert.equal(tokens.a0bb5ec9, undefined);
  });
});

describe('notifications', () => {
  const dead = (over: Partial<RunInfo> = {}) => info({ runId: 'a1', pid: 9, bootId: BOOT, ...over });

  test('once per transition: a second scan in the same state fires nothing', () => {
    const forest = buildForest([dead()], env({ pidAlive: () => false }));
    const first = notify(forest, new Map());
    assert.deepEqual(first.notices.map((n) => n.key), ['a1:dead']);
    assert.equal(notify(forest, first.nextMap).notices.length, 0);
    assert.deepEqual([...first.nextMap], [['a1', 'dead']]);
  });

  test('a working run that turns stalled-model fires once; staying stalled is silent', () => {
    const at = (gapMin: number) => buildForest([info({ runId: 'a1', streamMs: LEAD_AT_TIME - gapMin * MIN, streamType: 'message_end' })], env());
    const s1 = notify(at(0), new Map());
    assert.deepEqual(s1.notices, []);
    const s2 = notify(at(3), s1.nextMap);
    assert.deepEqual(s2.notices.map((n) => [n.key, n.cls]), [['a1:stalled-model', 'stalled-model']]);
    assert.equal(notify(at(4), s2.nextMap).notices.length, 0);
  });

  test('re-entry fires again: working, then stalled-model, then working, then stalled-model', () => {
    let prev = new Map<string, string>();
    const fire: number[] = [];
    for (const gap of [3, 0, 3]) {
      const r = notify(buildForest([info({ runId: 'a1', streamMs: LEAD_AT_TIME - gap * MIN, streamType: 'message_end' })], env()), prev);
      fire.push(r.notices.length);
      prev = r.nextMap;
    }
    assert.deepEqual(fire, [1, 0, 1]);
  });

  test('a stalled-model that turns dead fires; a stall kind change fires too', () => {
    const seen = new Map([['a1', 'stalled-model']]);
    const r = notify(buildForest([dead({ lastChangeMs: LEAD_AT_TIME })], env({ pidAlive: () => false })), seen);
    assert.deepEqual(r.notices.map((n) => n.cls), ['dead']);
    const again = notify(buildForest([info({ runId: 'a1', currentTool: { name: 'bash', preview: 'x', sinceMs: LEAD_AT_TIME - 60 * MIN } })], env()), new Map([['a1', 'stalled-model']]));
    assert.deepEqual(again.notices.map((n) => n.cls), ['stalled-tool']);
  });

  test('done, idle, working, tool and waiting-child never fire', () => {
    const runs = [
      info({ runId: 'done', state: 'complete', lastChangeMs: 0 }),
      info({ runId: 'idle', state: 'paused', pid: 9, lastChangeMs: LEAD_AT_TIME }),
      info({ runId: 'work', streamMs: LEAD_AT_TIME, streamType: 'message_end' }),
      info({ runId: 'tool', currentTool: { name: 'bash', preview: 'x', sinceMs: LEAD_AT_TIME - MIN } }),
    ];
    assert.deepEqual(notify(buildForest(runs, env({ pidAlive: () => true })), new Map()).notices, []);
  });

  test('the DEAD notice for the paused lead is the golden text', () => {
    const forest = buildForest(fixtureRuns(), env({ pidAlive: (pid) => pid !== PID_OF_PAUSED_LEAD }));
    const notices = notify(forest, new Map()).notices.filter((n) => n.runId === PAUSED_LEAD);
    assert.deepEqual(notices.map((n) => n.key), [`${PAUSED_LEAD}:dead`]);
    assert.equal(
      notices[0]?.text,
      [
        'swarm-watch: DEAD lead 4fb0cdf0 · spidair-lead (task-3)',
        'pid 1245090 is gone',
        'task: task-3',
        'branch: -',
        'worktree: -',
        'last activity: 4m ago',
        'next: resume 4fb0cdf0',
      ].join('\n'),
    );
  });
});

describe('tree', () => {
  test('forest roots are the stopped workflow and the lead fef80a03; the chain runs down to the worker', () => {
    const forest = buildForest(fixtureRuns(), env());
    assert.deepEqual(forest.map((n) => n.id.slice(0, 8)).sort(), ['fef80a03', 'ffe68618']);
    const leadNode = nodeFor(fixtureRuns(), 'fef80a03-f79d-4145-a376-de45fc9e9d05', env());
    const wf = leadNode.children[0];
    assert.equal(wf?.id.slice(0, 8), 'a0bb5ec9');
    assert.equal(wf?.children[0]?.id.slice(0, 8), '957efa17');
    assert.equal(wf?.children[0]?.depth, 2);
  });

  test('the stopped workflow has its four leads as children with depth 1', () => {
    const wf = buildForest(fixtureRuns(), env()).find((n) => n.id.startsWith('ffe68618'));
    assert.deepEqual(wf?.children.map((c) => c.id.slice(0, 8)), ['20c473f1', 'cb76b33f', '4fb0cdf0', 'c230bd2f']);
    assert.ok(wf?.children.every((c) => c.depth === 1));
  });

  test('the owner lead shows the workflow it started, and the workflow shows its activity', () => {
    const wf = nodeFor(fixtureRuns(), 'a0bb5ec9-959c-46c6-b2a0-7bf5aee1f3ab', env());
    assert.equal(wf.activity, 'waiting for 1 children');
    assert.equal(wf.info.kind, 'workflow');
  });

  test('a missing child dir is not a node; a missing parent dir makes a root', () => {
    const runs = [info({ runId: 'a1', childIds: ['gone'] }), info({ runId: 'b2', parentId: 'nope' })];
    const forest = buildForest(runs, env());
    assert.deepEqual(forest.map((n) => n.id), ['a1', 'b2']);
    assert.deepEqual(forest[0]?.children, []);
  });
});

describe('live environment', () => {
  test('the clock is injected', () => {
    const e = liveEnv(() => 42);
    assert.equal(e.now, 42);
    assert.equal(e.streamStallMs, 2 * MIN);
    assert.equal(e.toolStallMs, 45 * MIN);
    assert.equal(e.childQuietMs, 20 * MIN);
  });

  test('a live check against the real run dir, only when SWARM_WATCH_LIVE_DIR is set', { skip: !process.env.SWARM_WATCH_LIVE_DIR }, () => {
    const dir = process.env.SWARM_WATCH_LIVE_DIR ?? '';
    const { runs } = scanRuns(dir);
    const forest = buildForest(runs, liveEnv());
    assert.ok(forest.length > 0);
    assert.ok(runs.length > 0);
  });
});
