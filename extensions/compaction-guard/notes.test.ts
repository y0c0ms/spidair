import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { buildNotes, listItems, NOTES_HEADER, NOTES_LIMIT } from "./notes.ts";

// fixtures/session.jsonl: a Pi session (v3 entries). Turn 1 plans a port move with a numbered list and a todo list, then
// decides; turn 2 edits and updates the todo list (one errored assistant reply); turn 3 ("now the retry client", e14) is kept.
const fixtureEntries = (): Array<Record<string, unknown>> =>
  readFileSync(new URL("./fixtures/session.jsonl", import.meta.url), "utf8")
    .split("\n")
    .filter(Boolean)
    .map((l) => JSON.parse(l))
    .filter((e) => e.type !== "session");
const FIXTURE_FIRST_KEPT = "e14";

test("the notes carry the latest todo list verbatim and the assistant's decisions, newest turn first", () => {
  const notes = buildNotes(fixtureEntries(), FIXTURE_FIRST_KEPT);
  assert.ok(notes.startsWith(`${NOTES_HEADER}\n`));
  assert.ok(
    notes.includes("Todo list (latest state):\n[x] #1 Read server config\n[x] #2 Bind to 8447\n[~] #3 Update retry client\n[ ] #4 Run tests"),
    notes,
  );
  const turn2 = notes.indexOf("- Server bound to 8447 and fails fast when the port is taken. Next: retry client, then tests.");
  const turn1 = notes.indexOf("- Decision: bind strictly to 8447 and fail fast if the port is taken, no fallback port.");
  assert.ok(turn2 > 0 && turn1 > turn2, "newest turn first");
  for (const item of ["Keep PORT env override for tests only", "Do not touch the Docker compose file", "Read the server config", "Change the bind port to 8447", "Run the tests"]) {
    assert.ok(notes.includes(`  - ${item}`), `keeps list item: ${item}`);
  }
  assert.equal(notes.split("Keep PORT env override for tests only").length, 2, "deduped (also said in an errored reply)");
  assert.doesNotMatch(notes, /private reasoning/, "thinking is not kept");
  assert.doesNotMatch(notes, /this list line is code/, "list lines inside code fences are not kept");
  assert.doesNotMatch(notes, /The server now binds/, "errored replies are not kept");
  assert.doesNotMatch(notes, /Backoff stays at 3 tries/, "the kept tail is still in context and is not repeated");
  assert.ok(notes.length <= NOTES_LIMIT);
});

test("the notes are deterministic", () => {
  assert.equal(buildNotes(fixtureEntries(), FIXTURE_FIRST_KEPT), buildNotes(fixtureEntries(), FIXTURE_FIRST_KEPT));
});

test("nothing to note gives an empty string", () => {
  assert.equal(buildNotes([]), "");
  assert.equal(buildNotes([{ type: "message", id: "a", message: { role: "user", content: "hi" } }]), "");
});

test("many turns stay under NOTES_LIMIT and the newest are kept", () => {
  const entries: unknown[] = [];
  for (let i = 0; i < 300; i++) {
    entries.push({ type: "message", id: `u${i}`, message: { role: "user", content: `request ${i}` } });
    entries.push({
      type: "message",
      id: `a${i}`,
      message: { role: "assistant", stopReason: "stop", content: [{ type: "text", text: `Conclusion ${i}: ${"detail ".repeat(60)}\n- item ${i}a\n- item ${i}b` }] },
    });
  }
  const notes = buildNotes(entries);
  assert.ok(notes.length <= NOTES_LIMIT, `length ${notes.length}`);
  assert.match(notes, /- Conclusion 299: /);
  assert.match(notes, /  - item 299a/);
  assert.doesNotMatch(notes, /Conclusion 0: /);
});

test("a long todo list is cut at item boundaries and counted", () => {
  const items = Array.from({ length: 60 }, (_, i) => ({ id: i + 1, text: `step number ${i + 1} of the long plan`, status: "pending" }));
  const notes = buildNotes([{ type: "message", id: "r", message: { role: "toolResult", toolName: "todo", details: { state: { items, nextId: 61 } } } }]);
  assert.match(notes, /\[ \] #1 step number 1 of the long plan/);
  assert.match(notes, /\(\+\d+ more items\)/);
  assert.ok(notes.length <= NOTES_LIMIT);
});

test("list items: bullets and numbered steps, bold stripped, code fences skipped", () => {
  assert.deepEqual(listItems("Intro\n- **a**\n* b\n2) c\n10. d\n```\n- no\n```\nplain"), ["a", "b", "c", "d"]);
});
