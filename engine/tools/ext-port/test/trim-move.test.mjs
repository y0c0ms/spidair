// Tests for the regex-string move: trimStart/trimEnd on a string value translate (analyze/calls.mjs).
import { test } from "node:test";
import assert from "node:assert/strict";
import { analyzeSource } from "../port-analyze.mjs";
import { emitLib } from "../port-emit.mjs";

test("a string trim-start/trim-end on a string local translates (regex-string move)", () => {
  const events = new Map([["input", "Input"]]);
  const text = `export default function (pi) {
  pi.on("input", (event) => {
    const t = "  /x".trimStart();
    const u = "  /x  ".trimEnd();
    return undefined;
  });
}`;
  const a = analyzeSource(text, { ext: "t", events });
  const lib = emitLib({ ext: "t", analysis: a, variantOf: (w) => events.get(w) });
  assert.match(lib, /let t = "  \/x"\.trim_start\(\)\.to_string\(\);/);
  assert.match(lib, /let u = "  \/x  "\.trim_end\(\)\.to_string\(\);/);
  assert.equal(a.counts.todoByCategory["regex-string"].lines, 0);
});
