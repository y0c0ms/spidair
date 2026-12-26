// Animation for the status line. Every function here takes time as an argument, so tests run with a fake clock.
// One ticker drives all animation. It runs at 8 frames per second only while something moves, and stops when idle.

export const FRAME_INTERVAL_MS = 125;
export const SPINNER_PERIOD_MS = 100;
export const PULSE_PERIOD_MS = 600;
export const TWEEN_MS = 300;

// Spinner frame index for the turn timer. Advances only while working.
export function spinnerIndex(elapsedMs: number, frameCount: number): number {
  if (frameCount <= 0 || !(elapsedMs > 0)) return 0;
  return Math.floor(elapsedMs / SPINNER_PERIOD_MS) % frameCount;
}

// Pulse phase: true for the first 600 ms of each 1200 ms cycle, so bold is on for 600 ms and off for 600 ms.
export function pulseOn(nowMs: number): boolean {
  return Math.floor(nowMs / PULSE_PERIOD_MS) % 2 === 0;
}

// A value that moves from `from` to `to` over TWEEN_MS with ease-out.
export interface Tween {
  from: number;
  to: number;
  start: number;
}

export function newTween(value: number): Tween {
  return { from: value, to: value, start: 0 };
}

export function tweenValue(t: Tween, nowMs: number): number {
  const elapsed = nowMs - t.start;
  if (t.from === t.to || elapsed >= TWEEN_MS) return t.to;
  if (elapsed <= 0) return t.from;
  const p = elapsed / TWEEN_MS;
  const eased = 1 - (1 - p) * (1 - p) * (1 - p);
  return t.from + (t.to - t.from) * eased;
}

export function tweenActive(t: Tween, nowMs: number): boolean {
  return t.from !== t.to && nowMs - t.start < TWEEN_MS;
}

// Returns the same tween when the target did not change. Otherwise starts a new move from the current value.
export function retarget(t: Tween, target: number, nowMs: number): Tween {
  if (t.to === target) return t;
  return { from: tweenValue(t, nowMs), to: target, start: nowMs };
}

// Cells of a gauge. Each cell is full, empty or one of seven partial glyphs, so the bar moves in eighths.
export function gaugeCells(fraction: number, cells: number): number[] {
  const units = Math.round(Math.min(1, Math.max(0, fraction)) * cells * 8);
  const out: number[] = [];
  for (let i = 0; i < cells; i++) out.push(Math.min(8, Math.max(0, units - i * 8)));
  return out;
}

export interface Scheduler {
  now(): number;
  setTimer(fn: () => void, ms: number): unknown;
  clearTimer(handle: unknown): void;
}

export const realScheduler: Scheduler = {
  now: () => Date.now(),
  setTimer: (fn, ms) => setTimeout(fn, ms),
  clearTimer: (handle) => clearTimeout(handle as NodeJS.Timeout),
};

export interface Ticker {
  /** Arms the next tick in `delayMs` (default FRAME_INTERVAL_MS). A no-op while a tick is due or running. */
  start(delayMs?: number): void;
  stop(): void;
  running(): boolean;
}

// What a tick asks for next: false (or undefined) stops the ticker, true keeps the frame rate, a number waits that long
// instead. A caller whose visible output changes slower than the frame rate (the mascot holds a pose for seconds)
// returns the time until that change, so the ticker does not run 8 times a second through it.
export type TickResult = boolean | number | undefined;

// Calls onTick every FRAME_INTERVAL_MS while running. onTick returns false to stop the ticker.
// start() is a no-op when already running, so callers can call it on every change.
export function createTicker(onTick: () => TickResult, sched: Scheduler = realScheduler): Ticker {
  let handle: unknown;
  let inTick = false;
  const arm = (delayMs: number) => {
    handle = sched.setTimer(() => {
      handle = undefined;
      inTick = true;
      const next = onTick();
      inTick = false;
      if (next === false || next === undefined) return;
      const delay = typeof next === "number" ? Math.max(1, next) : FRAME_INTERVAL_MS;
      if (handle === undefined) arm(delay);
    }, Math.max(1, delayMs));
  };
  return {
    start(delayMs = FRAME_INTERVAL_MS) {
      if (handle === undefined && !inTick) arm(delayMs);
    },
    stop() {
      if (handle !== undefined) sched.clearTimer(handle);
      handle = undefined;
    },
    running() {
      return handle !== undefined;
    },
  };
}
