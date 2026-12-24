// Repo hints from Gemini: the question, the parser on the fixtures (real replies and junk), and geminiRepoHints with
// an injected ask (no network, no server).
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { geminiRepoHints, parseRepoHints, repoQuestion } from "./gemini.ts";

const fixture = (name: string) =>
  readFileSync(fileURLToPath(new URL(`../fixtures/gemini/${name}`, import.meta.url)), "utf8");

const PDF = { name: "PDF text extraction", role: "extract plain text from PDF files" };

test("repoQuestion names the part, its role and the stack, and asks for URLs only", () => {
  const q = repoQuestion(PDF, "rust");
  assert.match(q, /PDF text extraction/);
  assert.match(q, /extract plain text from PDF files/);
  assert.match(q, /rust/);
  assert.match(q, /github\.com/);
  assert.match(q, /\?/);
});

test("parseRepoHints reads the URL form of the Rust fixture and drops the tree path", () => {
  assert.deepEqual(parseRepoHints(fixture("pdf-text-rust.txt")), [
    "jrmuizel/pdf-extract",
    "pdf-rs/pdf",
    "LoopyD/pdf-text-extract-rs",
  ]);
});

test("parseRepoHints drops topics, search, orgs, marketplace and non-GitHub URLs; strips .git", () => {
  assert.deepEqual(parseRepoHints(fixture("retry-node.txt")), [
    "sindresorhus/p-retry",
    "tim-kos/node-retry",
    "lifeomic/attempt",
  ]);
});

test("parseRepoHints reads bare owner/repo tokens and drops sponsors and features pages", () => {
  assert.deepEqual(parseRepoHints(fixture("tenacity-python.txt")), [
    "tenacity/tenacity",
    "jd/tenacity",
    "litl/backoff",
  ]);
});

test("parseRepoHints dedupes case-insensitively, keeping the first form", () => {
  assert.deepEqual(parseRepoHints("Sindresorhus/P-Retry and sindresorhus/p-retry, https://github.com/SINDRESORHUS/p-retry"), [
    "Sindresorhus/P-Retry",
  ]);
});

test("parseRepoHints caps the list at max (default 8)", () => {
  const text = Array.from({ length: 12 }, (_, i) => `https://github.com/owner${i}/repo${i}`).join("\n");
  assert.equal(parseRepoHints(text).length, 8);
  assert.deepEqual(parseRepoHints(text, 2), ["owner0/repo0", "owner1/repo1"]);
  assert.deepEqual(parseRepoHints(text, 0), []);
});

test("parseRepoHints ignores hosts and version-like tokens in prose (bare word/word is not filtered)", () => {
  // Bare "word/word" tokens are only checked for shape: "and/or" or "src/lib" would pass, by design.
  assert.deepEqual(parseRepoHints("see example.com/a/b and v1.2/x, and https://example.com/foo/bar."), []);
  assert.deepEqual(parseRepoHints("https://github.com/owner-only"), []);
  assert.deepEqual(parseRepoHints(""), []);
});

test("geminiRepoHints passes the question and mode 'repos' to ask and parses the reply", async () => {
  const calls: Array<[string, string]> = [];
  const hints = await geminiRepoHints(PDF, "rust", {
    ask: async (query, mode) => {
      calls.push([query, mode]);
      return { text: fixture("pdf-text-rust.txt") };
    },
  });
  assert.equal(calls.length, 1);
  assert.equal(calls[0][1], "repos");
  assert.match(calls[0][0], /PDF text extraction/);
  assert.equal(hints[0], "jrmuizel/pdf-extract");
  assert.equal(hints.length, 3);
});

test("geminiRepoHints gives [] when ask throws, rejects, or returns no text", async () => {
  assert.deepEqual(
    await geminiRepoHints(PDF, "rust", {
      ask: async () => {
        throw new Error("gemini_answer timed out after 120 s");
      },
    }),
    [],
  );
  assert.deepEqual(await geminiRepoHints(PDF, "rust", { ask: () => Promise.reject(new Error("down")) }), []);
  assert.deepEqual(await geminiRepoHints(PDF, "rust", { ask: async () => ({ text: 42 as unknown as string }) }), []);
});
