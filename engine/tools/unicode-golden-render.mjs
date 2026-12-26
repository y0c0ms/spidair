#!/usr/bin/env node
// Re-renders the unicode prompt-frame goldens (`*-unicode.json`) with the Node status line in this repo, so the parity
// test keeps guarding the unicode tier after its glyphs changed (issue y0c0ms/spidair-private#71).
//
//   node --experimental-strip-types engine/tools/unicode-golden-render.mjs [--check] [--status-line DIR]
//
// Each fixture keeps its `input` and `cols`; its `top` and `bottom` are replaced by renderFooter(input, cols, glyphsFor
// ("unicode")) of DIR (default: extensions/status-line of this repo). The ascii fixtures are not touched.
//
// Provenance: these goldens were recorded by prompt-frame-golden.mjs from the harness checkout (HARNESS, default
// ~/projects/spidair), and that checkout is not on every machine. A substitution of the glyphs in the old files is not
// exact (a narrower line drops items by rank, and the `ctx` label is two cells wider than `█`, so 23 of the 112 files
// would not fit); so the rows are rendered by this repo's Node status line instead, which is what the harness's renderer
// is. The goldens are therefore "rendered by extensions/status-line, not recorded from the harness". Where the harness
// checkout exists, prompt-frame-golden.mjs regenerates all fixtures from it and supersedes this script.
//
// --check exits 1 when a file would change. Idempotent: a second run changes nothing.
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const GOLDEN = join(HERE, "..", "crates", "spidair-tui", "tests", "golden", "prompt_frame");
const args = process.argv.slice(2);
const check = args.includes("--check");
const dirArg = args.indexOf("--status-line");
const STATUS_LINE = dirArg >= 0 ? args[dirArg + 1] : join(HERE, "..", "..", "extensions", "status-line");

const { renderFooter } = await import(pathToFileURL(join(STATUS_LINE, "format.ts")).href);
const { glyphsFor } = await import(pathToFileURL(join(STATUS_LINE, "icons.ts")).href);
const g = glyphsFor("unicode");

// The fixture's segment form: [text, color] or [text, color, true] when bold (as prompt-frame-golden.mjs writes it).
const seg = (s) => (s.bold === true ? [s.text, s.color, true] : [s.text, s.color]);

let changed = 0;
for (const file of readdirSync(GOLDEN).filter((f) => f.endsWith("-unicode.json")).sort()) {
  const path = join(GOLDEN, file);
  const raw = readFileSync(path, "utf8");
  const doc = JSON.parse(raw);
  const [top, bottom] = renderFooter(doc.input, doc.cols, g);
  doc.top = top.map(seg);
  doc.bottom = bottom.map(seg);
  const next = `${JSON.stringify(doc, null, 2)}\n`;
  if (next === raw) continue;
  changed++;
  if (!check) writeFileSync(path, next);
}
console.log(`${changed} unicode goldens ${check ? "would change" : "changed"}`);
if (check && changed > 0) process.exit(1);
