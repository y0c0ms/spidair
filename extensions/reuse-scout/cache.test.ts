// The 24 h reply cache in a temp dir with an injected clock: round trip, expiry, corrupt files, key shape, modes,
// and swallowed errors. No network.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readdirSync, rmSync, statSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { CACHE_TTL_MS, cacheGet, cacheKey, cachePut } from "./cache.ts";

const HOUR = 60 * 60 * 1000;
const PART = { name: "PDF text extraction", role: "extract text from PDFs" };
const KEY = cacheKey({ stack: "rust", part: PART, allow: ["MIT", "Apache-2.0"] });

function tempAgent(): string {
  return mkdtempSync(join(tmpdir(), "spidair-cache-"));
}

test("CACHE_TTL_MS is 24 hours", () => {
  assert.equal(CACHE_TTL_MS, 24 * HOUR);
});

test("cacheKey is a stable sha256 hex and differs per stack, part and allow-list", () => {
  assert.match(KEY, /^[0-9a-f]{64}$/);
  assert.equal(cacheKey({ stack: "rust", part: { ...PART }, allow: ["MIT", "Apache-2.0"] }), KEY);
  assert.equal(cacheKey({ stack: "rust", part: PART, allow: ["Apache-2.0", "MIT"] }), KEY);
  assert.notEqual(cacheKey({ stack: "node", part: PART, allow: ["MIT", "Apache-2.0"] }), KEY);
  assert.notEqual(cacheKey({ stack: "rust", part: { ...PART, role: "other" }, allow: ["MIT", "Apache-2.0"] }), KEY);
  assert.notEqual(cacheKey({ stack: "rust", part: { ...PART, name: "OCR" }, allow: ["MIT", "Apache-2.0"] }), KEY);
  assert.notEqual(cacheKey({ stack: "rust", part: PART, allow: ["MIT"] }), KEY);
});

test("round trip: a put value comes back before the TTL", async () => {
  const agentDir = tempAgent();
  try {
    let t = 1_000_000;
    const now = () => t;
    await cachePut(KEY, { repos: ["a/b"] }, { agentDir, now });
    t += 23 * HOUR;
    assert.deepEqual(await cacheGet<{ repos: string[] }>(KEY, { agentDir, now }), { repos: ["a/b"] });
  } finally {
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("expiry: 25 h later the value is undefined and the file is removed", async () => {
  const agentDir = tempAgent();
  try {
    let t = 1_000_000;
    const now = () => t;
    await cachePut(KEY, "old", { agentDir, now });
    const file = join(agentDir, "reuse-scout", "cache", `${KEY}.json`);
    assert.ok(existsSync(file));
    t += 25 * HOUR;
    assert.equal(await cacheGet(KEY, { agentDir, now }), undefined);
    assert.equal(existsSync(file), false);
  } finally {
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("missing key gives undefined; a key with path characters is refused", async () => {
  const agentDir = tempAgent();
  try {
    assert.equal(await cacheGet("0".repeat(64), { agentDir }), undefined);
    assert.equal(await cacheGet("../escape", { agentDir }), undefined);
    await cachePut("../escape", 1, { agentDir });
    assert.equal(existsSync(join(agentDir, "escape.json")), false);
  } finally {
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("corrupt JSON gives undefined and the file is removed", async () => {
  const agentDir = tempAgent();
  try {
    const dir = join(agentDir, "reuse-scout", "cache");
    await cachePut(KEY, "x", { agentDir });
    writeFileSync(join(dir, `${KEY}.json`), "{not json");
    assert.equal(await cacheGet(KEY, { agentDir }), undefined);
    assert.equal(existsSync(join(dir, `${KEY}.json`)), false);
  } finally {
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("a file without a numeric savedAt is treated as corrupt", async () => {
  const agentDir = tempAgent();
  try {
    await cachePut(KEY, "x", { agentDir });
    writeFileSync(join(agentDir, "reuse-scout", "cache", `${KEY}.json`), JSON.stringify({ value: "x" }));
    assert.equal(await cacheGet(KEY, { agentDir }), undefined);
  } finally {
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("modes: directory 0700, file 0600; no temp files left behind", async () => {
  const agentDir = tempAgent();
  try {
    await cachePut(KEY, { ok: true }, { agentDir });
    const dir = join(agentDir, "reuse-scout", "cache");
    assert.equal(statSync(dir).mode & 0o777, 0o700);
    assert.equal(statSync(join(dir, `${KEY}.json`)).mode & 0o777, 0o600);
    assert.deepEqual(readdirSync(dir), [`${KEY}.json`]);
  } finally {
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("errors are swallowed: an agent dir that is a file gives undefined and no throw", async () => {
  const dir = mkdtempSync(join(tmpdir(), "spidair-cache-file-"));
  const agentDir = join(dir, "not-a-dir");
  try {
    writeFileSync(agentDir, "x");
    await assert.doesNotReject(cachePut(KEY, 1, { agentDir }));
    assert.equal(await cacheGet(KEY, { agentDir }), undefined);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
