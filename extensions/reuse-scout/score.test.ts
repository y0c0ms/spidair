// Scoring: keywords, fit, maintained, popularity, fork, unusable cases and reasons.
import { test } from "node:test";
import assert from "node:assert/strict";
import type { Candidate, PartSpec } from "./types.ts";
import { fitOf, keywordsOf, nameKeywordsOf, roleKeywordsOf, scoreCandidate } from "./score.ts";

const NOW = Date.parse("2026-01-01T00:00:00Z");
const ctx = { allow: ["MIT", "Apache-2.0"], now: NOW };
const part: PartSpec = { name: "PDF text extraction", role: "Extract the text layer from each page." };

function cand(over: Partial<Candidate> = {}): Candidate {
  return {
    source: "crates",
    name: "pdf-extract",
    url: "https://crates.io/crates/pdf-extract",
    description: "Extract text from PDF files",
    license: "MIT",
    lastRelease: "2025-11-02",
    downloads: 100000,
    verified: true,
    ...over,
  };
}

test("keywordsOf: lowercase, length >= 3, stopwords and duplicates removed", () => {
  assert.deepEqual(keywordsOf(part), ["pdf", "text", "extraction", "extract", "layer", "page"]);
  assert.deepEqual(keywordsOf({ name: "A", role: "the and for" }), []);
});

test("name and role keywords: role words that the name already has are not role keywords", () => {
  assert.deepEqual(nameKeywordsOf(part), ["pdf", "text", "extraction"]);
  assert.deepEqual(roleKeywordsOf(part), ["extract", "layer", "page"]);
});

test("fit: name keywords weigh 0.7, role keywords 0.3", () => {
  // name: pdf, text, extraction all found (1.0); role: extract found, layer and page not (1/3)
  // 0.7 * 1 + 0.3 * 1/3 = 0.8
  const s = scoreCandidate(cand(), part, ctx);
  assert.equal(s.fit, 0.8);
  assert.equal(s.licenseOk, true);
  assert.equal(s.maintained, true);
  assert.ok(s.reasons.includes("license MIT"));
  assert.ok(s.reasons.includes("last release 2025-11-02"));
  assert.ok(s.reasons.includes("fit 0.80"));
});

test("fit: a name-matching candidate (nucleo-like) is near-exact for 'fuzzy matcher'", () => {
  const fuzzy: PartSpec = {
    name: "fuzzy matcher",
    role: "score a query against a line, subsequence and typo tolerant",
  };
  const nucleo = cand({
    name: "helix-editor/nucleo",
    description: "Plug and play high performance fuzzy matcher",
    downloads: undefined,
    stars: 1525,
  });
  assert.ok(fitOf(nucleo, fuzzy) >= 0.7);
});

test("fit: role words alone do not give a near match", () => {
  const fuzzy: PartSpec = {
    name: "fuzzy matcher",
    role: "score a query against a line, subsequence and typo tolerant",
  };
  const roleOnly = cand({ name: "line-tools", description: "score query against line subsequence typo tolerant" });
  assert.ok(fitOf(roleOnly, fuzzy) < 0.5);
});

test("fit: stem match, a keyword matches a word that starts with its first 5 characters", () => {
  const searchPart: PartSpec = { name: "text search", role: "" };
  // no role words, so the name share is all there is: 0.7 * 1 (roleShare 0 when there are no role keywords)
  // 'search' (6 letters) matches 'searches' by its stem 'searc'
  assert.equal(fitOf(cand({ name: "grep-tool", description: "searches text" }), searchPart), 0.7);
  // 'text' (4 letters) matches only the exact word, so 'texts' does not count: 0.7 * 1/2
  assert.equal(fitOf(cand({ name: "grep-tool", description: "searches texts" }), searchPart), 0.35);
});

test("fit is 0 with no keywords", () => {
  const s = scoreCandidate(cand(), { name: "a", role: "to be" }, ctx);
  assert.equal(s.fit, 0);
  assert.equal(s.score > 0, true);
});

test("maintained: within 365 days true, older or unknown false", () => {
  const old = scoreCandidate(cand({ lastRelease: "2024-12-31" }), part, ctx);
  assert.equal(old.maintained, false);
  assert.ok(old.reasons.some((r) => r.startsWith("stale: last release")));
  const unknown = scoreCandidate(cand({ lastRelease: undefined }), part, ctx);
  assert.equal(unknown.maintained, false);
  const bad = scoreCandidate(cand({ lastRelease: "not a date" }), part, ctx);
  assert.equal(bad.maintained, false);
});

