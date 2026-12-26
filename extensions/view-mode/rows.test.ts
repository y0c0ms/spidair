import { test } from "node:test";
import assert from "node:assert/strict";
import { callRows, formatDuration, headerRow, liveTailRows, outcomeOf, runningRow, shortPath, type Row } from "./modes.ts";
import { highlightShell } from "./shell.ts";

const plain = (rows: Row[]) => rows.map((r) => r.map((s) => s.text).join("")).join("\n");

test("shell highlighting marks commands, flags, strings, variables, operators and numbers", () => {
  const toks = highlightShell(`sleep 540; B=~/x; node $B/stats.mjs --json "a b" 2>/dev/null | cat`);
  const tone = (t: string) => toks.find((x) => x.text.trim() === t)?.tone;
  assert.equal(tone("sleep"), "syntaxFunction");
  assert.equal(tone("540"), "syntaxNumber");
  assert.equal(tone("B"), "syntaxVariable");
  assert.equal(tone("node"), "syntaxFunction");
  assert.equal(tone("$B"), "syntaxVariable");
  assert.equal(tone("--json"), "syntaxKeyword");
  assert.equal(tone('"a b"'), "syntaxString");
  assert.equal(tone("cat"), "syntaxFunction");
  assert.equal(toks.map((t) => t.text).join(""), `sleep 540; B=~/x; node $B/stats.mjs --json "a b" 2>/dev/null | cat`);
});

test("running: second line from 1s with the timeout budget bar and the esc hint", () => {
  assert.equal(runningRow({ timeout: 60 }, { frame: 0, elapsedMs: 500 }), undefined);
  assert.equal(plain([runningRow({ timeout: 580 }, { frame: 0, elapsedMs: 12_000 })!]), "  running 12s / 9m40s ▰▱▱▱▱▱▱▱▱▱  · esc to interrupt");
  assert.equal(plain([runningRow({}, { frame: 0, elapsedMs: 75_000 })!]), "  running 1m15s  · esc to interrupt");
  const rows = callRows("work", "bash", { command: "go test ./..." }, "running", false, { frame: 1, elapsedMs: 3000 });
  assert.equal(rows.length, 2);
  assert.equal(rows[0][0].text, "⠙");
});

test("finished: duration from 1s, interrupted in yellow, timed out in red", () => {
  assert.equal(plain([headerRow("bash", { command: "ls" }, "ok", false, undefined, { durationMs: 400 })]), "● bash  $ ls");
  assert.equal(plain([headerRow("bash", { command: "go test" }, "ok", false, undefined, { durationMs: 4400 })]), "● bash  $ go test  4.4s");
  const intr = headerRow("bash", { command: "sleep 9" }, "error", false, undefined, { durationMs: 133_000, outcome: "interrupted" });
  assert.match(plain([intr]), /interrupted after 2m13s$/);
  assert.equal(intr[0].tone, "warning");
  assert.equal(intr.at(-1)!.tone, "warning");
  const to = headerRow("bash", { command: "x" }, "error", false, undefined, { durationMs: 180_000, outcome: "timeout" });
  assert.match(plain([to]), /timed out after 3m00s$/);
  assert.equal(to.at(-1)!.tone, "error");
  assert.equal(formatDuration(65_000), "1m05s");
  assert.equal(outcomeOf(true, "partial\n\nCommand aborted"), "interrupted");
  assert.equal(outcomeOf(true, "Command timed out after 30 seconds"), "timeout");
  assert.equal(outcomeOf(true, "exit 1"), undefined);
});

test("short headers for read, edit, grep, find and ls, paths relative to cwd", () => {
  const cwd = "C:\\Users\\me\\proj";
  assert.equal(shortPath("C:/Users/me/proj/src/a.ts", cwd), "src/a.ts");
  assert.equal(shortPath("D:/other/a.ts", cwd), "D:/other/a.ts");
  assert.equal(plain([headerRow("read", { path: "C:/Users/me/proj/src/a.ts", offset: 120, limit: 56 }, "ok", false, undefined, { cwd })]), "● read  src/a.ts:120-175");
  assert.equal(plain([headerRow("edit", { path: "src/a.ts", edits: [] }, "ok", false, undefined, { diffStat: { added: 42, removed: 6 } })]), "● edit  src/a.ts  +42 -6");
  assert.equal(plain([headerRow("grep", { pattern: "alt+q", path: "extensions/" }, "ok")]), '● grep  "alt+q" in extensions/');
  assert.equal(plain([headerRow("ls", {}, "ok")]), "● ls  .");
  assert.equal(plain([headerRow("custom_tool", { a: 1 }, "ok")]), "● custom_tool a=1");
});

test("live tail: last 3 non-empty lines, no gutter", () => {
  assert.equal(plain(liveTailRows("a\nb\n\nc\nd\n")), "  b\n  c\n  d");
});
