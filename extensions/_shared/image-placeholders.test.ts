import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { modelText, nextPlaceholderNumber, pasteAsPlaceholders, takePlaceholders, placeholderLabel } from "./image-placeholders.ts";

const dir = mkdtempSync(join(tmpdir(), "placeholders-"));
const png = join(dir, "pi-clipboard-a.png");
const png2 = join(dir, "pi-clipboard-b.png");
writeFileSync(png, "x");
writeFileSync(png2, "y");
const exists = (abs: string) => [png, png2].includes(abs);

test("a pasted image path becomes [Image #N], numbered one past the highest in the prompt", () => {
  const first = pasteAsPlaceholders(png, "", exists);
  assert.equal(first?.insert, "[Image #1]");
  const second = pasteAsPlaceholders(png2, "look at [Image #1] and ", exists);
  assert.equal(second?.insert, "[Image #2]");
});

test("numbers stay unique after a placeholder is deleted", () => {
  assert.equal(nextPlaceholderNumber("[Image #1] [Image #3]"), 4);
  assert.equal(nextPlaceholderNumber("no images"), 1);
});

test("text that is not an image path is left to Pi's own paste", () => {
  assert.equal(pasteAsPlaceholders("hello world", "", exists), undefined);
  assert.equal(pasteAsPlaceholders(join(dir, "missing.png"), "", exists), undefined);
});

test("keeps the spaces Pi put around the path", () => {
  const r = pasteAsPlaceholders(` ${png} `, "word", exists);
  assert.equal(r?.insert, " [Image #1] ");
});

test("submit takes the placeholders in number order and clears them", () => {
  pasteAsPlaceholders(png, "", exists);
  pasteAsPlaceholders(png2, "[Image #1] ", exists);
  const taken = takePlaceholders("[Image #2] first then [Image #1]");
  assert.deepEqual(taken.files.map((f) => f.n), [1, 2]);
  assert.equal(taken.files[0].absolute, png);
  assert.deepEqual(takePlaceholders("[Image #1]").files, [], "registry is empty after submit");
});

test("typed placeholder numbers with no registered file are left alone", () => {
  const taken = takePlaceholders("[Image #7] typed by hand");
  assert.deepEqual(taken.files, []);
});

test("the model text keeps the placeholders in place and lists their order", () => {
  const out = modelText("compare [Image #2] with [Image #1]", [2, 1]);
  assert.ok(out.includes("[Image #2], [Image #1]"));
  assert.ok(out.endsWith("compare [Image #2] with [Image #1]"));
  assert.equal(modelText("plain", []), "plain");
  assert.equal(placeholderLabel(3), "[Image #3]");
});
