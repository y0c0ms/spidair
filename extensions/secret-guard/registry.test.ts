import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  bareEntries,
  dedupe,
  envEntries,
  expandGlob,
  fileEntries,
  KnownScanner,
  LOCAL_REFRESH_MS,
  parseLines,
  redactText,
  scrubDeep,
  SecretRegistry,
  type SecretEntry,
} from "./registry.ts";

// All values are fake.
const FAKE_KEY = "FAKE_OMNI_KEY_0001";
const FAKE_PASS = "FAKE_DB_PASS_0002";
const FAKE_GH = "FAKE_GH_TOKEN_0003";
const FAKE_NPM = "FAKE_NPM_TOKEN_0004";
const NONE: ReadonlySet<string> = new Set();

function tmp(): string {
  return mkdtempSync(join(tmpdir(), "secret-guard-"));
}

test("env: secret-named variables of 8+ characters are registered, others and short ones are not", () => {
  const out = envEntries(
    {
      OMNIROUTE_API_KEY: FAKE_KEY,
      SHORT_KEY: "abc123",
      PATH: "/usr/local/bin:/usr/bin",
      MY_PASSWORD: FAKE_PASS,
      UNSET: undefined,
    },
    NONE,
  );
  assert.deepEqual(
    out.map((e) => e.name),
    ["OMNIROUTE_API_KEY", "MY_PASSWORD"],
  );
});

test("env: extraNames are registered whatever their name", () => {
  const out = envEntries({ PLAIN_VALUE: "fake-value-123" }, new Set(["PLAIN_VALUE"]));
  assert.equal(out[0].name, "PLAIN_VALUE");
});

test("dotenv: secret-named keys are registered, with quotes and export handled, and ordinary keys skipped", () => {
  const dir = tmp();
  const file = join(dir, ".env");
  writeFileSync(
    file,
    [
      `OMNIROUTE_API_KEY=${FAKE_KEY}`,
      "PORT=3000",
      `export DB_PASSWORD="${FAKE_PASS}"`,
      `GITHUB_TOKEN='${FAKE_GH}'`,
      "SHORT_TOKEN=abc",
      "# COMMENT_KEY=ignored-because-comment-line-here",
    ].join("\n"),
  );
  const out = fileEntries(file, NONE);
  assert.deepEqual(
    out.map((e) => [e.name, e.value]),
    [
      ["OMNIROUTE_API_KEY", FAKE_KEY],
      ["DB_PASSWORD", FAKE_PASS],
      ["GITHUB_TOKEN", FAKE_GH],
    ],
  );
});

test("npmrc-style lines: the key may contain / and : and still match the token name", () => {
  const dir = tmp();
  const file = join(dir, ".npmrc");
  writeFileSync(file, `registry=https://registry.npmjs.org/\n//registry.npmjs.org/:_authToken=${FAKE_NPM}\n`);
  const out = fileEntries(file, NONE);
  assert.deepEqual(out, [{ name: "//registry.npmjs.org/:_authToken", value: FAKE_NPM }]);
});

test("JSON files: string leaves under a secret-named key are registered, other strings are not", () => {
  const dir = tmp();
  const file = join(dir, "auth.json");
  writeFileSync(
    file,
    JSON.stringify({ omniroute: { type: "api_key", key: FAKE_KEY }, provider: "omniroute-provider-name" }),
  );
  const out = fileEntries(file, NONE);
  assert.deepEqual(out, [{ name: "auth.json:omniroute.key", value: FAKE_KEY }]);
});

test("bare files: the whole file is the value, files over 4 KB are ignored, globs match one level", () => {
  const dir = tmp();
  writeFileSync(join(dir, "a.txt"), `${FAKE_PASS}\n`);
  writeFileSync(join(dir, "big.txt"), "x".repeat(5000));
  writeFileSync(join(dir, "short.txt"), "abc");
  mkdirSync(join(dir, "sub"));
  writeFileSync(join(dir, "sub", "nested.txt"), FAKE_GH);
  const out = bareEntries([join(dir, "*.txt")], "/home/u", "/work");
  assert.deepEqual(out, [{ name: "a.txt", value: FAKE_PASS }]);
});

test("expandGlob: wildcards in a directory segment are not expanded", () => {
  assert.deepEqual(expandGlob("/no/such/*/x.txt"), []);
});

test("dedupe keeps the first name for a value", () => {
  const out = dedupe([
    { name: "OMNIROUTE_API_KEY", value: FAKE_KEY },
    { name: "from-file", value: FAKE_KEY },
  ]);
  assert.deepEqual(out, [{ name: "OMNIROUTE_API_KEY", value: FAKE_KEY }]);
});

test("parseLines reads KEY=value pairs and keeps value text as is", () => {
  assert.deepEqual(parseLines('A_KEY=x=y\n  export B_TOKEN = "q"\n'), [
    ["A_KEY", "x=y"],
    ["B_TOKEN", "q"],
  ]);
});

test("scanner: finds and redacts every known value in one pass, longest first, names only in hits", () => {
  const entries: SecretEntry[] = [
    { name: "short-one", value: "FAKE-ABCDEFGH" },
    { name: "long-one", value: "FAKE-ABCDEFGH-LONGER" },
    { name: "other", value: FAKE_PASS },
  ];
  const scanner = new KnownScanner(entries);
  assert.equal(scanner.find(`x ${FAKE_PASS} y`), "other");
  assert.equal(scanner.find("nothing here"), undefined);
  const hits = new Map<string, number>();
  const out = redactText(`a FAKE-ABCDEFGH-LONGER b ${FAKE_PASS} c`, scanner, hits);
  assert.equal(out, "a [REDACTED:long-one] b [REDACTED:other] c");
  assert.deepEqual([...hits], [
    ["long-one", 1],
    ["other", 1],
  ]);
});

