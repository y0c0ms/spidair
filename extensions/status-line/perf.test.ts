import { test } from "node:test";
import assert from "node:assert/strict";
import { measure, summarize } from "./perf.ts";

test("measure wraps doRender/handleInput, records frames and key delays, then restores both", async () => {
  let rendered = 0;
  const tui = {
    doRender() {
      rendered++;
      const end = performance.now() + 2;
      while (performance.now() < end);
    },
    handleTerminalInput(_d: string) {},
  };
  const origRender = tui.doRender;
  const origInput = tui.handleTerminalInput;
  const sample = await new Promise<Parameters<Parameters<typeof measure>[2]>[0]>((resolve) => {
    assert.equal(measure(tui, 60, resolve), true);
    tui.handleTerminalInput("a");
    tui.doRender();
    tui.doRender();
  });
  assert.equal(rendered, 2);
  assert.equal(sample.frames.length, 2);
  assert.equal(sample.keys.length, 1);
  assert.ok(sample.frames[0] >= 1.5);
  assert.equal(tui.doRender, origRender);
  assert.equal(tui.handleTerminalInput, origInput);
  assert.match(summarize(sample), /frame ms: p50 .* · p95 .* · max/);
  assert.match(summarize(sample), /keypress -> frame ms/);
});

test("summarize without keys says to type; measure refuses a TUI without doRender", () => {
  assert.match(summarize({ frames: [1, 2, 3], keys: [], durationMs: 1000 }), /no keys typed/);
  assert.equal(measure({}, 10, () => {}), false);
});

test("through a Proxy like Pi's TUI reference, the real instance is measured and restored", async () => {
  class Real {
    n = 0;
    doRender() {
      this.n++;
    }
    handleTerminalInput(_d: string) {
      this.doRender();
    }
  }
  const real = new Real();
  const proxy = new Proxy({}, {
    get: (_t, p) => {
      const v = Reflect.get(real, p, real);
      return typeof v === "function" ? (...a: unknown[]) => Reflect.apply(v, real, a) : v;
    },
    set: (_t, p, v) => Reflect.set(real, p, v, real),
    getPrototypeOf: () => Reflect.getPrototypeOf(real),
  });
  const s = await new Promise<Parameters<Parameters<typeof measure>[2]>[0]>((resolve) => {
    assert.equal(measure(proxy, 40, resolve), true);
    real.handleTerminalInput("x");
  });
  assert.equal(real.n, 1);
  assert.equal(s.frames.length, 1);
  assert.equal(s.keys.length, 1);
  real.doRender();
  assert.equal(real.n, 2); // restored: still renders
});
