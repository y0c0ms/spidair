import { test } from "node:test";
import assert from "node:assert/strict";
import { INTRO_MS, scene, sceneLines, SCENE, spiderPixel } from "./spider.ts";

test("the π is red, the eyes have a catchlight, and taps move a leg", () => {
  assert.equal(spiderPixel(0, 2.0), "red");
  assert.equal(spiderPixel(-1.6, 2.4), "red", "the π's left droop is red");
  assert.equal(spiderPixel(-0.76, -3.3), "eyeHi");
  let diff = 0;
  for (let y = -12; y < 12; y += 0.25) for (let x = -12; x < 12; x += 0.25) if (!!spiderPixel(x, y) !== !!spiderPixel(x, y, { tap: { leg: 0, side: 1 } })) diff++;
  assert.ok(diff > 20);
});

test("the scene: the spider starts above, lands in the web; lines are the scene size in every mode", () => {
  const at = (t: number) => scene(t)(SCENE.cols / 2, SCENE.rows);
  assert.ok(!["body", "edge", "red"].includes(String(at(0))), "no spider at the centre before the drop");
  assert.ok(["body", "edge", "red"].includes(String(at(INTRO_MS))), "spider at the centre after the intro");
  for (const m of ["half", "quadrant", "sextant"] as const) {
    const lines = sceneLines(INTRO_MS + 100, m, "truecolor");
    assert.equal(lines.length, SCENE.rows);
    // Sextant glyphs are outside the BMP, so count code points, not UTF-16 units.
    assert.ok(lines.every((l) => [...l.replace(/\x1b\[[0-9;]*m/g, "")].length === SCENE.cols), m);
  }
});

test("welcome glyphs: sextant in terminals that draw block glyphs themselves, quadrant elsewhere", async () => {
  const { autoWelcomeGlyphs } = await import("./index.ts");
  assert.equal(autoWelcomeGlyphs({ TERM_PROGRAM: "herdr", WEZTERM_EXECUTABLE: "C:/wezterm-gui.exe" }), "sextant");
  assert.equal(autoWelcomeGlyphs({ KITTY_WINDOW_ID: "1" }), "sextant");
  assert.equal(autoWelcomeGlyphs({ WT_SESSION: "x" }), "quadrant");
});

// ---------------------------------------------------------------- glyph modes

import { createHash } from "node:crypto";
import { COLOURS, type Key } from "./spider.ts";
import { autoGlyphs, climbFrame, loadFrame } from "./boot.ts";

const hash = (lines: string[]) => createHash("sha256").update(lines.join("\n")).digest("hex").slice(0, 16);
const rgbOf = (k: Key) => {
  const n = Number.parseInt(COLOURS[k].slice(1), 16);
  return `${(n >> 16) & 255};${(n >> 8) & 255};${n & 255}`;
};
const SILK_RGB = new Set((["thread", "web", "webNew"] as Key[]).map(rgbOf));
const isBraille = (ch: string) => ch.codePointAt(0)! >= 0x2800 && ch.codePointAt(0)! <= 0x28ff;

interface Cell { ch: string; fg: string | null; bg: string | null }
// ANSI lines -> cells; every cell the renderer writes carries its own colours.
function cells(lines: string[]): Cell[][] {
  return lines.map((l) =>
    [...l.replace(/(?:\x1b\[[0-9;]*m)+$/, "").matchAll(/((?:\x1b\[[0-9;]*m)*)([^\x1b])/gu)].map((m) => ({
      ch: m[2],
      fg: /38;2;(\d+;\d+;\d+)m/.exec(m[1])?.[1] ?? null,
      bg: /48;2;(\d+;\d+;\d+)m/.exec(m[1])?.[1] ?? null,
    })),
  );
}
// Cells drawing the spider (or the sheet): neither empty nor silk-only.
const solid = (c: Cell | undefined) =>
  !!c && !isBraille(c.ch) && !(c.ch === " " && !c.bg) && !(SILK_RGB.has(c.fg ?? "") && (c.bg === null || SILK_RGB.has(c.bg)));
// Groups of solid cells touching (8 neighbours).
function solidGroups(g: Cell[][], skip = (_r: number, _c: number) => false): number {
  const seen = new Set<string>();
  let n = 0;
  const ok = (r: number, c: number) => !skip(r, c) && solid(g[r]?.[c]);
  for (let r = 0; r < g.length; r++) {
    for (let c = 0; c < g[r].length; c++) {
      if (!ok(r, c) || seen.has(`${r},${c}`)) continue;
      n++;
      const stack = [[r, c]];
      seen.add(`${r},${c}`);
      while (stack.length) {
        const [a, b] = stack.pop()!;
        for (let dr = -1; dr <= 1; dr++) {
          for (let dc = -1; dc <= 1; dc++) {
            const k = `${a + dr},${b + dc}`;
            if (!seen.has(k) && ok(a + dr, b + dc)) {
              seen.add(k);
              stack.push([a + dr, b + dc]);
            }
          }
        }
      }
    }
  }
  return n;
}

test("sextant and half output is unchanged by the quadrant renderer (snapshot hashes)", () => {
  const base = Array.from({ length: 30 }, (_, i) => `row ${i}`);
  const want = {
    sextant: {
      welcome: "d476fe17c8f5bb56,047f2b989966bab7,72b50d4a1839da08,1920c125d71ed1ee,c62c213e393be74d,1920c125d71ed1ee",
      w256: "238a2a8a19881ac4",
      load: "3fddf89579b57a87,79b9fc38018173e1,9459ebc5c9487b3e,dc56e11ee8d58f7b,112099b21652f2cb,0a767de48977f30d",
      climb: "1a2c9a0b42908c5b,1e784421bc3fd793,54d3e175aa08e3f6",
    },
    half: {
      welcome: "d476fe17c8f5bb56,e65bcda4e8578b2b,a02a2a47a3f4b956,37df927176fb003e,7d360427d4a04ebd,37df927176fb003e",
      w256: "fa41af6cd3c1f2ab",
      load: "3fddf89579b57a87,7607358d35d6b056,27d5af968c0aeceb,5a5dfe26c9c8bf8f,8580132c7294f158,930d66a21db631b7",
      climb: "b6821fc6caf7c73a,09afbd5f64553a7b,32758427a7fac060",
    },
  };
  for (const m of ["sextant", "half"] as const) {
    assert.equal([0, 650, 1300, INTRO_MS, INTRO_MS + 300, INTRO_MS + 700].map((t) => hash(sceneLines(t, m, "truecolor"))).join(","), want[m].welcome, `${m} welcome`);
    assert.equal(hash(sceneLines(INTRO_MS + 300, m, "ansi256")), want[m].w256, `${m} ansi256`);
    assert.equal([100, 700, 1500, 2100, 2600, 4000].map((t) => hash(loadFrame(t, 100, 30, m, "truecolor"))).join(","), want[m].load, `${m} boot drop/grab`);
    assert.equal([0, 500, 1200].map((t) => hash(climbFrame(t, base, 100, 30, m, "truecolor"))).join(","), want[m].climb, `${m} boot climb`);
  }
});

test("quadrant welcome: the legs stay joined to the body (one spider, no isolated leg cells)", () => {
  // Point sampling broke the legs into 3 separate pieces once the spider had landed.
  for (let t = 500; t < INTRO_MS + 9000; t += 250) {
    const g = cells(sceneLines(t, "quadrant", "truecolor"));
    assert.equal(solidGroups(g), 1, `t=${t}`);
    // Every leg-coloured cell touches another solid cell.
    const leg = rgbOf("leg");
    g.forEach((row, r) => row.forEach((c, i) => {
      if (c.fg !== leg && c.bg !== leg) return;
      let near = 0;
      for (let dr = -1; dr <= 1; dr++) for (let dc = -1; dc <= 1; dc++) if ((dr || dc) && solid(g[r + dr]?.[i + dc])) near++;
      assert.ok(near > 0, `isolated leg cell at ${r},${i}, t=${t}`);
    }));
  }
});

test("quadrant boot: the hanging spider stays in one piece while it drops, grabs and climbs", () => {
  // Leave out the "Starting spidair…" row and the sheet edge (a separate strip until the legs close on it).
  const paper = rgbOf("paper");
  const skipIn = (g: Cell[][]) => (r: number, c: number) => r === 0 || g[r]?.[c]?.fg === paper || g[r]?.[c]?.bg === paper;
  for (let t = 600; t < 4000; t += 100) {
    const g = cells(loadFrame(t, 100, 30, "quadrant", "truecolor"));
    assert.equal(solidGroups(g, skipIn(g)), 1, `load t=${t}`);
  }
  const base = Array.from({ length: 30 }, () => "");
  for (const t of [100, 400, 800]) {
    const g = cells(climbFrame(t, base, 100, 30, "quadrant", "truecolor"));
    assert.ok(solidGroups(g, skipIn(g)) <= 1, `climb t=${t}`);
  }
});

test("quadrant: braille only in silk cells (web and thread), never in sextant or half", () => {
  const frames: Array<[number, string[]]> = [];
  for (let t = 0; t < INTRO_MS + 3000; t += 300) frames.push([t, sceneLines(t, "quadrant", "truecolor")]);
  let braille = 0;
  for (const [t, lines] of frames) {
    const fn = scene(t);
    cells(lines).forEach((row, r) => row.forEach((c, i) => {
      if (!isBraille(c.ch)) return;
      braille++;
      assert.ok(SILK_RGB.has(c.fg ?? ""), `braille in silk colour at ${r},${i}, t=${t}`);
      assert.equal(c.bg, null, "braille has no background");
      // The cell holds nothing but silk, give or take a leg tip thinner than the sampling (under 1/32 of it).
      let other = 0;
      for (let y = 0; y < 2; y += 0.125) for (let x = 0; x < 1; x += 0.0625) {
        const k = fn(i + x, r * 2 + y);
        if (!(k === null || k === "thread" || k === "web" || k === "webNew")) other++;
      }
      assert.ok(other < 8, `${other} non-silk samples under braille at ${r},${i}, t=${t}`);
    }));
  }
  assert.ok(braille > 50, "the web is drawn in braille");
  const boot = cells(loadFrame(1000, 100, 30, "quadrant", "truecolor")).flat().filter((c) => isBraille(c.ch));
  assert.ok(boot.length > 0 && boot.every((c) => c.fg === rgbOf("thread")), "the boot thread is braille");
  for (const m of ["sextant", "half"] as const) {
    assert.ok(!sceneLines(INTRO_MS + 300, m, "truecolor").some((l) => [...l].some(isBraille)), m);
    assert.ok(!loadFrame(1000, 100, 30, m, "truecolor").some((l) => [...l].some(isBraille)), `${m} boot`);
  }
});

test("quadrant ansi256: braille silk uses the 256-colour palette", () => {
  const lines = sceneLines(INTRO_MS + 300, "quadrant", "ansi256");
  assert.ok(lines.some((l) => /\x1b\[38;5;\d+m\x1b\[49m[\u2800-\u28ff]/.test(l)));
  assert.ok(!lines.some((l) => l.includes("38;2;")));
});

test("SPIDAIR_GLYPHS forces the glyph mode", () => {
  assert.equal(autoGlyphs({ WEZTERM_PANE: "1", SPIDAIR_GLYPHS: "quadrant" }), "quadrant");
  assert.equal(autoGlyphs({ WT_SESSION: "x", SPIDAIR_GLYPHS: "sextant" }), "sextant");
  assert.equal(autoGlyphs({ WT_SESSION: "x", SPIDAIR_GLYPHS: "bogus" }), "quadrant");
});
