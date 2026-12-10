import { test } from "node:test";
import assert from "node:assert/strict";
import { decodeControlEscapes, escapeControlChars, resolveOldText } from "./escape.ts";

test("read's form: C0 controls except tab and newline, and DEL, become \\xNN; other text is unchanged", () => {
  assert.equal(escapeControlChars("\x1b[31mred\x1b[0m\ttab\r\nnext\x7f\x00\x1f"), "\\x1b[31mred\\x1b[0m\ttab\\x0d\nnext\\x7f\\x00\\x1f");
  assert.equal(escapeControlChars("plain ünïcode, \\x1b literal, 日本\n"), "plain ünïcode, \\x1b literal, 日本\n");
});

test("decoding reverses the escapes for control characters only", () => {
  assert.equal(decodeControlEscapes("\\x1b[31m\\x0d\\x7f"), "\x1b[31m\r\x7f");
  assert.equal(decodeControlEscapes("\\x09\\x0a\\x41"), "\\x09\\x0a\\x41", "tab, newline and printable hex stay as written");
  assert.equal(decodeControlEscapes(escapeControlChars("a\x1b\x07b\x0c")), "a\x1b\x07b\x0c");
});

test("oldText that matches the file as written is used as it is", () => {
  const content = "print('\\x1b[31m')\n";
  assert.equal(resolveOldText(content, "'\\x1b[31m'", "oldText"), "'\\x1b[31m'");
});

test("oldText with \\xNN that matches nothing as written is decoded when that matches exactly once", () => {
  const content = "const red = '\x1b[31m';\nconst reset = '\x1b[0m';\n";
  assert.equal(resolveOldText(content, "'\\x1b[31m'", "oldText"), "'\x1b[31m'");
});

test("line endings are compared as edit compares them: a decoded \\x0d\\n matches an LF file", () => {
  assert.equal(resolveOldText("one\ntwo\n", "one\\x0d\ntwo", "oldText"), "one\r\ntwo");
});

test("an escaped oldText matching more than once is refused, naming the field", () => {
  const content = "a\x1b[31m\nb\x1b[31m\n";
  assert.throws(() => resolveOldText(content, "\\x1b[31m", "edits[1].oldText"), /^Error: edits\[1\]\.oldText has no exact match in the file\. .*occurs 2 times, and it must be unique/);
});

test("an oldText with no match, escaped or not, is left for Pi to report", () => {
  assert.equal(resolveOldText("abc\n", "\\x1b[31m", "oldText"), "\\x1b[31m");
  assert.equal(resolveOldText("abc\n", "xyz", "oldText"), "xyz");
});
