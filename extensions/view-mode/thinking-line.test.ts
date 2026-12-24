import { test } from "node:test";
import assert from "node:assert/strict";
import { visibleWidth } from "@earendil-works/pi-tui";
import { GLOW_MS, SPIN_MS, ThinkingClock, fmtSecs, gist, glowHex, thinkingGlyph, thinkingLines } from "./thinking-line.ts";

const strip = (s: string) => s.replace(/\x1b\[[0-9;]*m/g, "");

test("spin swaps the wheel and the helm every SPIN_MS; glow keeps the wheel", () => {
  assert.equal(thinkingGlyph(0, "spin"), "☸");
  assert.equal(thinkingGlyph(SPIN_MS, "spin"), "⎈");
  assert.equal(thinkingGlyph(SPIN_MS * 2, "spin"), "☸");
  assert.equal(thinkingGlyph(SPIN_MS, "glow"), "☸");
});

test("the glow runs from the border blue to pale blue and back", () => {
  assert.equal(glowHex(0), "#5b6ee1");
  assert.equal(glowHex(GLOW_MS / 2), "#c9d3ff");
  assert.equal(glowHex(GLOW_MS), "#5b6ee1");
});

test("active: one line with the glyph; done: one line, no glyph, the gist and the hint", () => {
  const thinking = "The hook calls kubectl with no timeout. It waits forever.\n\n**Plan:** commit on node00main instead";
  assert.deepEqual(thinkingLines({ thinking, active: true }, 100, 0, 6_200, "ctrl+t").map(strip), ["☸ thinking 6s · Plan: commit on node00main instead"]);
  assert.deepEqual(thinkingLines({ thinking, active: false }, 100, 0, 6_200, "ctrl+t").map(strip), ["thought 6s · The hook calls kubectl with no timeout. · ctrl+t"]);
  // Under a second, or unknown (a resumed session): no time.
  assert.deepEqual(thinkingLines({ thinking: "ok then", active: false }, 100, 0, 400, "").map(strip), ["thought · ok then"]);
  assert.deepEqual(thinkingLines({ thinking: "ok then", active: false }, 100, 0, undefined, "").map(strip), ["thought · ok then"]);
});

test("never wider than the width; the thought is cut first", () => {
  const long = "x".repeat(300);
  for (const w of [10, 24, 40, 80]) {
    for (const active of [true, false]) {
      for (const l of thinkingLines({ thinking: long, active }, w, 0, 1000, "ctrl+t")) assert.ok(visibleWidth(l) <= w, `${w} ${active}`);
    }
  }
  assert.match(strip(thinkingLines({ thinking: long, active: false }, 40, 0, 1000, "ctrl+t")[0]), /…/);
});

test("gist: markdown out; active is the last line, done the first sentence", () => {
  assert.equal(gist("- `npm ci` failed.\nThen retry", true), "Then retry");
  assert.equal(gist("- `npm ci` failed on a locked file. Then retry", false), "npm ci failed on a locked file.");
  assert.equal(gist("   \n", false), "");
  assert.equal(fmtSecs(75_000), "1m15s");
});

test("the clock starts on the first active frame and freezes when the run ends", () => {
  const c = new ThinkingClock();
  assert.equal(c.elapsed("m:0", false, 100), undefined);
  assert.equal(c.elapsed("m:1", true, 1000), 0);
  assert.equal(c.elapsed("m:1", true, 4000), 3000);
  assert.equal(c.elapsed("m:1", false, 5000), 4000);
  assert.equal(c.elapsed("m:1", false, 9000), 4000);
});
