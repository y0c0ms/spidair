import { test } from "node:test";
import assert from "node:assert/strict";
import { visibleWidth } from "@earendil-works/pi-tui";
import { FrameEditor, slashCommand } from "./frame-editor.ts";
import { frameRow } from "./frame.ts";
import { renderFooter, type FooterInput, type Line } from "./format.ts";
import { glyphsFor } from "./icons.ts";

const plain = (line: Line) => line.map((s) => s.text).join("");

const input: FooterInput = {
  model: "claude-opus",
  thinking: "high",
  cwdLabel: "~/ops-folder12",
  git: { branch: "main", dirty: 7 },
  working: { frame: 5, elapsedMs: 33 * 60_000 },
  state: { state: "busy" },
  pulse: true,
  totals: { input: 12_345, output: 678, cacheRead: 40_000, cacheWrite: 5_000, cost: 1.5 },
  local: false,
  latest: { input: 1_000, cacheRead: 9_000, cacheWrite: 0 },
  context: { tokens: 420_000, window: 1_000_000, percent: 42 },
  timing: { ttftMs: 600, decodeTps: 38.46 },
  thinkingTokens: 3200,
};

const tui = { terminal: { rows: 40 }, requestRender() {} } as never;
const editorTheme = { borderColor: (s: string) => s } as never;
const keys = { matches: (data: string, name: string) => data === "\r" && name === "tui.input.submit" } as never;

function makeEditor(icons: "unicode" | "ascii", slash?: (c: { name: string; arg: string }, e: FrameEditor) => boolean) {
  const g = glyphsFor(icons);
  return new FrameEditor(tui, editorTheme, keys, {
    side: g.frameSide,
    borders: (w) => {
      const [top, bottom] = renderFooter(input, w, g);
      return [plain(top), plain(bottom)];
    },
    slash: slash as never,
  });
}

for (const icons of ["unicode", "ascii"] as const) {
  for (const width of [60, 80, 120, 200]) {
    test(`${icons} ${width} cols: one text row, every line exactly ${width} cells, frame closes`, () => {
      const editor = makeEditor(icons);
      editor.setText("one line of text");
      const lines = editor.render(width);
      assert.equal(lines.length, 3, lines.join("\n"));
      for (const line of lines) assert.equal(visibleWidth(line), width, JSON.stringify(line));
      assert.equal(lines[0], plain(renderFooter(input, width, glyphsFor(icons))[0]));
      assert.equal(lines[2], plain(renderFooter(input, width, glyphsFor(icons))[1]));
    });

    test(`${icons} ${width} cols: six wrapped rows, every line exactly ${width} cells, no overflow`, () => {
      const editor = makeEditor(icons);
      editor.setText(["first row", "second row", "third row", "fourth row", "fifth row", "sixth row"].join("\n"));
      const lines = editor.render(width);
      assert.equal(lines.length, 8, lines.join("\n"));
      for (const line of lines) assert.equal(visibleWidth(line), width, JSON.stringify(line));
      for (const row of lines.slice(1, 7)) assert.ok(row.startsWith(glyphsFor(icons).frameSide), row);
    });
  }
}

test("a long line wraps inside the frame and never overflows", () => {
  const editor = makeEditor("unicode");
  editor.setText("word ".repeat(80));
  const lines = editor.render(60);
  assert.ok(lines.length > 3, `wrapped to ${lines.length} lines`);
  for (const line of lines) assert.equal(visibleWidth(line), 60, JSON.stringify(line));
});

test("frameRow pads short text and cuts long text to the frame's inner width", () => {
  assert.equal(visibleWidth(frameRow("abc", 20, "│")), 20);
  assert.equal(frameRow("abc", 20, "│"), "│  abc" + " ".repeat(12) + " │");
  assert.equal(visibleWidth(frameRow("x".repeat(100), 20, "│")), 20);
});

