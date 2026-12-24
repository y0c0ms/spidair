import { test, describe } from 'node:test';
import assert from 'node:assert/strict';
import { buildForest, notify, scanRuns, type Env, type Node, type RunInfo } from './model.ts';
import { formatAge, formatStatusTable, formatTokens, noticeText } from './format.ts';

const FIXTURES = new URL('./fixtures/runs', import.meta.url).pathname;
const BOOT = '86baf89a-63d7-4f60-bf2b-93f3a7751012';
const MIN = 60e3;
// One minute after the newest fixture change (957efa17 lastUpdate): its worker is still inside its 2 minute window.
const FROZEN = 1795907306210 + MIN;
const PID_GONE = new Set([1245090, 1245181]);

function env(over: Partial<Env> = {}): Env {
  return {
    now: FROZEN,
    bootId: BOOT,
    pidAlive: (pid) => !PID_GONE.has(pid),
    streamStallMs: 2 * MIN,
    toolStallMs: 45 * MIN,
    childQuietMs: 20 * MIN,
    ...over,
  };
}

function fixtureForest(e: Env = env()): Node[] {
  return buildForest(scanRuns(FIXTURES).runs, e);
}

// A run that is working (progress 10 s ago) unless the test says otherwise.
function info(over: Partial<RunInfo> & { runId: string }): RunInfo {
  return {
    mode: 'single',
    state: 'running',
    kind: 'lead',
    lastChangeMs: FROZEN,
    streamMs: FROZEN - 10e3,
    streamType: 'message_end',
    childIds: [],
    resumeRefused: false,
    ...over,
  };
}

function nodeNamed(forest: Node[], prefix: string): Node {
  const all = forest.flatMap(function walk(n: Node): Node[] {
    return [n, ...n.children.flatMap(walk)];
  });
  const hit = all.find((n) => n.id.startsWith(prefix));
  assert.ok(hit, `no node ${prefix}`);
  return hit;
}

describe('formatAge and formatTokens', () => {
  test('compact units: seconds, minutes, hours with padded minutes, days with hours', () => {
    assert.equal(formatAge(45_000), '45s');
    assert.equal(formatAge(12 * MIN), '12m');
    assert.equal(formatAge(2 * 60 * MIN + 5 * MIN), '2h05m');
    assert.equal(formatAge(27 * 60 * MIN), '1d3h');
    assert.equal(formatAge(-5), '0s');
  });

  test('tokens: plain below a thousand, k below a million, M above; a dash when unknown', () => {
    assert.equal(formatTokens(812), '812');
    assert.equal(formatTokens(80749), '81k');
    assert.equal(formatTokens(1_200_000), '1.2M');
    assert.equal(formatTokens(undefined), '-');
  });
});

