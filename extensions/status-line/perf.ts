// /perf: measures the live TUI for a few seconds. Pi re-renders the whole transcript on every frame (a keypress
// calls requestImmediateRender, which drops the render cache), so typing lag is the frame time plus the wait for a
// frame already running. This wraps the TUI's doRender and handleInput on the instance, records durations, and
// restores both when done. Pure stats are in summarize() for tests.

export interface PerfSample {
  frames: number[]; // ms per doRender
  keys: number[]; // ms from a keypress to the end of the next frame
  durationMs: number;
}

const pct = (xs: number[], p: number) => {
  if (xs.length === 0) return 0;
  const s = [...xs].sort((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.floor((p / 100) * s.length))];
};
const f1 = (n: number) => n.toFixed(1);

export function summarize(s: PerfSample): string {
  const fps = s.frames.length / (s.durationMs / 1000);
  const busy = s.frames.reduce((a, b) => a + b, 0);
  const lines = [
    `frames: ${s.frames.length} in ${f1(s.durationMs / 1000)} s (${f1(fps)}/s), render time ${f1((busy / s.durationMs) * 100)}% of the time`,
    `frame ms: p50 ${f1(pct(s.frames, 50))} · p95 ${f1(pct(s.frames, 95))} · max ${f1(Math.max(0, ...s.frames))}`,
  ];
  if (s.keys.length > 0) lines.push(`keypress -> frame ms: p50 ${f1(pct(s.keys, 50))} · p95 ${f1(pct(s.keys, 95))} · max ${f1(Math.max(...s.keys))} (${s.keys.length} keys)`);
  else lines.push("no keys typed while measuring: type in the prompt during /perf to measure the key delay");
  return lines.join("\n");
}

// CPU profile of this process for ms (node:inspector), written to file. For "/perf N prof": the TUI process is
// killed at the end of a capture, so --cpu-prof never writes; this profiles from the inside.
export async function cpuProfile(ms: number, file: string): Promise<string> {
  const { Session } = await import("node:inspector/promises");
  const { writeFileSync } = await import("node:fs");
  const s = new Session();
  s.connect();
  await s.post("Profiler.enable");
  await s.post("Profiler.setSamplingInterval", { interval: 200 });
  await s.post("Profiler.start");
  await new Promise((r) => setTimeout(r, ms));
  const { profile } = (await s.post("Profiler.stop")) as { profile: unknown };
  s.disconnect();
  writeFileSync(file, JSON.stringify(profile));
  return file;
}

interface Measurable {
  doRender?: () => void;
  handleTerminalInput?: (data: string) => void;
}

// Starts measuring; calls done() with the sample after ms. Returns false when the TUI has no doRender to wrap.
export function measure(tui: unknown, ms: number, done: (s: PerfSample) => void): boolean {
  // Extensions get Pi's Proxy of the TUI: assignments reach the real instance (its set trap), and the prototype
  // is the real one (its getPrototypeOf trap), so the originals are taken from there and put back as own
  // properties when done (equal to the prototype methods, so nothing changes).
  const t = tui as Measurable;
  const proto = (Object.getPrototypeOf(t) ?? {}) as Measurable;
  const render = typeof proto.doRender === "function" ? proto.doRender : t.doRender;
  if (typeof render !== "function") return false;
  // Pi's TUI receives every keystroke in handleTerminalInput.
  const input = typeof proto.handleTerminalInput === "function" ? proto.handleTerminalInput : t.handleTerminalInput;
  const frames: number[] = [];
  const keys: number[] = [];
  let pending: number[] = [];
  t.doRender = function (this: unknown) {
    const a = performance.now();
    render.call(this);
    const b = performance.now();
    frames.push(b - a);
    for (const k of pending) keys.push(b - k);
    pending = [];
  };
  if (typeof input === "function") {
    t.handleTerminalInput = function (this: unknown, data: string) {
      pending.push(performance.now());
      input.call(this, data);
    };
  }
  const start = performance.now();
  setTimeout(() => {
    t.doRender = render;
    if (typeof input === "function") t.handleTerminalInput = input;
    done({ frames, keys, durationMs: performance.now() - start });
  }, ms).unref?.();
  return true;
}
