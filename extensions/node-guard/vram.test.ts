import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { freeAfterUnloadMiB, parseBytes, readVram } from "./vram.ts";

test("parseBytes accepts a plain integer with a trailing newline", () => {
  assert.equal(parseBytes("17179869184\n"), 17179869184);
});

test("parseBytes rejects anything else", () => {
  assert.equal(parseBytes(""), undefined);
  assert.equal(parseBytes("12 MiB"), undefined);
  assert.equal(parseBytes("-1"), undefined);
});

test("readVram converts bytes to MiB", () => {
  const d = mkdtempSync(join(tmpdir(), "vram-"));
  const used = join(d, "used");
  const total = join(d, "total");
  writeFileSync(used, `${15 * 1024 * 1024 * 1024}\n`);
  writeFileSync(total, `${16 * 1024 * 1024 * 1024}\n`);
  assert.deepEqual(readVram(used, total), { usedMiB: 15360, totalMiB: 16384 });
});

test("readVram returns undefined for missing or bad files", () => {
  const d = mkdtempSync(join(tmpdir(), "vram-"));
  const total = join(d, "total");
  writeFileSync(total, "1048576");
  assert.equal(readVram(join(d, "missing"), total), undefined);
  writeFileSync(join(d, "bad"), "not a number");
  assert.equal(readVram(join(d, "bad"), total), undefined);
  writeFileSync(join(d, "zero"), "0");
  assert.equal(readVram(total, join(d, "zero")), undefined);
});

test("readVram takes an injected reader", () => {
  const files: Record<string, string> = { u: "1048576", t: "2097152" };
  assert.deepEqual(readVram("u", "t", (p) => files[p]), { usedMiB: 1, totalMiB: 2 });
});

test("freeAfterUnloadMiB adds back the released memory", () => {
  const vram = { usedMiB: 15000, totalMiB: 16000 };
  assert.equal(freeAfterUnloadMiB(vram, 0), 1000);
  assert.equal(freeAfterUnloadMiB(vram, 12000), 13000);
});
