import { test } from "node:test";
import assert from "node:assert/strict";
import {
  createTicker,
  gaugeCells,
  FRAME_INTERVAL_MS,
  newTween,
  pulseOn,
  retarget,
  spinnerIndex,
  tweenActive,
  tweenValue,
  type Scheduler,
  type Ticker,
} from "./animate.ts";

// Virtual clock with a timer queue. advance(ms) runs every timer due within the window, in order.
function fakeClock() {
  let now = 0;
  let nextId = 1;
  const timers: { id: number; at: number; fn: () => void }[] = [];
  const sched: Scheduler = {
    now: () => now,
    setTimer(fn, ms) {
      const id = nextId++;
      timers.push({ id, at: now + ms, fn });
      return id;
    },
    clearTimer(handle) {
      const i = timers.findIndex((t) => t.id === handle);
      if (i >= 0) timers.splice(i, 1);
    },
  };
  const advance = (ms: number) => {
    const end = now + ms;
    for (;;) {
      timers.sort((a, b) => a.at - b.at || a.id - b.id);
      const due = timers[0];
      if (!due || due.at > end) break;
      timers.shift();
      now = due.at;
      due.fn();
    }
    now = end;
  };
  return { sched, advance, pending: () => timers.length, now: () => now };
}

test("spinnerIndex advances every 100 ms and wraps", () => {
  assert.equal(spinnerIndex(0, 10), 0);
  assert.equal(spinnerIndex(99, 10), 0);
  assert.equal(spinnerIndex(100, 10), 1);
  assert.equal(spinnerIndex(1000, 10), 0);
  assert.equal(spinnerIndex(-5, 10), 0);
});

test("pulseOn toggles every 600 ms", () => {
  assert.equal(pulseOn(0), true);
  assert.equal(pulseOn(599), true);
  assert.equal(pulseOn(600), false);
  assert.equal(pulseOn(1199), false);
  assert.equal(pulseOn(1200), true);
});

test("tween moves with ease-out over 300 ms and lands exactly on the target", () => {
  const t = retarget(newTween(0), 100, 1000);
  assert.equal(tweenValue(t, 1000), 0);
  assert.equal(tweenValue(t, 1150), 87.5);
  assert.equal(tweenValue(t, 1300), 100);
  assert.equal(tweenValue(t, 5000), 100);
  assert.equal(tweenActive(t, 1299), true);
  assert.equal(tweenActive(t, 1300), false);
});

test("retarget with the same target keeps the tween, a new target starts from the current value", () => {
  const t = retarget(newTween(0), 100, 0);
  assert.equal(retarget(t, 100, 50), t);
  const again = retarget(t, 200, 150);
  assert.equal(again.from, 87.5);
  assert.equal(again.to, 200);
  assert.equal(again.start, 150);
});

test("a tween with no change never reports active", () => {
  assert.equal(tweenActive(newTween(5), 0), false);
  assert.equal(tweenValue(newTween(5), 0), 5);
});

test("gaugeCells: eighths per cell", () => {
  assert.deepEqual(gaugeCells(0, 6), [0, 0, 0, 0, 0, 0]);
  assert.deepEqual(gaugeCells(1, 6), [8, 8, 8, 8, 8, 8]);
  assert.deepEqual(gaugeCells(0.5, 6), [8, 8, 8, 0, 0, 0]);
  assert.deepEqual(gaugeCells(1 / 12, 6), [4, 0, 0, 0, 0, 0]);
  assert.deepEqual(gaugeCells(2, 6), [8, 8, 8, 8, 8, 8]);
});

test("ticker runs at 8 frames per second while the callback keeps going", () => {
  const clock = fakeClock();
  let ticks = 0;
  const ticker = createTicker(() => {
    ticks++;
    return true;
  }, clock.sched);
  ticker.start();
  clock.advance(1000);
  assert.equal(FRAME_INTERVAL_MS, 125);
  assert.equal(ticks, 8);
  ticker.stop();
  assert.equal(ticker.running(), false);
  assert.equal(clock.pending(), 0);
});

test("ticker stops itself when the callback returns false, and leaves no timer behind", () => {
  const clock = fakeClock();
  let remaining = 3;
  let ticks = 0;
  const ticker = createTicker(() => {
    ticks++;
    remaining--;
    return remaining > 0;
  }, clock.sched);
  ticker.start();
  clock.advance(5000);
  assert.equal(ticks, 3);
  assert.equal(ticker.running(), false);
  assert.equal(clock.pending(), 0);
});

test("start is idempotent and start inside a tick does not arm a second timer", () => {
  const clock = fakeClock();
  let ticks = 0;
  let ticker: Ticker | undefined;
  ticker = createTicker(() => {
    ticks++;
    ticker?.start();
    return ticks < 2;
  }, clock.sched);
  ticker.start();
  ticker.start();
  assert.equal(clock.pending(), 1);
  clock.advance(1000);
  assert.equal(ticks, 2);
  assert.equal(clock.pending(), 0);
});

test("idle harness: after the animation settles the fake clock shows no timers and no ticks", () => {
  const clock = fakeClock();
  let working = true;
  let ticks = 0;
  const ticker = createTicker(() => {
    ticks++;
    return working;
  }, clock.sched);
  ticker.start();
  clock.advance(2000);
  const ticksWhileWorking = ticks;
  assert.ok(ticksWhileWorking >= 15, `ticks while working: ${ticksWhileWorking}`);

  working = false;
  clock.advance(1000);
  const stoppedAt = ticks;
  assert.equal(ticker.running(), false);
  assert.equal(clock.pending(), 0);

  clock.advance(60_000);
  assert.equal(ticks, stoppedAt, "no ticks while idle");
});

test("a tick returning a number waits that long; a tick returning undefined stops the ticker", () => {
  const clock = fakeClock();
  const waits = [500, 2000, 125];
  let ticks = 0;
  const ticker = createTicker(() => {
    ticks++;
    return waits[ticks - 1];
  }, clock.sched);
  ticker.start(300);
  clock.advance(300 + 500 + 2000);
  assert.equal(ticks, 3, "one tick per requested delay");
  clock.advance(125);
  assert.equal(ticks, 4);
  assert.equal(ticks, 4);
  ticker.stop();

  let stopTicks = 0;
  const stopping = createTicker(() => {
    stopTicks++;
    return undefined;
  }, clock.sched);
  stopping.start();
  clock.advance(5000);
  assert.equal(stopTicks, 1);
  assert.equal(stopping.running(), false);
  assert.equal(clock.pending(), 0);
});
