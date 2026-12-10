// Render: the split instruction and the markdown report (key lines, candidates, WRITE note).
import { test } from "node:test";
import assert from "node:assert/strict";
import type { PartResult, ScoredCandidate } from "./types.ts";
import { renderReport, splitInstruction } from "./render.ts";

const cand: ScoredCandidate = {
  source: "crates",
  name: "pdf-extract",
  url: "https://crates.io/crates/pdf-extract",
  license: "MIT",
  lastRelease: "2025-11-02T10:00:00Z",
  downloads: 100000,
  verified: true,
  score: 0.679,
  fit: 0.75,
  maintained: true,
  licenseOk: true,
  reasons: ["license MIT"],
};

const borrow: PartResult = {
  part: { name: "PDF text", role: "Extract text." },
  verdict: "BORROW",
  reasons: ["borrow pdf-extract", "best: pdf-extract, fit 0.75"],
  top: [cand, { ...cand, name: "other", url: "https://example.test/other", license: undefined, lastRelease: undefined, downloads: undefined, stars: 42, fit: 0.5, maintained: false }],
};

const write: PartResult = {
  part: { name: "Glue", role: "Join the parts." },
  verdict: "WRITE",
  reasons: ["no usable candidate"],
  top: [],
};

test("splitInstruction: asks for 3 to 6 parts then a second reuse_scout call", () => {
  const text = splitInstruction("Parse PDFs and export CSV", "rust");
  assert.match(text, /3 to 6 parts/);
  assert.match(text, /"name"/);
  assert.match(text, /"role"/);
  assert.match(text, /call reuse_scout again/);
  assert.match(text, /Parse PDFs and export CSV/);
  assert.match(text, /stack: rust/);
  assert.doesNotMatch(text, /BORROW|KITBASH|WRITE/);
});

test("renderReport: title, stack and cached line, generated time", () => {
  const out = renderReport("goal", "rust", [borrow, write], { cached: true, generatedAt: "2026-01-01T00:00:00Z" });
  assert.match(out, /^# reuse_scout: goal$/m);
  assert.match(out, /^Stack: rust · cached: yes · generated 2026-01-01T00:00:00Z$/m);
});

test("renderReport: per part heading and reasons as bullets", () => {
  const out = renderReport("goal", "rust", [borrow, write], { cached: false, generatedAt: "t" });
  assert.match(out, /^### PDF text: BORROW$/m);
  assert.match(out, /^- borrow pdf-extract$/m);
  assert.match(out, /^### Glue: WRITE$/m);
  assert.match(out, /cached: no/);
});

test("renderReport: candidate lines with '-' for unknown fields", () => {
  const out = renderReport("goal", "rust", [borrow], { cached: false, generatedAt: "t" });
  assert.match(
    out,
    /^- \[pdf-extract\]\(https:\/\/crates\.io\/crates\/pdf-extract\) · MIT · last release 2025-11-02 · 100000 downloads · fit 0\.75, maintained$/m,
  );
  assert.match(
    out,
    /^- \[other\]\(https:\/\/example\.test\/other\) · - · last release - · 42 stars · fit 0\.50, not maintained$/m,
  );
});

test("renderReport: at most 3 candidates per part", () => {
  const many = { ...borrow, top: [cand, cand, cand, cand] };
  const out = renderReport("goal", "rust", [many], { cached: false, generatedAt: "t" });
  assert.equal(out.split("\n").filter((l) => l.startsWith("- [pdf-extract]")).length, 3);
});

test("renderReport: WRITE note only when no part is WRITE", () => {
  const withWrite = renderReport("goal", "rust", [borrow, write], { cached: false, generatedAt: "t" });
  assert.doesNotMatch(withWrite, /WRITE must appear at least once/);
  const noWrite = renderReport("goal", "rust", [borrow], { cached: false, generatedAt: "t" });
  assert.match(noWrite, /WRITE must appear at least once/);
});
