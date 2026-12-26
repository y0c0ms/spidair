import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { displayLabels, INSTRUCTION, isClipboardTemp, labelImages, removeClipboardTemps, type LabelOptions } from "./labels.ts";

const dir = mkdtempSync(join(tmpdir(), "image-labels-"));
const sub = join(dir, "shots dir");
mkdirSync(sub);
const files = [join(dir, "a.png"), join(dir, "b.JPG"), join(sub, "my shot.webp"), join(dir, "notes.txt"), join(dir, "c.gif")];
for (const f of files) writeFileSync(f, "x");

const opts: LabelOptions = {
  cwd: dir,
  home: "/home/nobody",
  isFile: (abs) => existsSync(abs) && files.includes(abs),
};
const prefixed = (body: string) => `${INSTRUCTION}\n\n${body}`;

test("three pasted images are numbered in order of appearance and the path stays", () => {
  const text = `compare ${files[0]} with ${files[1]} and ${files[4]}`;
  const out = labelImages(text, opts);
  assert.equal(
    out.text,
    prefixed(`compare [Image #1: ${files[0]}] with [Image #2: ${files[1]}] and [Image #3: ${files[4]}]`),
  );
  assert.deepEqual(out.images, [files[0], files[1], files[4]]);
});

test("numbering restarts at 1 for every prompt", () => {
  const first = labelImages(`${files[0]} ${files[1]}`, opts);
  const second = labelImages(`${files[1]}`, opts);
  assert.match(first.text, /\[Image #2:/);
  assert.equal(second.text, prefixed(`[Image #1: ${files[1]}]`));
});

test("@-mentions and typed paths are both found", () => {
  const out = labelImages(`look at @${files[0]} and ${files[1]}`, opts);
  assert.equal(out.text, prefixed(`look at [Image #1: ${files[0]}] and [Image #2: ${files[1]}]`));
});

test("paths with spaces work inside quotes, with and without @", () => {
  const out = labelImages(`see @"${files[2]}" and "${files[2]}"`, opts);
  assert.equal(out.text, prefixed(`see [Image #1: ${files[2]}] and [Image #1: ${files[2]}]`));
  assert.deepEqual(out.images, [files[2]]);
});

test("a single-quoted path works too", () => {
  const out = labelImages(`'${files[2]}'`, opts);
  assert.equal(out.text, prefixed(`[Image #1: ${files[2]}]`));
});

test("trailing punctuation and brackets stay outside the label", () => {
  const out = labelImages(`(${files[0]}), then ${files[1]}. Also "${files[4]}".`, opts);
  assert.equal(
    out.text,
    prefixed(`([Image #1: ${files[0]}]), then [Image #2: ${files[1]}]. Also [Image #3: ${files[4]}].`),
  );
});

test("the same image attached twice keeps one number and is labelled twice", () => {
  const out = labelImages(`${files[0]} then again ${files[0]}`, opts);
  assert.equal(out.text, prefixed(`[Image #1: ${files[0]}] then again [Image #1: ${files[0]}]`));
  assert.deepEqual(out.images, [files[0]]);
});

test("a relative @-mention resolves against the working directory", () => {
  const out = labelImages("@a.png", opts);
  assert.equal(out.text, prefixed("[Image #1: a.png]"));
  assert.deepEqual(out.images, [files[0]]);
});

test("paths that are not images are left alone", () => {
  const text = `open ${files[3]} and @${files[3]}`;
  assert.deepEqual(labelImages(text, opts), { text, images: [] });
});

test("missing image files and bare file names without a path are not labelled", () => {
  const missing = join(dir, "gone.png");
  for (const text of [`see ${missing}`, "see a.png", `${files[0].split(/[\\/]/).pop()}`]) {
    assert.deepEqual(labelImages(text, opts), { text, images: [] });
  }
});

test("no rewrite and no instruction when there are no images", () => {
  const text = "plain prompt with a/b/c and no images";
  assert.deepEqual(labelImages(text, opts), { text, images: [] });
});

test("a clipboard path is recognised by its temp name and directory only", () => {
  assert.equal(isClipboardTemp("/tmp/pi-clipboard-1a2b.png"), true);
  assert.equal(isClipboardTemp("/tmp/other.png"), false);
  assert.equal(isClipboardTemp("/home/u/pi-clipboard-1.png"), false);
  assert.equal(isClipboardTemp("/tmp/pi-clipboard-1.txt"), false);
});

test("cleanup removes only referenced clipboard temp files", () => {
  const removed: string[] = [];
  const got = removeClipboardTemps(
    ["/tmp/pi-clipboard-aa.png", files[0], "/tmp/pi-clipboard-bb.png", "/etc/pi-clipboard-x.png"],
    (abs) => removed.push(abs),
    ["/tmp"],
  );
  assert.deepEqual(got, ["/tmp/pi-clipboard-aa.png", "/tmp/pi-clipboard-bb.png"]);
  assert.deepEqual(removed, got);
});

test("cleanup skips a file that is already gone without throwing", () => {
  const got = removeClipboardTemps(["/tmp/pi-clipboard-gone.png"], () => {
    throw new Error("ENOENT");
  }, ["/tmp"]);
  assert.deepEqual(got, []);
});

test("the transcript shows a marker and hides the instruction", () => {
  const sent = prefixed(`compare [Image #1: /tmp/pi-clipboard-aa.png] with [Image #2: ${files[1]}]`);
  assert.equal(displayLabels(sent), `compare [Image #1] pi-clipboard-aa.png with [Image #2] b.JPG`);
  assert.equal(displayLabels("no labels here"), "no labels here");
});

test("the transcript hides the placeholder instruction line of a pasted-image prompt", () => {
  const model = "The user refers to attached images by number. The images follow in this order: [Image #1], [Image #2].\n\nlook at [Image #1] and [Image #2]";
  assert.equal(displayLabels(model), "look at [Image #1] and [Image #2]");
});

test("the input handler sends the pasted image bytes as image blocks, in number order", async () => {
  const { readFileSync, writeFileSync, mkdtempSync } = await import("node:fs");
  const { join: pj } = await import("node:path");
  const { tmpdir: td } = await import("node:os");
  const { default: setup } = await import("./index.ts");
  const { pasteAsPlaceholders } = await import("../_shared/image-placeholders.ts");
  const f = pj(mkdtempSync(pj(td(), "input-handler-")), "pi-clipboard-x.png");
  writeFileSync(f, Buffer.from("PNGDATA"));
  const handlers: Record<string, (e: unknown, c: unknown) => unknown> = {};
  const pi = { on: (name: string, fn: (e: unknown, c: unknown) => unknown) => (handlers[name] = fn), registerMarkdownTransformer() {} };
  setup(pi as never);
  pasteAsPlaceholders(f, "", (p) => p === f);
  const out = handlers.input({ text: "what is in [Image #1]?", source: "interactive" }, { cwd: "/", model: undefined }) as {
    action: string;
    text: string;
    images: { type: string; mimeType: string; data: string }[];
  };
  assert.equal(out.action, "transform");
  assert.equal(out.images.length, 1);
  assert.equal(out.images[0].mimeType, "image/png");
  assert.equal(Buffer.from(out.images[0].data, "base64").toString(), readFileSync(f).toString());
  assert.ok(out.text.endsWith("what is in [Image #1]?"));
});
