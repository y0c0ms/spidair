// The editor records each paste for paste-file (extensions/_shared/paste-registry.ts), and a submit moves the set on.
import { test } from "node:test";
import assert from "node:assert/strict";
import { FrameEditor } from "./frame-editor.ts";
import { renderFooter, type FooterInput } from "./format.ts";
import { glyphsFor } from "./icons.ts";
import { clearPastes, takeSubmittedPastes } from "../_shared/paste-registry.ts";

const tui = { terminal: { rows: 40 }, requestRender() {} } as never;
const editorTheme = { borderColor: (s: string) => s } as never;
const keys = {
  matches: (data: string, name: string) => data === "\r" && name === "tui.input.submit",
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

function editorWith(slash?: () => boolean) {
  const g = glyphsFor("unicode");
  const editor = new FrameEditor(tui, editorTheme, keys, {
    side: g.frameSide,
    borders: (w) => {
      const [top, bottom] = renderFooter(input, w, g);
      return [top.map((s) => s.text).join(""), bottom.map((s) => s.text).join("")];
    },
    slash: slash ? () => slash() : undefined,
  });
  const forwarded: string[] = [];
  editor.onSubmit = (text) => forwarded.push(text);
  return { editor, forwarded };
}

// Pi's bracketed-paste path, as pi-tui calls it.
function paste(editor: FrameEditor, text: string): void {
  (editor as unknown as { handlePaste(pasted: string): void }).handlePaste(text);
}

const big = Array.from({ length: 30 }, (_, i) => `pasted row ${i + 1}`).join("\n");

test("a paste is recorded, and the submit forwards Pi's expanded text and hands the paste on", () => {
  clearPastes();
  const { editor, forwarded } = editorWith();
  paste(editor, big);
  editor.handleInput("\r");
  assert.equal(forwarded.length, 1);
  assert.equal(forwarded[0].includes("pasted row 30"), true, "Pi expands the paste marker before submit");
  assert.deepEqual(takeSubmittedPastes(), [big]);
});

test("a command the editor handles drops its pastes", () => {
  clearPastes();
  const { editor, forwarded } = editorWith(() => true);
  paste(editor, big);
  editor.setText("/model");
  editor.handleInput("\r");
  assert.deepEqual(forwarded, []);
  assert.deepEqual(takeSubmittedPastes(), []);
});

test("a paste from an earlier command does not reach a later prompt", () => {
  clearPastes();
  const { editor } = editorWith(() => true);
  paste(editor, big);
  editor.setText("/model");
  editor.handleInput("\r");
  const second = editorWith();
  second.editor.setText("hello");
  second.editor.handleInput("\r");
  assert.deepEqual(takeSubmittedPastes(), []);
});
