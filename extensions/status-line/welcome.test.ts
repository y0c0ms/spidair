import { test } from "node:test";
import assert from "node:assert/strict";
import { welcomeLines, WELCOME_MS } from "./welcome.ts";
import { lineWidth } from "./format.ts";

const info = { version: "1.6.0", model: "claude-haiku-5-5", extensions: 31, contextFiles: 1 };
const plain = (t: number, w = 100) => welcomeLines(t, w, info).map((l) => l.map((s) => s.text).join(""));

test("the spider starts at the top on its thread and lands in the web centre", () => {
  const start = plain(0);
  assert.ok(start[0].includes("(●)"));
  const end = plain(WELCOME_MS);
  const row = end.findIndex((l) => l.includes("(●)"));
  assert.equal(row, 5, "centre row of the web");
  assert.ok(end[0].includes("│"), "thread above");
});

test("the final frame shows the wordmark, facts and hints, and is static", () => {
  const a = plain(WELCOME_MS).join("\n");
  assert.equal(a, plain(WELCOME_MS + 5000).join("\n"));
  for (const s of ["s p i d a i r", "v1.6.0", "claude-haiku-5-5", "31 extensions", "1 context file", "esc interrupt"]) assert.ok(a.includes(s), s);
});

test("plural and width cut", () => {
  const one = welcomeLines(WELCOME_MS, 100, { ...info, extensions: 1, contextFiles: 0 }).map((l) => l.map((s) => s.text).join("")).join("\n");
  assert.ok(one.includes("1 extension  ·  0 context files"));
  for (const l of welcomeLines(WELCOME_MS, 60, info)) assert.ok(lineWidth(l) <= 60);
});