test("popularity: max of stars and downloads terms, capped at 1", () => {
  const none = scoreCandidate(cand({ downloads: undefined }), part, ctx);
  const big = scoreCandidate(cand({ downloads: 10 ** 9 }), part, ctx);
  assert.ok(big.score > none.score);
  const cappedStars = scoreCandidate(cand({ stars: 10 ** 9, downloads: undefined }), part, ctx);
  // fit 0.8: 0.45*0.8 + 0.2 + 0.25*1 + 0.1 = 0.91
  assert.equal(cappedStars.score, 0.91);
});

test("fork lowers the score and is reported", () => {
  const plain = scoreCandidate(cand(), part, ctx);
  const fork = scoreCandidate(cand({ fork: true }), part, ctx);
  assert.equal(Math.round((plain.score - fork.score) * 1000), 100);
  assert.ok(fork.reasons.includes("fork"));
});

test("score is the weighted sum rounded to 3 decimals", () => {
  // fit 0.8, maintained, downloads 100000 -> log10(100001)/7 = 0.71429; stars none
  // 0.45*0.8 + 0.2 + 0.25*0.71429 + 0.1 = 0.83857 -> 0.839
  assert.equal(scoreCandidate(cand(), part, ctx).score, 0.839);
});

test("unusable: not verified", () => {
  const s = scoreCandidate(cand({ verified: false }), part, ctx);
  assert.equal(s.score, 0);
  assert.equal(s.fit, 0);
  assert.ok(s.reasons.includes("not verified"));
});

test("unusable: dropReason set", () => {
  const s = scoreCandidate(cand({ dropReason: "does not exist" }), part, ctx);
  assert.equal(s.score, 0);
  assert.equal(s.fit, 0);
  assert.ok(s.reasons.includes("dropped: does not exist"));
});

test("unusable: archived", () => {
  const s = scoreCandidate(cand({ archived: true }), part, ctx);
  assert.equal(s.score, 0);
  assert.ok(s.reasons.includes("archived"));
});

test("unusable: license not allowed or unknown", () => {
  const gpl = scoreCandidate(cand({ license: "GPL-3.0-only" }), part, ctx);
  assert.equal(gpl.score, 0);
  assert.equal(gpl.licenseOk, false);
  assert.ok(gpl.reasons.includes("license not allowed: GPL-3.0-only"));
  const none = scoreCandidate(cand({ license: undefined }), part, ctx);
  assert.equal(none.score, 0);
  assert.ok(none.reasons.includes("license not allowed: unknown"));
});

test("unusable keeps maintained as computed", () => {
  const s = scoreCandidate(cand({ archived: true }), part, ctx);
  assert.equal(s.maintained, true);
});

test("named and verified, not matching the part: fit is measured (low, not a 0.5 floor), no 'assumed' text", () => {
  const far: PartSpec = { name: "stream decoding", role: "Flate and LZW filters" };
  const desc = "A Rust library for PDF document manipulation.";
  const plain = scoreCandidate(cand({ name: "lopdf", description: desc }), far, ctx);
  assert.equal(plain.fit, 0);
  const named = scoreCandidate(cand({ name: "lopdf", named: true, description: desc }), far, ctx);
  assert.equal(named.fit, fitOf(cand({ name: "lopdf", description: desc }), far));
  assert.equal(named.fit, 0);
  assert.ok(named.score > 0);
  assert.ok(named.reasons.includes("named by the caller, verified live"));
  assert.ok(!named.reasons.some((r) => r.includes("assumed")));
  assert.ok(named.reasons.includes("fit 0.00"));
});

test("named and verified, matching the part: fit equals the unnamed fit for the same candidate", () => {
  const plain = scoreCandidate(cand(), part, ctx);
  const named = scoreCandidate(cand({ named: true }), part, ctx);
  assert.equal(named.fit, plain.fit);
  assert.equal(named.fit, 0.8);
  assert.equal(named.score, plain.score);
  assert.ok(named.reasons.includes("named by the caller, verified live"));
  assert.ok(!named.reasons.some((r) => r.includes("assumed")));
});

test("named but not verified stays unusable: score 0, no fit floor", () => {
  const far: PartSpec = { name: "stream decoding", role: "Flate and LZW filters" };
  const s = scoreCandidate(cand({ name: "no-such", named: true, verified: false, dropReason: "does not exist" }), far, ctx);
  assert.equal(s.score, 0);
  assert.equal(s.fit, 0);
});
