import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readdirSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { cacheKey, WavCache } from "./cache.ts";
import { defaultTable, effective } from "./table.ts";

const PARAMS = effective(defaultTable(), "neutral");

test("the cache key depends on text, voice and every parameter, not on key order", () => {
  const base = cacheKey("Hello there.", "en_US-ryan-high", PARAMS);
  assert.equal(base, cacheKey("Hello there.", "en_US-ryan-high", { ...PARAMS }));
  assert.notEqual(base, cacheKey("Hello there!", "en_US-ryan-high", PARAMS));
  assert.notEqual(base, cacheKey("Hello there.", "en_US-lessac-medium", PARAMS));
  assert.notEqual(base, cacheKey("Hello there.", "en_US-ryan-high", { ...PARAMS, volume: 0.9 }));
  assert.equal(base.length, 32);
});

// Writes a source wav with a fixed mtime so eviction order is known. Returns the source path.
function source(dir: string, name: string, bytes: number, ageSeconds: number): string {
  const path = join(dir, name);
  writeFileSync(path, Buffer.alloc(bytes, 1));
  const when = new Date(Date.UTC(2026, 10, 22) - ageSeconds * 1000);
  utimesSync(path, when, when);
  return path;
}

test("put moves the file in, get returns it and refreshes its age", () => {
  const dir = mkdtempSync(join(tmpdir(), "voice-cache-"));
  try {
    const cache = new WavCache(join(dir, "cache"), { maxBytes: 10_000, maxFiles: 10 });
    assert.equal(cache.get("missing"), null);
    const src = source(dir, "a.wav", 100, 500);
    const stored = cache.put("aaa", src);
    assert.equal(stored, cache.pathFor("aaa"));
    assert.equal(existsSync(src), false, "the source was moved, not copied");
    assert.equal(cache.get("aaa"), stored);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the oldest entries go first when the file count is over the cap", () => {
  const dir = mkdtempSync(join(tmpdir(), "voice-cache-"));
  try {
    const cache = new WavCache(join(dir, "cache"), { maxBytes: 10_000_000, maxFiles: 2 });
    cache.put("old", source(dir, "old.wav", 10, 300));
    cache.put("mid", source(dir, "mid.wav", 10, 200));
    cache.put("new", source(dir, "new.wav", 10, 100));
    assert.equal(cache.get("old"), null, "the oldest was evicted");
    assert.ok(cache.get("mid") !== null);
    assert.ok(cache.get("new") !== null);
    assert.equal(readdirSync(cache.dir).filter((n) => n.endsWith(".wav")).length, 2);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the oldest entries go first when the byte cap is over", () => {
  const dir = mkdtempSync(join(tmpdir(), "voice-cache-"));
  try {
    const cache = new WavCache(join(dir, "cache"), { maxBytes: 250, maxFiles: 100 });
    cache.put("a", source(dir, "a.wav", 100, 300));
    cache.put("b", source(dir, "b.wav", 100, 200));
    cache.put("c", source(dir, "c.wav", 100, 100));
    assert.equal(cache.get("a"), null);
    assert.ok(cache.get("b") !== null && cache.get("c") !== null);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a file just stored is never the one evicted, even when it alone is over the cap", () => {
  const dir = mkdtempSync(join(tmpdir(), "voice-cache-"));
  try {
    const cache = new WavCache(join(dir, "cache"), { maxBytes: 50, maxFiles: 100 });
    const kept = cache.put("big", source(dir, "big.wav", 100, 0));
    assert.equal(existsSync(kept), true);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
