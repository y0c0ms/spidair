import { test } from "node:test";
import assert from "node:assert/strict";
import { glyphsFor } from "./icons.ts";
// The preview tool renders every scenario, the mascot widget above the frame, and the one-line fallback.
import { frameLines, mascotPlaceholder, scenariosFor, widthProblems, MASCOT_COLS, MASCOT_ROWS } from "../../tools/preview-footer.mjs";

for (const icons of ["unicode", "ascii"] as const) {
  for (const cols of [60, 80, 120, 200]) {
    test(`${icons} icons at ${cols} cols: every frame line, widget row and fallback is exactly the width, in every scenario`, () => {
      assert.deepEqual(widthProblems(glyphsFor(icons), cols), []);
    });
  }
}

test("the default mascot placeholder is the resolved tier's size, above the frame, and the frame keeps its height", () => {
  const block = mascotPlaceholder();
  assert.equal(block.length, MASCOT_ROWS);
  for (const line of block) assert.equal([...line].length, MASCOT_COLS);
  const g = glyphsFor("unicode");
  const { widget, body } = frameLines(scenariosFor(g)[0].input, 120, g, ["one line"]);
  assert.equal(widget.length, MASCOT_ROWS, "the widget rows sit above the frame");
  assert.equal(body.length, 1, "the text area is not narrowed or padded for the mascot");
});

test("no view mode and no guard marker anywhere in the preview", () => {
  const g = glyphsFor("unicode");
  for (const sc of scenariosFor(g)) {
    const { top, body, bottom } = frameLines(sc.input, 120, g, ["x"]);
    const all = [top, bottom].map((line) => line.map((s) => s.text).join("")).concat(body).join("\n");
    assert.ok(!all.match(/clean|work|full|guard|secret/), all);
  }
});

test("the preview covers the warning, the dash and the live timer", () => {
  const titles = scenariosFor(glyphsFor("unicode")).map((s) => s.title).join("\n");
  assert.ok(titles.includes("context above 70"));
  assert.ok(titles.includes("speed shows the dash"));
  assert.ok(titles.includes("live timer"));
});
