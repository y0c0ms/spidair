// Verdict: hard domains, BORROW/KITBASH/WRITE thresholds, the no-usable case, enforceWrite.
import { test } from "node:test";
import assert from "node:assert/strict";
import type { PartResult, PartSpec, ScoredCandidate } from "./types.ts";
import { decide, enforceWrite, isCredible, isHardDomain } from "./verdict.ts";

const named = (c: Partial<ScoredCandidate> = {}) => ({ named: true, ...c });

const plain: PartSpec = { name: "Retry backoff", role: "Retry a call with exponential backoff." };
const pdf: PartSpec = { name: "PDF parsing", role: "Read pages." };

function sc(name: string, score: number, fit: number, over: Partial<ScoredCandidate> = {}): ScoredCandidate {
  return {
    source: "crates",
    name,
    url: `https://example.test/${name}`,
    verified: true,
    score,
    fit,
    maintained: true,
    licenseOk: true,
    reasons: [],
    ...over,
  };
}

test("isHardDomain: word-start keyword match in name or role", () => {
  assert.equal(isHardDomain(pdf), true);
  assert.equal(isHardDomain({ name: "Time zone", role: "convert" }), true);
  assert.equal(isHardDomain({ name: "Clock", role: "Read the tz database" }), true);
  assert.equal(isHardDomain({ name: "Images", role: "resize" }), true);
  assert.equal(isHardDomain(plain), false);
  assert.equal(isHardDomain({ name: "Stimulus", role: "dates" }), false);
});

test("decide: no usable candidate is WRITE", () => {
  const r = decide(plain, [sc("a", 0, 0.9), sc("b", 0, 0.9)]);
  assert.equal(r.verdict, "WRITE");
  assert.deepEqual(r.reasons, ["no usable candidate"]);
  assert.deepEqual(r.top, []);
  assert.equal(decide(plain, []).verdict, "WRITE");
});

test("decide: BORROW when fit >= 0.5 and score >= 0.6", () => {
  const r = decide(plain, [sc("lib", 0.6, 0.5)]);
  assert.equal(r.verdict, "BORROW");
  assert.equal(r.top.length, 1);
  assert.ok(r.reasons[0].includes("lib"));
});

test("decide: BORROW in a hard domain at fit >= 0.3 even with low score", () => {
  const r = decide(pdf, [sc("pdfium", 0.2, 0.3, { stars: 100 })]);
  assert.equal(r.verdict, "BORROW");
  // not credible (few stars or downloads, fit below 0.5): KITBASH instead
  assert.equal(decide(pdf, [sc("pdfium", 0.2, 0.3, { downloads: 2, maintained: false })]).verdict, "KITBASH");
});

test("decide: a plain part at fit 0.3 and low score is KITBASH", () => {
  const r = decide(plain, [sc("x", 0.3, 0.3)]);
  assert.equal(r.verdict, "KITBASH");
});

test("decide: KITBASH at fit 0.25..0.5 when BORROW is not met", () => {
  assert.equal(decide(plain, [sc("x", 0.7, 0.45)]).verdict, "KITBASH");
  assert.equal(decide(plain, [sc("x", 0.7, 0.25)]).verdict, "KITBASH");
});

test("decide: WRITE below fit 0.25 with the fixed reason", () => {
  const r = decide(plain, [sc("x", 0.9, 0.2)]);
  assert.equal(r.verdict, "WRITE");
  assert.equal(r.reasons[0], "no candidate covers the part");
  assert.equal(r.top.length, 1);
});

test("decide: best is the highest score, stable on ties, top at most 3 usable", () => {
  const r = decide(plain, [
    sc("low", 0.2, 0.9),
    sc("first", 0.8, 0.6),
    sc("second", 0.8, 0.6),
    sc("third", 0.7, 0.6),
    sc("fourth", 0.65, 0.6),
    sc("dead", 0, 0.9),
  ]);
  assert.equal(r.verdict, "BORROW");
  assert.deepEqual(r.top.map((c) => c.name), ["first", "second", "third"]);
  assert.ok(r.reasons[0].includes("first"));
});

test("decide: reasons name the best candidate and its facts", () => {
  const r = decide(plain, [sc("lib", 0.61, 0.5, { maintained: false })]);
  assert.ok(r.reasons.some((x) => x.includes("lib") && x.includes("fit 0.50") && x.includes("score 0.610")));
  assert.ok(r.reasons.some((x) => x.includes("not maintained")));
});

