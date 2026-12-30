// The child-only test-scope guard: a bash call that runs a whole suite is not blocked, and its result gets the note.
// Other tools, filtered runs and calls with no suite run get their result back unchanged.
import { test } from "node:test";
import assert from "node:assert/strict";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import testScopeGuard from "./index.ts";

type Handler = (event: any) => any;

function fakePi() {
  const handlers = new Map<string, Handler[]>();
  const pi = {
    on(name: string, fn: Handler) {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
  } as unknown as ExtensionAPI;
  // Runs the handlers of one event in load order, the way Pi chains them. A tool_result patch is merged in.
  const fire = (name: string, event: any) => {
    let out: any;
    for (const fn of handlers.get(name) ?? []) {
      const r = fn(event);
      if (r !== undefined) out = r;
    }
    return out;
  };
  return { pi, fire };
}

const bashCall = (id: string, command: string) => ({ toolName: "bash", toolCallId: id, input: { command } });
const bashResult = (id: string, text: string) => ({ toolName: "bash", toolCallId: id, content: [{ type: "text", text }] });

test("npm test is not blocked: tool_call returns nothing", () => {
  const { pi, fire } = fakePi();
  testScopeGuard(pi);
  assert.equal(fire("tool_call", bashCall("t1", "npm test")), undefined);
});

test("an unfiltered suite run gets the note appended to its result, after the original text", () => {
  const { pi, fire } = fakePi();
  testScopeGuard(pi);
  fire("tool_call", bashCall("t1", "npx vitest run"));
  const patch = fire("tool_result", bashResult("t1", "12 passed"));
  assert.equal(patch.content.length, 2);
  assert.deepEqual(patch.content[0], { type: "text", text: "12 passed" });
  assert.equal(patch.content[1].type, "text");
  assert.match(patch.content[1].text, /ran "vitest" with no file, name or pattern/);
  assert.match(patch.content[1].text, /npx vitest run path\/to\/file\.test\.ts/);
  assert.equal(patch.isError, undefined, "the note does not change the error flag");
});

test("each unfiltered form gets the note: npm test, jest, cargo test, pytest, go test ./...", () => {
  const { pi, fire } = fakePi();
  testScopeGuard(pi);
  const commands: Array<[string, string]> = [
    ["npm test", "npm test"],
    ["jest", "npx jest"],
    ["cargo test", "cargo test"],
    ["pytest", "pytest -q"],
    ["go test ./...", "go test ./..."],
  ];
  for (const [form, command] of commands) {
    fire("tool_call", bashCall(form, command));
    const patch = fire("tool_result", bashResult(form, "ok"));
    assert.match(patch.content[1].text, new RegExp(`ran "${form.replace(/[./]/g, "\\$&")}"`), command);
  }
});

test("a filtered run of the same tools gets no note", () => {
  const { pi, fire } = fakePi();
  testScopeGuard(pi);
  const commands: Array<[string, string]> = [
    ["v", "npx vitest run src/a.test.ts"],
    ["j", "npx jest -t 'adds two'"],
    ["c", "cargo test parses_empty"],
    ["p", "pytest tests/test_auth.py"],
    ["g", "go test -run TestLogin ./..."],
  ];
  for (const [id, command] of commands) {
    fire("tool_call", bashCall(id, command));
    assert.equal(fire("tool_result", bashResult(id, "ok")), undefined, command);
  }
});

test("a call that is not a suite run, or not bash, gets no note", () => {
  const { pi, fire } = fakePi();
  testScopeGuard(pi);
  fire("tool_call", bashCall("g", "git status"));
  assert.equal(fire("tool_result", bashResult("g", "clean")), undefined);
  fire("tool_call", { toolName: "read", toolCallId: "r", input: { path: "npm test" } });
  assert.equal(fire("tool_result", { toolName: "read", toolCallId: "r", content: [] }), undefined);
});

test("the note is added once: a second result with the same id is left alone", () => {
  const { pi, fire } = fakePi();
  testScopeGuard(pi);
  fire("tool_call", bashCall("t1", "npm test"));
  assert.ok(fire("tool_result", bashResult("t1", "ok")));
  assert.equal(fire("tool_result", bashResult("t1", "ok")), undefined);
});
