import { test } from "node:test";
import assert from "node:assert/strict";
import { parseIconMode, resolveIconMode } from "./icons.ts";

test("only ascii is ascii: auto, nerd, unicode and unknown values are unicode in this status line", () => {
  assert.equal(parseIconMode("ascii"), "ascii");
  assert.equal(parseIconMode("unicode"), "unicode");
  assert.equal(parseIconMode("auto"), "unicode");
  assert.equal(parseIconMode("nerd"), "unicode");
  assert.equal(parseIconMode("nonsense"), "unicode");
  assert.equal(parseIconMode(undefined), "unicode");
});

test("SPIDAIR_GLYPHS overrides the config, and an unknown value is ignored", () => {
  assert.equal(resolveIconMode("unicode", { SPIDAIR_GLYPHS: "ascii" }), "ascii");
  assert.equal(resolveIconMode("ascii", { SPIDAIR_GLYPHS: "NERD" }), "unicode");
  assert.equal(resolveIconMode("ascii", { SPIDAIR_GLYPHS: "bogus" }), "ascii");
  assert.equal(resolveIconMode("ascii", {}), "ascii");
});
