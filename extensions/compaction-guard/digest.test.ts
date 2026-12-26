import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { DIGEST_LIMIT, digestMessages, type DroppedMessages } from "./digest.ts";

// Messages in Pi's shapes: a user text, an assistant turn with tool calls, and a tool result.
const user = (text: string) => ({ role: "user", content: [{ type: "text", text }], timestamp: 0 });
const assistant = (...calls: string[]) => ({
  role: "assistant",
  content: [{ type: "text", text: "working" }, ...calls.map((name, i) => ({ type: "toolCall", id: `t${i}`, name, arguments: {} }))],
  timestamp: 0,
});
const dropped = (...messages: unknown[]) => messages as unknown as DroppedMessages;

test("the summary counts what was dropped, lists the user requests and the tools, and says no model wrote it", () => {
  const result = (id: string, toolName: string) => ({ role: "toolResult", toolCallId: id, toolName, content: [{ type: "text", text: "out" }], isError: false, timestamp: 0 });
  const text = digestMessages(
    dropped(user("fix the parser"), assistant("read", "edit", "read"), result("t0", "read"), result("t1", "edit"), result("t2", "read"), user("now the tests")),
  );
  assert.match(text, /^Compacted without a model: 6 earlier messages were dropped \(2 user requests, 3 tool results\)\./);
  assert.match(text, /User requests, oldest first:\n- fix the parser\n- now the tests/);
  assert.match(text, /Tools used: read x2, edit x1\./);
});

test("the summary is deterministic: the same messages give the same text", () => {
  const messages = dropped(user("a"), assistant("bash"), user("b"));
  assert.equal(digestMessages(messages), digestMessages(messages));
});

test("long requests are cut to one bounded line, and the total is bounded", () => {
  const long = "x".repeat(5000);
  const many = Array.from({ length: 200 }, (_, i) => user(`request ${i} ${long}`));
  const text = digestMessages(dropped(...many));
  assert.ok(text.length <= DIGEST_LIMIT, `length ${text.length}`);
  assert.ok(!text.includes(long), "a single long request is not copied whole");
  assert.match(text, /- request 199 /, "the newest requests are kept");
  assert.doesNotMatch(text, /- request 0 /, "the oldest are dropped first");
});

test("an earlier summary is carried in, cut to a short line", () => {
  const text = digestMessages(dropped(user("next")), "older work ".repeat(100));
  assert.match(text, /Earlier summary: older work/);
  assert.ok(text.split("\n").find((l) => l.startsWith("Earlier summary:"))!.length <= 620);
});

test("no messages still gives a valid summary", () => {
  assert.equal(digestMessages(dropped()), "Compacted without a model: 0 earlier messages were dropped (0 user requests, 0 tool results).");
});

test("files touched (read vs edit) and last bash command + outcome are preserved deterministically", () => {
  const msgs = dropped(
    user("bind strictly to port 8447"),
    { role: "assistant", content: [{ type: "toolCall", id: "1", name: "read", arguments: { path: "src/server.ts" } }], timestamp: 0 },
    { role: "toolResult", toolCallId: "1", toolName: "read", content: [{ type: "text", text: "PORT=3000" }], isError: false, timestamp: 0 },
    { role: "assistant", content: [{ type: "toolCall", id: "2", name: "edit", arguments: { path: "src/retry.ts" } }], timestamp: 0 },
    { role: "toolResult", toolCallId: "2", toolName: "edit", content: [{ type: "text", text: "ok" }], isError: false, timestamp: 0 },
    { role: "assistant", content: [{ type: "toolCall", id: "3", name: "bash", arguments: { command: "npm test" } }], timestamp: 0 },
    { role: "toolResult", toolCallId: "3", toolName: "bash", content: [{ type: "text", text: "6 passing (120ms)" }], isError: false, timestamp: 0 },
  );
  const text = digestMessages(msgs);
  assert.match(text, /Files touched: src\/server\.ts \(read\), src\/retry\.ts \(edit\)\./);
  assert.match(text, /Last command: npm test -> 6 passing \(120ms\)/);
});

// fixtures/cancelled-turn.jsonl: a Pi session. Turn 1 reads a file and runs a test (both answered). Turn 2 ends in three tool
// calls with no toolResult (a write, a bash, a read) when the user message "Stop." arrives: the turn was cancelled.
const cancelledTurn = (): DroppedMessages =>
  readFileSync(new URL("./fixtures/cancelled-turn.jsonl", import.meta.url), "utf8")
    .split("\n")
    .filter(Boolean)
    .map((l) => JSON.parse(l))
    .filter((e) => e.type === "message")
    .map((e) => e.message) as unknown as DroppedMessages;

test("a cancelled turn: the calls with no result are listed as cancelled, and only answered calls count as done", () => {
  assert.equal(
    digestMessages(cancelledTurn()),
    [
      "Compacted without a model: 6 earlier messages were dropped (2 user requests, 2 tool results).",
      "User requests, oldest first:",
      "- Move the retry client to the new port and run the tests.",
      "- Stop. Do not change anything, just tell me where you are.",
      "Files touched: src/retry.ts (read).",
      'Cancelled with no result (not done): write src/retry.ts, bash "npm run build", read src/server.ts.',
      "Last command: npm test -> 1 failing: retry.test.ts",
      "Tools used: bash x1, read x1.",
    ].join("\n"),
  );
});

test("a cancelled write is not in the summary as done", () => {
  const text = digestMessages(cancelledTurn());
  assert.doesNotMatch(text, /Files touched: .*write/, "the write has no result, so the file is not touched by a write");
  assert.doesNotMatch(text, /src\/retry\.ts \(.*write/);
  assert.doesNotMatch(text, /Tools used: .*write/);
  assert.match(text, /Cancelled with no result \(not done\): write src\/retry\.ts/);
});

test("a cancelled bash does not replace the last command and its outcome", () => {
  assert.match(digestMessages(cancelledTurn()), /Last command: npm test -> 1 failing: retry\.test\.ts\n/);
});

test("a turn with no results at all: nothing is done, every call is cancelled", () => {
  const text = digestMessages(dropped(user("write it"), assistant("write")));
  assert.doesNotMatch(text, /Files touched|Tools used|Last command/);
  assert.match(text, /Cancelled with no result \(not done\): write\.$/m);
});

test("many cancelled calls are capped in the summary and counted", () => {
  const calls = Array.from({ length: 20 }, (_, i) => ({ type: "toolCall", id: `w${i}`, name: "write", arguments: { path: `src/f${i}.ts` } }));
  const text = digestMessages(dropped({ role: "assistant", content: calls, timestamp: 0 }));
  assert.match(text, /Cancelled with no result \(not done\): write src\/f5\.ts, .*write src\/f19\.ts \(5 earlier omitted\)\.$/m);
  assert.doesNotMatch(text, /src\/f4\.ts/);
});
