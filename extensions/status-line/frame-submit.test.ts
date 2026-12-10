// Where a submit goes. Enter, with or without the autocomplete popup, and ctrl+l. The real path is in
// pi-tui editor.js: Enter -> submitValue() -> this.onSubmit(text). With the popup open, Enter first applies the
// pick ("/login" -> "/login "), then falls through to the same submitValue().
import { test } from "node:test";
import assert from "node:assert/strict";
import { FrameEditor } from "./frame-editor.ts";
import { renderFooter, type FooterInput } from "./format.ts";
import { glyphsFor } from "./icons.ts";

const tui = { terminal: { rows: 40 }, requestRender() {} } as never;
const editorTheme = { borderColor: (s: string) => s } as never;
const keys = {
  matches: (data: string, name: string) =>
    (data === "\r" && name === "tui.input.submit") || (data === "\x0c" && name === "app.model.select"),
} as never;

const input: FooterInput = {
  model: "m",
  cwdLabel: "~",
  git: { dirty: 0 },
  pulse: false,
  totals: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, cost: 0 },
  local: false,
  context: { tokens: null, window: 0, percent: null },
};

function editorWith(opts: { slash?: (text: string) => boolean; models?: () => void }) {
  const g = glyphsFor("unicode");
  const editor = new FrameEditor(tui, editorTheme, keys, {
    side: g.frameSide,
    borders: (w) => {
      const [top, bottom] = renderFooter(input, w, g);
      return [top.map((s) => s.text).join(""), bottom.map((s) => s.text).join("")];
    },
    slash: opts.slash ? (command) => opts.slash?.(`${command.name}:${command.arg}`) ?? false : undefined,
    models: opts.models ? () => opts.models?.() : undefined,
  });
  const forwarded: string[] = [];
  editor.onSubmit = (text) => forwarded.push(text);
  return { editor, forwarded };
}

test("Enter on a typed /model goes to our panel, never to Pi's handler", () => {
  const seen: string[] = [];
  const { editor, forwarded } = editorWith({ slash: (t) => (seen.push(t), true) });
  editor.setText("/model");
  editor.handleInput("\r");
  assert.deepEqual(seen, ["model:"]);
  assert.deepEqual(forwarded, []);
});

test("Enter after an autocomplete pick (/login with its trailing space) goes to our panel", () => {
  const seen: string[] = [];
  const { editor, forwarded } = editorWith({ slash: (t) => (seen.push(t), true) });
  editor.setText("/login ");
  editor.handleInput("\r");
  assert.deepEqual(seen, ["login:"]);
  assert.deepEqual(forwarded, []);
});

test("a command the panel declines is forwarded to Pi unchanged", () => {
  const { editor, forwarded } = editorWith({ slash: () => false });
  editor.setText("/login anthropic");
  editor.handleInput("\r");
  assert.deepEqual(forwarded, ["/login anthropic"]);
});

test("ctrl+l opens the models panel instead of Pi's selector", () => {
  let opened = 0;
  const { editor, forwarded } = editorWith({ models: () => (opened += 1) });
  editor.handleInput("\x0c");
  assert.equal(opened, 1);
  assert.deepEqual(forwarded, []);
});

test("the builtInSubmit handler is the one the host assigned, and sees the text as typed", () => {
  const g = glyphsFor("unicode");
  const editor = new FrameEditor(tui, editorTheme, keys, {
    side: g.frameSide,
    borders: () => ["", ""],
  });
  const received: string[] = [];
  editor.onSubmit = (text) => received.push(text);
  assert.equal(typeof editor.onSubmit, "function", "Pi's editor sees a submit handler");
  editor.setText("hello");
  editor.handleInput("\r");
  assert.deepEqual(received, ["hello"]);
});