test("scanner: regex characters in values are literal", () => {
  const scanner = new KnownScanner([{ name: "dots", value: "FAKE.KEY+(x)" }]);
  assert.equal(scanner.find("FAKEXKEY+(x)"), undefined);
  assert.equal(scanner.find("FAKE.KEY+(x)"), "dots");
});

test("scrubDeep: nested arrays and objects are scrubbed, the input is not mutated, unchanged subtrees keep identity", () => {
  const scanner = new KnownScanner([{ name: "omniroute", value: FAKE_KEY }]);
  const scrub = (s: string) => redactText(s, scanner, new Map());
  const input = {
    model: "m",
    messages: [
      { role: "user", content: [{ type: "text", text: `key ${FAKE_KEY}` }, { type: "image", data: "abc" }] },
      { role: "assistant", content: "no secret here" },
    ],
  };
  const before = JSON.stringify(input);
  const out = scrubDeep(input, scrub);
  assert.equal(JSON.stringify(input), before, "input must not change");
  assert.equal(out.messages[0].content[0].text, "key [REDACTED:omniroute]");
  assert.equal(out.messages[1], input.messages[1], "unchanged subtree keeps its identity");
  assert.equal(out.model, "m");
  assert.equal(scrubDeep(input.model, scrub), "m");
});

test("registry: values come from env and files, and refresh only when stale", () => {
  const dir = tmp();
  const file = join(dir, ".env");
  writeFileSync(file, `OMNIROUTE_API_KEY=${FAKE_KEY}\n`);
  let now = 0;
  const env: Record<string, string | undefined> = {};
  const reg = new SecretRegistry({
    env,
    home: dir,
    now: () => now,
    readChain: async () => [],
  });
  reg.configure({ files: [file], bareFiles: [], extraNames: [] });
  return reg.ensureFresh(dir).then(async () => {
    assert.deepEqual(reg.names(), ["OMNIROUTE_API_KEY"]);
    assert.equal(reg.scanner().find(FAKE_KEY), "OMNIROUTE_API_KEY");
    env.MY_PASSWORD = FAKE_PASS;
    await reg.ensureFresh(dir);
    assert.equal(reg.scanner().find(FAKE_PASS), undefined, "not stale yet");
    now = LOCAL_REFRESH_MS;
    await reg.ensureFresh(dir);
    assert.equal(reg.scanner().find(FAKE_PASS), "MY_PASSWORD");
    assert.ok(reg.variableNames().has("MY_PASSWORD"));
  });
});

test("registry: chain values are registered, and a failing chain is swallowed", async () => {
  const good = new SecretRegistry({
    env: {},
    home: "/home/u",
    now: () => 0,
    readChain: async () => [{ name: "omniroute", value: FAKE_KEY }],
  });
  good.configure({ files: [], bareFiles: [], extraNames: [] });
  await good.ensureFresh("/work");
  assert.equal(good.scanner().find(FAKE_KEY), "omniroute");

  const bad = new SecretRegistry({
    env: {},
    home: "/home/u",
    now: () => 0,
    readChain: async () => {
      throw new Error("vault unreachable");
    },
  });
  bad.configure({ files: [], bareFiles: [], extraNames: [] });
  await bad.ensureFresh("/work");
  assert.deepEqual(bad.names(), []);
});

test("registry: clear drops every value", async () => {
  const reg = new SecretRegistry({
    env: { OMNIROUTE_API_KEY: FAKE_KEY },
    home: "/home/u",
    now: () => 0,
    readChain: async () => [],
  });
  reg.configure({ files: [], bareFiles: [], extraNames: [] });
  await reg.ensureFresh("/work");
  assert.equal(reg.scanner().find(FAKE_KEY), "OMNIROUTE_API_KEY");
  reg.clear();
  assert.equal(reg.scanner().find(FAKE_KEY), undefined);
});

// A 1 MB result with 50 registered secrets. Best of three runs keeps the test stable on a busy machine.
test("performance: redacting a 1 MB result with 50 registered secrets takes well under 100 ms", () => {
  const entries: SecretEntry[] = [];
  for (let i = 0; i < 50; i++) entries.push({ name: `secret-${i}`, value: `FAKE-VALUE-NUMBER-${String(i).padStart(4, "0")}-XYZ` });
  const scanner = new KnownScanner(entries);
  const line = "build step 42 ok: compiling module src/index.ts, 12 files, no warnings here\n";
  const text = line.repeat(Math.ceil((1024 * 1024) / line.length)) + withSecretTail(entries[7].value);
  let best = Number.POSITIVE_INFINITY;
  let out = "";
  for (let run = 0; run < 3; run++) {
    const hits = new Map<string, number>();
    const t0 = performance.now();
    out = redactText(text, scanner, hits);
    best = Math.min(best, performance.now() - t0);
    assert.equal(hits.get("secret-7"), 1);
  }
  assert.ok(out.includes("[REDACTED:secret-7]"));
  assert.ok(best < 100, `redaction took ${best.toFixed(1)} ms`);
});

function withSecretTail(value: string): string {
  return ` tail ${value} end\n`;
}