test("isCredible: 100+ stars, 5000+ downloads, or fit >= 0.5 and maintained", () => {
  assert.equal(isCredible(sc("a", 0.9, 0.9, { stars: 100, maintained: false })), true);
  assert.equal(isCredible(sc("a", 0.9, 0.9, { downloads: 5000, maintained: false })), true);
  assert.equal(isCredible(sc("a", 0.9, 0.5, { maintained: true })), true);
  assert.equal(isCredible(sc("a", 0.9, 0.9, { stars: 99, downloads: 4999, maintained: false })), false);
  assert.equal(isCredible(sc("a", 0.9, 0.49, { maintained: true })), false);
});

test("decide: a 2-download crate that fits well (unmaintained) is KITBASH, not BORROW", () => {
  const r = decide(plain, [sc("tiny", 0.7, 0.9, { downloads: 2, maintained: false })]);
  assert.equal(r.verdict, "KITBASH");
  assert.ok(r.reasons[0].includes("few stars or downloads"));
});

test("decide: a credible candidate that fits well is BORROW", () => {
  assert.equal(decide(plain, [sc("big", 0.7, 0.9, { downloads: 6000, maintained: false })]).verdict, "BORROW");
  assert.equal(decide(plain, [sc("big", 0.7, 0.9, { stars: 150, maintained: false })]).verdict, "BORROW");
});

test("decide: role words alone (fit 0.26) do not reach BORROW", () => {
  const r = decide(plain, [sc("roles", 0.9, 0.26, { stars: 5000 })]);
  assert.notEqual(r.verdict, "BORROW");
  assert.equal(r.verdict, "KITBASH");
});

test("decide: a near match with no credibility is KITBASH and says why", () => {
  const r = decide(plain, [sc("near", 0.7, 0.8, { downloads: 10, maintained: false })]);
  assert.equal(r.verdict, "KITBASH");
  assert.equal(r.reasons[0], "best fit covers the part but it has few stars or downloads: adapt the approach");
});

function res(name: string, verdict: PartResult["verdict"], topScore: number | null, part: PartSpec = plain): PartResult {
  return {
    part: { ...part, name },
    verdict,
    reasons: ["r"],
    top: topScore === null ? [] : [sc("c", topScore, 0.6)],
  };
}

const GLUE_REASON = "our code: the wiring of the parts above into this goal (the WRITE that is always ours)";

test("enforceWrite: keeps results when one is already WRITE", () => {
  const input = [res("a", "BORROW", 0.9), res("b", "WRITE", 0.1)];
  const out = enforceWrite(input);
  assert.deepEqual(out, input);
  assert.equal(out[1].reasons[0], "r");
});

test("enforceWrite: empty stays empty", () => {
  assert.deepEqual(enforceWrite([]), []);
});

test("enforceWrite: all-BORROW gets one appended glue WRITE; the BORROW parts keep BORROW", () => {
  const input = [res("a", "BORROW", 0.9), res("c", "BORROW", 0.5), res("pdf", "BORROW", 0.1, pdf)];
  const out = enforceWrite(input);
  assert.deepEqual(out.map((r) => r.verdict), ["BORROW", "BORROW", "BORROW", "WRITE"]);
  assert.deepEqual(out.slice(0, 3), input, "the other results are unchanged");
  assert.deepEqual(out[3], {
    part: { name: "integration glue", role: "wire the chosen parts together for this goal" },
    verdict: "WRITE",
    reasons: [GLUE_REASON],
    top: [],
  });
});

test("enforceWrite: a KITBASH or BORROW is never flipped; the glue is appended", () => {
  const input = [res("b", "BORROW", 0.2), res("k", "KITBASH", 0.9)];
  const out = enforceWrite(input);
  assert.deepEqual(out.map((r) => r.verdict), ["BORROW", "KITBASH", "WRITE"]);
  assert.deepEqual(out.slice(0, 2), input);
});

test("enforceWrite: a named credible BORROW is kept as BORROW; the glue is appended", () => {
  const flate = res("stream decoding", "BORROW", 0.9);
  flate.top = [sc("flate2", 0.9, 0.3, { ...named(), downloads: 6000000 })];
  const out = enforceWrite([flate]);
  assert.deepEqual(out.map((r) => r.verdict), ["BORROW", "WRITE"]);
  assert.equal(out[0], flate);
  assert.equal(out[1].part.name, "integration glue");
});