test("slashCommand: /model and /login with an optional argument, nothing else", () => {
  assert.deepEqual(slashCommand("/model"), { name: "model", arg: "" });
  assert.deepEqual(slashCommand("/model  claude-opus "), { name: "model", arg: "claude-opus" });
  assert.deepEqual(slashCommand("/models"), { name: "model", arg: "" });
  assert.deepEqual(slashCommand("/models haiku"), { name: "model", arg: "haiku" });
  assert.deepEqual(slashCommand("/login anthropic"), { name: "login", arg: "anthropic" });
  assert.equal(slashCommand("/modelx"), undefined);
  assert.equal(slashCommand("/logout"), undefined);
  assert.equal(slashCommand("please /model"), undefined);
  assert.equal(slashCommand("hello"), undefined);
});

test("Enter on /model calls the slash hook, clears the prompt and does not submit", () => {
  const seen: string[] = [];
  const editor = makeEditor("unicode", (command) => {
    seen.push(`${command.name}:${command.arg}`);
    return true;
  });
  const submitted: string[] = [];
  editor.onSubmit = (text) => submitted.push(text);
  editor.setText("/model gpt");
  editor.handleInput("\r");
  assert.deepEqual(seen, ["model:gpt"]);
  assert.deepEqual(submitted, []);
  assert.equal(editor.getText(), "");
});

test("when the hook declines, the text is submitted normally", () => {
  const editor = makeEditor("unicode", () => false);
  const submitted: string[] = [];
  editor.onSubmit = (text) => submitted.push(text);
  editor.setText("/login");
  editor.handleInput("\r");
  assert.deepEqual(submitted, ["/login"]);
});

test("ordinary prompts reach the hook as no command at all", () => {
  let calls = 0;
  const editor = makeEditor("unicode", () => {
    calls++;
    return true;
  });
  const submitted: string[] = [];
  editor.onSubmit = (text) => submitted.push(text);
  editor.setText("hello there");
  editor.handleInput("\r");
  assert.equal(calls, 0);
  assert.deepEqual(submitted, ["hello there"]);
});

test("/switch is a slash command with an optional argument; other words are prompts", () => {
  assert.deepEqual(slashCommand("/switch"), { name: "switch", arg: "" });
  assert.deepEqual(slashCommand("/model foo"), { name: "model", arg: "foo" });
  assert.equal(slashCommand("/switcher"), undefined);
});

test("Pi's embedded Working label is not drawn in the frame top border", () => {
  const editor = makeEditor("unicode") as unknown as {
    setWorkingStatusIndicator(i: unknown): void;
    workingStatusIndicator?: unknown;
  };
  editor.setWorkingStatusIndicator({ renderInBorder: () => "Working" });
  assert.equal(editor.workingStatusIndicator, undefined, "the indicator is dropped, so nothing is embedded");
});

test("a pasted clipboard image path is inserted as [Image #1], never the path", async () => {
  const { mkdtempSync, writeFileSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const file = join(mkdtempSync(join(tmpdir(), "frame-paste-")), "pi-clipboard-test.png");
  writeFileSync(file, Buffer.from([0x89, 0x50, 0x4e, 0x47]));
  const editor = makeEditor("unicode") as unknown as { insertTextAtCursor(t: string): void; getText(): string };
  editor.insertTextAtCursor(file);
  assert.equal(editor.getText(), "[Image #1]");
  editor.insertTextAtCursor(" hello");
  assert.equal(editor.getText(), "[Image #1] hello");
});

test("only a left click on the top border reaches topBorderClick; hover and other buttons do not", () => {
  const hits: number[] = [];
  const ed = Object.create(FrameEditor.prototype) as FrameEditor;
  (ed as unknown as { options: unknown }).options = { topBorderClick: (x: number) => (hits.push(x), true) };
  const ev = (type: string, button: string) => ({ x: 100, y: 0, width: 120, type, button });
  try { ed.handleMouse(ev("move", "none")); } catch {}
  try { ed.handleMouse(ev("press", "left")); } catch {}
  try { ed.handleMouse(ev("click", "right")); } catch {}
  assert.deepEqual(hits, []);
  assert.deepEqual(ed.handleMouse(ev("click", "left")), { handled: true });
  assert.deepEqual(hits, [100]);
});
