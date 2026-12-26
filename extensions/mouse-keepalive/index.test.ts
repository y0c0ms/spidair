import assert from "node:assert/strict";
import { test } from "node:test";
import mouseKeepalive, { mouseSequence, reassertMouse } from "./index.ts";

const ESC = String.fromCharCode(27);

test("the enable sequence matches Pi's: all-motion normally, button-motion under a multiplexer", () => {
  assert.equal(mouseSequence({}), ["1000", "1002", "1003", "1004", "1006"].map((m) => `${ESC}[?${m}h`).join(""));
  assert.ok(!mouseSequence({ TMUX: "/tmp/x" }).includes("1003h"));
  assert.ok(!mouseSequence({ TERM: "screen-256color" }).includes("1003h"));
});

test("re-asserts only while Pi has mouse tracking on in the alt screen", () => {
  const writes: string[] = [];
  const terminal = { write: (s: string) => writes.push(s) };
  assert.equal(reassertMouse(undefined, "X"), false);
  assert.equal(reassertMouse({ altScreenActive: false, mouseEnabled: true, terminal }, "X"), false);
  assert.equal(reassertMouse({ altScreenActive: true, mouseEnabled: false, terminal }, "X"), false);
  assert.equal(reassertMouse({ altScreenActive: true, mouseEnabled: true, terminal }, "X"), true);
  assert.deepEqual(writes, ["X"]);
});

test("after a tool run, an agent run and a focus-in the sequence is written again", async () => {
  const handlers: Record<string, Function> = {};
  const writes: string[] = [];
  let input: ((d: string) => unknown) | undefined;
  const pi = { on: (name: string, fn: Function) => (handlers[name] = fn) };
  mouseKeepalive(pi as never);
  const tui = { altScreenActive: true, mouseEnabled: true, terminal: { write: (s: string) => writes.push(s) } };
  const ctx = {
    hasUI: true,
    ui: {
      setWidget: (_k: string, f?: (t: unknown) => { render(): string[] }) => f && assert.deepEqual(f(tui).render(), []),
      onTerminalInput: (fn: (d: string) => unknown) => ((input = fn), () => (input = undefined)),
    },
  };
  handlers.session_start({}, ctx);
  handlers.tool_execution_end({});
  handlers.agent_end({});
  assert.equal(input?.(`${ESC}[I`), undefined, "the focus event is not consumed");
  await new Promise((r) => setTimeout(r, 5));
  assert.equal(writes.length, 3);
  handlers.session_shutdown({});
  assert.equal(input, undefined);
  handlers.tool_execution_end({});
  assert.equal(writes.length, 3, "nothing after shutdown");
});