describe('status table', () => {
  test('golden table for the fixture set at a frozen clock (only=all)', () => {
    assert.equal(
      formatStatusTable(fixtureForest(), { only: 'all' }),
      [
        'ID              AGENT           LABEL   STATE          ACTIVITY                OWN    SUBTREE  TOKENS  PID',
        'ffe68618        tasks           -       failed         stopped                 2h01m  15m      22k     3860315',
        '├─ 4fb0cdf0     spidair-lead    task-3  dead           paused                  15m    15m      22k     1245090 gone',
        '├─ c230bd2f     spidair-lead    task-5  dead           paused                  15m    15m      28k     1245181 gone',
        '├─ 20c473f1     spidair-lead    task-1  failed         failed                  2h01m  2h01m    41k     1245069',
        '└─ cb76b33f     spidair-lead    task-2  failed         failed                  2h01m  2h01m    25k     1245075',
        'fef80a03        spidair-lead    task-2  done           done                    1h03m  1m       53k     1775012',
        '└─ a0bb5ec9     tasks           -       waiting-child  waiting for 1 children  14m    1m       -       3123920',
        '   └─ 957efa17  spidair-worker  task-1  working        thinking                1m     1m       81k     4186457',
      ].join('\n'),
    );
  });

  test('default shows only active subtrees; the done lead stays because its worker is active', () => {
    const out = formatStatusTable(fixtureForest());
    assert.match(out, /4fb0cdf0/);
    assert.match(out, /957efa17/);
    assert.doesNotMatch(out, /20c473f1/);
    assert.doesNotMatch(out, /cb76b33f/);
  });

  test('problems first: dead, then orphaned, then stalled, then failed, then working, idle, done', () => {
    const runs = [
      info({ runId: 'done0001', state: 'complete', lastChangeMs: 0 }),
      info({ runId: 'idle0002', state: 'paused' }),
      info({ runId: 'work0003' }),
      info({ runId: 'fail0004', state: 'failed', lastChangeMs: 0 }),
      info({ runId: 'stal0005', streamMs: FROZEN - 10 * MIN }),
      info({ runId: 'orph0007', pid: 88, bootId: BOOT, parentId: 'wf', parentState: 'stopped', lastChangeMs: FROZEN - 30 * MIN }),
      info({ runId: 'dead0006', pid: 77, bootId: BOOT }),
    ];
    const out = formatStatusTable(buildForest(runs, env({ pidAlive: (pid) => pid !== 77 })), { only: 'all' });
    assert.deepEqual(
      out.split('\n').slice(1).map((l) => l.slice(0, 8)),
      ['dead0006', 'orph0007', 'stal0005', 'fail0004', 'work0003', 'idle0002', 'done0001'],
    );
    assert.match(out, /orph0007 .*\borphaned\b/);
  });

  test('an orphaned run is a problem in the problems filter and its notice names the stopped parent', () => {
    const runs = [info({ runId: 'orph0007', pid: 88, bootId: BOOT, parentId: 'wf0000ab', parentState: 'stopped', lastChangeMs: FROZEN - 30 * MIN })];
    const forest = buildForest(runs, env());
    assert.match(formatStatusTable(forest, { only: 'problems' }), /orph0007/);
    const notice = notify(forest, new Map()).notices[0];
    assert.equal(notice?.cls, 'orphaned');
    assert.equal(
      notice?.text,
      [
        'swarm-watch: ORPHANED lead orph0007 · -',
        'parent workflow wf0000ab stopped and no activity for 30m',
        'task: -',
        'branch: -',
        'worktree: -',
        'last activity: 30m ago',
        'next: relaunch; saved work at -',
      ].join('\n'),
    );
  });

  test('the state column names the stall kind', () => {
    const runs = [info({ runId: 'tool0001', currentTool: { name: 'bash', preview: 'sleep 9', sinceMs: FROZEN - 52 * MIN } })];
    const out = formatStatusTable(buildForest(runs, env()));
    assert.match(out, /^ID.*\ntool0001 .*stalled-tool +bash: sleep 9 \(open 52m\) +/m);
  });

  test('problems filter shows only flagged subtrees', () => {
    const out = formatStatusTable(fixtureForest(), { only: 'problems' });
    assert.match(out, /4fb0cdf0/);
    assert.doesNotMatch(out, /957efa17/);
    assert.doesNotMatch(out, /fef80a03/);
  });

  test('root filter by unique prefix shows only that subtree', () => {
    const out = formatStatusTable(fixtureForest(), { root: 'fef8', only: 'all' });
    assert.deepEqual(
      out.split('\n').slice(1).map((l) => /([0-9a-f]{8})/.exec(l)?.[1]),
      ['fef80a03', 'a0bb5ec9', '957efa17'],
    );
  });

  test('root filter by full id picks the run even when it is also a prefix of another', () => {
    const runs = [info({ runId: 'abc' }), info({ runId: 'abcdef' })];
    const out = formatStatusTable(buildForest(runs, env()), { root: 'abc', only: 'all' });
    assert.match(out, /^ID.*\nabc /);
  });

  test('an ambiguous prefix lists the candidates', () => {
    assert.equal(
      formatStatusTable(fixtureForest(), { root: 'c', only: 'all' }),
      [
        'ambiguous run prefix c:',
        '  cb76b33f-8f9d-437b-a285-36ef031a204b lead spidair-lead (failed)',
        '  c230bd2f-aef6-402f-95ca-990ab0b856a5 lead spidair-lead (paused)',
      ].join('\n'),
    );
  });

  test('an unknown root says so', () => {
    assert.equal(formatStatusTable(fixtureForest(), { root: 'zzz' }), 'no run matches zzz');
  });

  test('empty messages: no active runs by default, per filter otherwise', () => {
    assert.equal(formatStatusTable([]), 'no active swarm runs');
    assert.equal(formatStatusTable([], { only: 'problems' }), 'no swarm problems');
    assert.equal(formatStatusTable([], { only: 'all' }), 'no swarm runs');
  });

  test('a done-only forest is empty by default', () => {
    const runs = [info({ runId: 'done1', state: 'complete', lastChangeMs: 0 })];
    assert.equal(formatStatusTable(buildForest(runs, env())), 'no active swarm runs');
  });

  test('a dead child keeps its waiting parent in the problems filter', () => {
    const runs = [
      info({ runId: 'lead1', childIds: ['kid1'] }),
      info({ runId: 'kid1', kind: 'worker', pid: 5, parentId: 'lead1', lastChangeMs: FROZEN }),
    ];
    const out = formatStatusTable(buildForest(runs, env({ pidAlive: () => false })), { only: 'problems' });
    assert.match(out, /^lead1 .*waiting-child/m);
    assert.match(out, /└─ kid1 .*dead/);
  });
});

