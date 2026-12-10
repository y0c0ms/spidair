// The extension on Pi's own read and edit tools: the read output a model sees, and an edit whose oldText is copied from it.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createEditToolDefinition, createReadToolDefinition, type ExtensionAPI } from "@earendil-works/pi-coding-agent";
import controlChars from "./index.ts";

type Handler = (event: any, ctx: { cwd: string }) => any;

function fakePi() {
  const handlers = new Map<string, Handler[]>();
  const pi = {
    on(name: string, fn: Handler) {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
  };
  controlChars(pi as unknown as ExtensionAPI);
  return {
    // Runs the handlers of one event in order, as Pi does, and returns the first block or the last patch.
    async emit(name: string, event: object, cwd: string) {
      let patch: any;
      for (const fn of handlers.get(name) ?? []) {
        const r = await fn(event, { cwd });
        if (r?.block) return r;
        if (r) patch = { ...patch, ...r };
      }
      return patch;
    },
  };
}

const ctxOf = (cwd: string) => ({ cwd, signal: undefined, hasUI: false }) as never;

function scratchFile(text: string, name = "file.txt"): { dir: string; file: string } {
  const dir = mkdtempSync(join(tmpdir(), "control-chars-"));
  const file = join(dir, name);
  writeFileSync(file, text);
  return { dir, file };
}

// Pi's read tool, then the extension's tool_result patch, as the model receives it.
async function readAsModel(pi: ReturnType<typeof fakePi>, dir: string, name: string) {
  const read = createReadToolDefinition(dir);
  const result = await read.execute("read-1", { path: name }, undefined, undefined, ctxOf(dir) as never);
  const patch = await pi.emit("tool_result", { type: "tool_result", toolName: "read", toolCallId: "read-1", input: { path: name }, content: result.content, structuredContent: result.structuredContent, isError: false }, dir);
  return { content: patch.content, structuredContent: patch.structuredContent };
}

test("read shows ESC and the other control characters as \\xNN, and keeps tab and newline", async () => {
  const { dir } = scratchFile("");
  writeFileSync(join(dir, "colors.txt"), "\x1b[31mred\x1b[0m\ttab\r\nbell\x07 del\x7f\nplain\n");
  const pi = fakePi();
  const shown = await readAsModel(pi, dir, "colors.txt");
  assert.equal(shown.content[0].text, "\\x1b[31mred\\x1b[0m\ttab\\x0d\nbell\\x07 del\\x7f\nplain\n");
  assert.equal(shown.structuredContent, shown.content[0].text, "the structured form matches the text");
  assert.doesNotMatch(shown.content[0].text, /[\x00-\x08\x0b-\x1f\x7f]/, "no raw control character reaches the model");
});

test("read leaves a file without control characters unchanged", async () => {
  const { dir } = scratchFile("plain text\n", "plain.txt");
  const pi = fakePi();
  const shown = await readAsModel(pi, dir, "plain.txt");
  assert.equal(shown.content[0].text, "plain text\n");
});

test("edit accepts the oldText copied from read's output, and writes the raw text", async () => {
  const { dir, file } = scratchFile("");
  writeFileSync(file, "const red = '\x1b[31m';\nconst reset = '\x1b[0m';\n");
  const pi = fakePi();
  const shown = await readAsModel(pi, dir, "file.txt");
  const copied = shown.content[0].text.split("\n")[0].slice("const red = '".length, -"';".length);
  assert.equal(copied, "\\x1b[31m");
  const input = { path: "file.txt", edits: [{ oldText: "'" + copied + "';", newText: "'\x1b[32m';" }] };
  const blocked = await pi.emit("tool_call", { type: "tool_call", toolName: "edit", toolCallId: "edit-1", input }, dir);
  assert.equal(blocked, undefined);
  await createEditToolDefinition(dir).execute("edit-1", input as never, undefined, undefined, ctxOf(dir) as never);
  assert.equal(readFileSync(file, "utf8"), "const red = '\x1b[32m';\nconst reset = '\x1b[0m';\n");
});

test("edit refuses an escaped oldText that matches more than once, and the file is not changed", async () => {
  const text = "a \x1b[31mX\nb \x1b[31mX\n";
  const { dir, file } = scratchFile(text);
  const pi = fakePi();
  const input = { path: "file.txt", edits: [{ oldText: "\\x1b[31mX", newText: "Y" }] };
  const blocked = await pi.emit("tool_call", { type: "tool_call", toolName: "edit", toolCallId: "edit-2", input }, dir);
  assert.equal(blocked.block, true);
  assert.match(blocked.reason, /^oldText has no exact match in the file\. .*occurs 2 times, and it must be unique/);
  assert.equal(readFileSync(file, "utf8"), text);
});

test("edit with two edits names the failing edit in the refusal", async () => {
  const { dir } = scratchFile("one\x1b\ntwo\x1b\n");
  const pi = fakePi();
  const input = { path: "file.txt", edits: [{ oldText: "one", newText: "1" }, { oldText: "\\x1b", newText: "E" }] };
  const blocked = await pi.emit("tool_call", { type: "tool_call", toolName: "edit", toolCallId: "edit-3", input }, dir);
  assert.match(blocked.reason, /^edits\[1\]\.oldText has no exact match/);
});

test("an oldText the file holds as written (a literal backslash sequence) is not rewritten", async () => {
  const { dir } = scratchFile("color = '\\x1b[31m'\n");
  const pi = fakePi();
  const input = { path: "file.txt", edits: [{ oldText: "'\\x1b[31m'", newText: "'\\x1b[32m'" }] };
  assert.equal(await pi.emit("tool_call", { type: "tool_call", toolName: "edit", toolCallId: "edit-4", input }, dir), undefined);
  assert.equal(input.edits[0].oldText, "'\\x1b[31m'");
});

test("a missing file is left to edit to report", async () => {
  const { dir } = scratchFile("");
  const pi = fakePi();
  const input = { path: "missing.txt", edits: [{ oldText: "\\x1b", newText: "" }] };
  assert.equal(await pi.emit("tool_call", { type: "tool_call", toolName: "edit", toolCallId: "edit-5", input }, dir), undefined);
  assert.equal(input.edits[0].oldText, "\\x1b");
});
