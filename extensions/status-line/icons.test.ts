import { test } from "node:test";
import assert from "node:assert/strict";
import { defaultIconMode, parseIconMode } from "./icons.ts";

test("the default icon mode is unicode everywhere except a Windows console outside Windows Terminal", () => {
  assert.equal(defaultIconMode({}, "linux"), "unicode");
  assert.equal(defaultIconMode({}, "darwin"), "unicode");
  assert.equal(defaultIconMode({ WT_SESSION: "1" }, "win32"), "unicode", "Windows Terminal");
  assert.equal(defaultIconMode({ TERM_PROGRAM: "vscode" }, "win32"), "unicode", "IDE terminal");
  assert.equal(defaultIconMode({}, "win32"), "ascii", "legacy console (cmd, Windows PowerShell in conhost)");
});

test("an explicit config value always wins over the platform default", () => {
  assert.equal(parseIconMode("unicode"), "unicode");
  assert.equal(parseIconMode("ascii"), "ascii");
  assert.equal(parseIconMode("nonsense"), "unicode");
});
