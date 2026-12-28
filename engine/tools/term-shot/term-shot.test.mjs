import { test } from "node:test";
import assert from "node:assert/strict";
import { ansiToScreen, glyphRects, paletteColor, parseArgs, screenText, screenToHtml } from "./term-shot.mjs";

test("truecolor, palette and attributes become styled spans", async () => {
  const s = await ansiToScreen("\x1b[1;38;2;255;0;0mR\x1b[0m\x1b[48;5;196mB\x1b[0m\x1b[7;32mI\x1b[0m<", { cols: 10, rows: 2 });
  const [r, b, i, lt] = s.rows[0];
  assert.deepEqual([r.ch, r.fg, r.bold], ["R", "#ff0000", true]);
  assert.equal(b.bg, "#ff0000");
  assert.equal(i.inverse, true);
  const html = screenToHtml(s, { cellW: 10, cellH: 20, fg: "#cccccc", bg: "#000000" });
  assert.match(html, /width:10px;color:#ff0000;font-weight:700">R</);
  assert.match(html, /background:#ff0000;color:#cccccc">B</);
  assert.match(html, /background:#13a10e;color:#000000">I</); // inverse swaps fg/bg
  assert.match(html, />&lt;</);
  assert.equal(lt.ch, "<");
  assert.match(html, /#t\{width:100px;height:40px/);
});

test("block and sextant glyphs are drawn as boxes, not text", async () => {
  const s = await ansiToScreen("\x1b[38;2;0;255;0m\u2580\u{1FB00}\u{1FB3B}\u2592", { cols: 6, rows: 1 });
  const html = screenToHtml(s);
  assert.equal((html.match(/class="c g"/g) ?? []).length, 4);
  assert.ok(!html.includes("\u{1FB00}") && !html.includes("\u2580"));
  assert.match(html, /<i style="left:0%;top:0%;width:100%;height:50%;background:#00ff00">/); // ▀ upper half
  assert.match(html, /rgba\(0,255,0,0.5\)/); // ▒ medium shade
  assert.deepEqual(glyphRects("\u{1FB00}").rects, [[0, 0, 0.5, 1 / 3]]); // 🬀 top-left sixth
  assert.equal(glyphRects("\u{1FB3B}").rects.length, 5); // 🬻 all but top-left
  assert.equal(glyphRects("\u{1FB14}").rects.length, 3); // index 20 = bits 22 (skips 21 = ▌)
});

test("wide chars span two cells, blank runs merge, text dump", async () => {
  const s = await ansiToScreen("漢a   b\nsecond", { cols: 10, rows: 3 });
  assert.equal(s.rows[0][0].width, 2);
  const html = screenToHtml(s, { cellW: 10, cellH: 20 });
  assert.match(html, /width:20px;color:#cccccc">漢/);
  assert.match(html, /<span class="c" style="width:30px"><\/span>/);
  assert.equal(screenText(s), "漢a   b\nsecond\n");
});

test("palette and args", () => {
  assert.equal(paletteColor(1), "#c50f1f");
  assert.equal(paletteColor(196), "#ff0000");
  assert.equal(paletteColor(244), "#808080");
  const o = parseArgs(["--cols", "90", "--at", "1500,500", "--out", "x", "--input", "hi\\r@800", "--", "node", "-e", "1"]);
  assert.deepEqual([o.cols, o.rows, o.at, o.out, o.command], [90, 30, [500, 1500], "x", ["node", "-e", "1"]]);
  assert.deepEqual(o.inputs, [{ data: "hi\r", at: 800 }]);
  assert.throws(() => parseArgs(["--cols", "9"]), /missing command/);
});