describe('notice text', () => {
  test('a run with a session file and no refusal gets a resume line', () => {
    const node = buildForest([info({ runId: 'a1b2c3d4-x', sessionFile: '/s.jsonl', agent: 'spidair-lead', label: 'task-9', branch: 'engine/x', lastChangeMs: FROZEN - 2 * MIN })], env({ pidAlive: () => false }))[0];
    assert.ok(node);
    const text = noticeText({ ...node, state: 'dead', reason: 'pid 5 is gone' }, 'dead');
    assert.equal(
      text,
      [
        'swarm-watch: DEAD lead a1b2c3d4 · spidair-lead (task-9)',
        'pid 5 is gone',
        'task: task-9',
        'branch: engine/x',
        'worktree: -',
        'last activity: 2m ago',
        'next: resume a1b2c3d4',
      ].join('\n'),
    );
  });

  test('a refused resume gets a relaunch line with the saved work location', () => {
    const base = buildForest([info({ runId: 'zz11', task: 'Fix the parser for mixed tabs', worktree: '~/src/dev/parser-w1', resumeRefused: true, sessionFile: '/s.jsonl', state: 'running', lastChangeMs: FROZEN - 25 * MIN, streamMs: FROZEN - 25 * MIN })], env())[0];
    assert.ok(base);
    const text = noticeText({ ...base, state: 'stalled', stallKind: 'model', reason: 'no model or tool progress for 25m' }, 'stalled-model');
    assert.match(text, /^swarm-watch: STALLED-MODEL lead zz11 · -\n/);
    assert.match(text, /\nno model or tool progress for 25m\n/);
    assert.match(text, /\ntask: Fix the parser for mixed tabs\n/);
    assert.match(text, /\nnext: relaunch; saved work at ~\/src\/dev\/parser-w1$/);
  });

  test('the golden DEAD text for the paused lead 4fb0cdf0 from the fixture set', () => {
    const e = env({ now: 1795906463026 + 5 * MIN, pidAlive: (pid) => pid !== 1245090 });
    const node = nodeNamed(buildForest(scanRuns(FIXTURES).runs, e), '4fb0cdf0');
    assert.equal(
      noticeText(node, 'dead'),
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

  test('the notice from notify carries the same text as noticeText', () => {
    const e = env({ now: 1795906463026 + 5 * MIN, pidAlive: (pid) => pid !== 1245090 });
    const forest = buildForest(scanRuns(FIXTURES).runs, e);
    const hit = notify(forest, new Map()).notices.find((n) => n.runId.startsWith('4fb0cdf0'));
    assert.equal(hit?.text, noticeText(nodeNamed(forest, '4fb0cdf0'), 'dead'));
  });
});
