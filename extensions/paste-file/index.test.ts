// The paste-file input hook with a fake pi and ctx: the dialog, the file written, the reference line that replaces the block.
import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { isAbsolute, join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import pasteFile from "./index.ts";
import { clearPastes, recordPaste, submitPastes } from "../_shared/paste-registry.ts";

type Handler = (event: any, ctx: any) => any;

function loadExtension() {
  const handlers = new Map<string, Handler>();
  pasteFile({ on: (name: string, fn: Handler) => handlers.set(name, fn) } as unknown as ExtensionAPI);
  return { input: handlers.get("input") as Handler, sessionStart: handlers.get("session_start") as Handler };
}

function block(lines: number, tag = "log"): string {
  return Array.from({ length: lines }, (_, i) => `${tag} line ${i + 1}`).join("\n");
}

// A fake ctx. `answer` is what ui.select returns (undefined is a cancel or away mode).
function fakeCtx(opts: { sessionDir: string; answer?: string }) {
  const dialogs: { title: string; options: string[] }[] = [];
  const notices: { message: string; level: string }[] = [];
  const ctx = {
    hasUI: true,
    ui: {
      select: async (title: string, options: string[]) => {
        dialogs.push({ title, options });
        return opts.answer;
      },
      notify: (message: string, level: string) => notices.push({ message, level }),
    },
    sessionManager: { getSessionDir: () => opts.sessionDir },
  };
  return { ctx, dialogs, notices };
}

// Pi's paste then submit: the editor records the paste, the submit moves it to the input handler.
function pasteAndSubmit(pasted: string[]): void {
  for (const text of pasted) recordPaste(text);
  submitPastes();
}

function setConfig(namespace: Record<string, unknown> | undefined): void {
  const dir = mkdtempSync(join(tmpdir(), "paste-file-config-"));
  const file = join(dir, "config.json");
  writeFileSync(file, JSON.stringify(namespace === undefined ? {} : { "paste-file": namespace }));
  process.env.SPIDAIR_CONFIG = file;
}

function scratchSessionDir(): string {
  return mkdtempSync(join(tmpdir(), "paste-file-session-"));
}

const interactive = (text: string) => ({ type: "input", text, source: "interactive" });

test("below the threshold the prompt is untouched and no dialog opens", async () => {
  clearPastes();
  setConfig(undefined);
  const { input } = loadExtension();
  const sessionDir = scratchSessionDir();
  const { ctx, dialogs } = fakeCtx({ sessionDir, answer: "Attach as file (Recommended)" });
  const pasted = block(24);
  pasteAndSubmit([pasted]);
  assert.equal(await input(interactive(`question\n${pasted}`), ctx), undefined);
  assert.deepEqual(dialogs, []);
  assert.equal(existsSync(join(sessionDir, "attachments")), false);
});

test("above the threshold, Attach writes the file and replaces only the block", async () => {
  clearPastes();
  setConfig(undefined);
  const { input } = loadExtension();
  const sessionDir = scratchSessionDir();
  const { ctx, dialogs } = fakeCtx({ sessionDir, answer: "Attach as file (Recommended)" });
  const pasted = block(30);
  pasteAndSubmit([pasted]);
  const result = await input(interactive(`Why does this fail?\n${pasted}\nAnything else?`), ctx);

  assert.equal(result?.action, "transform");
  assert.deepEqual(dialogs, [{ title: `Pasted 30 lines (${pasted.length} chars). Attach as a file?`, options: ["Attach as file (Recommended)", "Send inline"] }]);
  const dir = join(sessionDir, "attachments");
  const [file] = readdirSync(dir);
  assert.match(file, /^paste-.+-1\.txt$/);
  const path = join(dir, file);
  assert.ok(isAbsolute(path));
  assert.equal(readFileSync(path, "utf8"), pasted);
  const reference = `[Pasted text saved to ${path}: 30 lines, ${pasted.length} chars. Read or grep it as needed; first line: "log line 1"]`;
  assert.equal(result.text, `Why does this fail?\n${reference}\nAnything else?`);
  assert.equal(result.text.includes("log line 2"), false);
});

test("a paste that is the whole prompt becomes the reference line alone", async () => {
  clearPastes();
  setConfig(undefined);
  const { input } = loadExtension();
  const sessionDir = scratchSessionDir();
  const { ctx } = fakeCtx({ sessionDir, answer: "Attach as file (Recommended)" });
  const pasted = block(40);
  pasteAndSubmit([pasted]);
  const result = await input(interactive(pasted), ctx);
  assert.match(result.text, /^\[Pasted text saved to .+paste-.+-1\.txt: 40 lines, \d+ chars\. Read or grep it as needed; first line: "log line 1"\]$/);
});

test("Send inline leaves the prompt unchanged and writes nothing", async () => {
  clearPastes();
  setConfig(undefined);
  const { input } = loadExtension();
  const sessionDir = scratchSessionDir();
  const { ctx, dialogs } = fakeCtx({ sessionDir, answer: "Send inline" });
  pasteAndSubmit([block(30)]);
  assert.equal(await input(interactive(block(30)), ctx), undefined);
  assert.equal(dialogs.length, 1);
  assert.equal(existsSync(join(sessionDir, "attachments")), false);
});

test("a cancelled dialog (away mode, no UI, Esc) sends the paste inline", async () => {
  clearPastes();
  setConfig(undefined);
  const { input } = loadExtension();
  const sessionDir = scratchSessionDir();
  const { ctx, dialogs } = fakeCtx({ sessionDir, answer: undefined });
  pasteAndSubmit([block(30)]);
  assert.equal(await input(interactive(`hi\n${block(30)}`), ctx), undefined);
  assert.equal(dialogs.length, 1);
  assert.equal(existsSync(join(sessionDir, "attachments")), false);
});

test("a slash command is never offered, even with a big paste", async () => {
  clearPastes();
  setConfig(undefined);
  const { input } = loadExtension();
  const { ctx, dialogs } = fakeCtx({ sessionDir: scratchSessionDir(), answer: "Attach as file (Recommended)" });
  pasteAndSubmit([block(30)]);
  assert.equal(await input(interactive(`/skill:review\n${block(30)}`), ctx), undefined);
  assert.deepEqual(dialogs, []);
});

test("rpc and extension input are never offered, and their pastes are dropped", async () => {
  clearPastes();
  setConfig(undefined);
  const { input } = loadExtension();
  const { ctx, dialogs } = fakeCtx({ sessionDir: scratchSessionDir(), answer: "Attach as file (Recommended)" });
  pasteAndSubmit([block(30)]);
  assert.equal(await input({ type: "input", text: block(30), source: "rpc" }, ctx), undefined);
  assert.equal(await input({ type: "input", text: block(30), source: "extension" }, ctx), undefined);
  assert.deepEqual(dialogs, []);
  // The rpc input took the submitted pastes, so a later interactive prompt with the same text finds none.
  assert.equal(await input(interactive(block(30)), ctx), undefined);
  assert.deepEqual(dialogs, []);
});

test("ask: false attaches without a dialog", async () => {
  clearPastes();
  setConfig({ ask: false });
  const { input } = loadExtension();
  const sessionDir = scratchSessionDir();
  const { ctx, dialogs } = fakeCtx({ sessionDir, answer: "Send inline" });
  const pasted = block(30);
  pasteAndSubmit([pasted]);
  const result = await input(interactive(`look\n${pasted}`), ctx);
  assert.deepEqual(dialogs, []);
  assert.equal(result?.action, "transform");
  assert.equal(readFileSync(join(sessionDir, "attachments", readdirSync(join(sessionDir, "attachments"))[0]), "utf8"), pasted);
});

test("enabled: false never offers or attaches", async () => {
  clearPastes();
  setConfig({ enabled: false, ask: false });
  const { input } = loadExtension();
  const sessionDir = scratchSessionDir();
  const { ctx, dialogs } = fakeCtx({ sessionDir, answer: "Attach as file (Recommended)" });
  pasteAndSubmit([block(30)]);
  assert.equal(await input(interactive(block(30)), ctx), undefined);
  assert.deepEqual(dialogs, []);
  assert.equal(existsSync(join(sessionDir, "attachments")), false);
});

test("minLines from config sets the threshold", async () => {
  clearPastes();
  setConfig({ minLines: 3, ask: false });
  const { input } = loadExtension();
  const sessionDir = scratchSessionDir();
  const { ctx } = fakeCtx({ sessionDir });
  const pasted = block(3);
  pasteAndSubmit([pasted]);
  const result = await input(interactive(pasted), ctx);
  assert.match(result.text, /^\[Pasted text saved to .+: 3 lines,/);
});

test("two big pastes in one prompt: one question, two files, both replaced", async () => {
  clearPastes();
  setConfig(undefined);
  const { input } = loadExtension();
  const sessionDir = scratchSessionDir();
  const { ctx, dialogs } = fakeCtx({ sessionDir, answer: "Attach as file (Recommended)" });
  const first = block(26, "first");
  const second = block(27, "second");
  pasteAndSubmit([first, second]);
  const result = await input(interactive(`A: ${first}\nB: ${second}`), ctx);
  assert.equal(dialogs.length, 1);
  assert.equal(dialogs[0].title, `Pasted 53 lines (${first.length + second.length} chars). Attach as a file?`);
  assert.equal(readdirSync(join(sessionDir, "attachments")).length, 2);
  assert.match(result.text, /^A: \[Pasted text saved to .+-1\.txt: 26 lines.+\nB: \[Pasted text saved to .+-2\.txt: 27 lines/);
});

test("a paste the user edited after pasting is not offered", async () => {
  clearPastes();
  setConfig(undefined);
  const { input } = loadExtension();
  const { ctx, dialogs } = fakeCtx({ sessionDir: scratchSessionDir(), answer: "Attach as file (Recommended)" });
  pasteAndSubmit([block(30)]);
  const edited = block(30).replace("log line 15", "log line 15 changed");
  assert.equal(await input(interactive(edited), ctx), undefined);
  assert.deepEqual(dialogs, []);
});

test("session_start drops pastes that were never submitted", async () => {
  clearPastes();
  setConfig(undefined);
  const { input, sessionStart } = loadExtension();
  const { ctx, dialogs } = fakeCtx({ sessionDir: scratchSessionDir(), answer: "Attach as file (Recommended)" });
  recordPaste(block(30));
  submitPastes();
  sessionStart({ type: "session_start" }, ctx);
  assert.equal(await input(interactive(block(30)), ctx), undefined);
  assert.deepEqual(dialogs, []);
});

test("a file that cannot be saved sends the paste inline, with an error notice", async () => {
  clearPastes();
  setConfig(undefined);
  const { input } = loadExtension();
  const blocker = join(mkdtempSync(join(tmpdir(), "paste-file-blocked-")), "not-a-dir");
  writeFileSync(blocker, "a file where the session folder should be");
  const { ctx, notices } = fakeCtx({ sessionDir: blocker, answer: "Attach as file (Recommended)" });
  pasteAndSubmit([block(30)]);
  assert.equal(await input(interactive(block(30)), ctx), undefined);
  assert.equal(notices.length, 1);
  assert.equal(notices[0].level, "error");
  assert.match(notices[0].message, /^paste-file: could not save the paste \(.+\); sent inline$/);
});
