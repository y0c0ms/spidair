# reuse_scout live demo

Date: 2026-11-28 (UTC, from the machine clock; this round of runs started 2026-11-28T19:05Z on commit 3bd5cc1d, branch harness/reuse-scout).
Command: `node --experimental-strip-types ~/works/reuse-demo/run-named.mjs <1|2|3>` (driver below, kept outside the repo; it calls `runScout` with real deps: default fetch, default gh runner, default Gemini ask, default agentDir).
Live caveat: these are LIVE results from GitHub, crates.io and Gemini. They drift: stars, releases, licenses, fit and verdicts change between runs. Treat them as a snapshot, not a ruling. Every Q output below is pasted verbatim from the run (only the auto-generated `# reuse_scout: ...` title line is dropped, the title is the question heading above it).
Run note: the reuse_scout cache was moved aside before these runs to `~/.config/spidair/agent/reuse-scout/cache-before-live-demo-2026-11-28T190522Z`, so every part is a fresh search: all say `cached: no`.

## What changed

The rules below are the ones `verdict.ts` implements now (the glue rule replaced the old flip).

- Ranking: caller-named candidates that verified live rank first (by score), then search-found candidates (by score). A named candidate does not lose to a search hit with more downloads.
- Fit: measured for every candidate, named or found, as the share of the part's keywords found in the candidate's name and description. There is no assumed 0.5 floor for named candidates; a named candidate with fit 0.00 shows 0.00.
- Credible: 100+ stars, or 5000+ downloads, or fit 0.5+ and maintained.
- BORROW: the best is credible, is named or has fit 0.5+, and has score 0.6+. In a hard domain (pdf, parser, codec, encoding, xml, zip, and similar words in the part name or role), a credible best with fit 0.3+ is enough.
- KITBASH: when not BORROW, the best has fit 0.25+ or is a named candidate.
- WRITE: no usable candidate, or the best has fit under 0.25 and is not named.
- Glue: when no part is WRITE, one synthetic part "integration glue" is APPENDED as WRITE. No BORROW or KITBASH part is flipped. (The old rule that flipped a BORROW to WRITE is gone.)

## Q1 fuzzy text find in Rust

Stack: rust · cached: no · generated 2026-11-28T19:05:30.492Z

### fuzzy matcher: BORROW
- borrow skim
- best: skim, fit 0.35, score 0.684, maintained
- [skim](https://crates.io/crates/skim) · MIT · last release 2026-10-27 · 2209149 downloads · fit 0.35, maintained
- [fuzzy-matcher](https://crates.io/crates/fuzzy-matcher) · MIT · last release 2020-10-04 · 40157836 downloads · fit 0.70, not maintained
- [nucleo](https://crates.io/crates/nucleo) · MPL-2.0 · last release 2024-04-02 · 2011367 downloads · fit 0.70, not maintained

### file text search: BORROW
- borrow ignore
- best: ignore, fit 0.35, score 0.708, maintained
- [ignore](https://crates.io/crates/ignore) · Unlicense OR MIT · last release 2026-11-22 · 224959755 downloads · fit 0.35, maintained
- [grep-searcher](https://crates.io/crates/grep-searcher) · Unlicense OR MIT · last release 2026-11-22 · 25847453 downloads · fit 0.23, maintained
- [ripgrep](https://crates.io/crates/ripgrep) · Unlicense OR MIT · last release 2026-11-22 · 1693915 downloads · fit 0.29, maintained

### match ranking and output: KITBASH
- kitbash skim
- best: skim, fit 0.00, score 0.527, maintained
- [skim](https://crates.io/crates/skim) · MIT · last release 2026-10-27 · 2209149 downloads · fit 0.00, maintained
- [nucleo](https://crates.io/crates/nucleo) · MPL-2.0 · last release 2024-04-02 · 2011367 downloads · fit 0.31, not maintained
- [BurntSushi/ripgrep](https://github.com/BurntSushi/ripgrep) · Unlicense · last release 2026-11-24 · 70424 stars · fit 0.00, maintained

### integration glue: WRITE
- our code: the wiring of the parts above into this goal (the WRITE that is always ours)


## Q2 PDF text extraction in Rust

Stack: rust · cached: no · generated 2026-11-28T19:05:43.463Z

### PDF parser: BORROW
- borrow lopdf
- best: lopdf, fit 0.35, score 0.708, maintained
- [lopdf](https://crates.io/crates/lopdf) · MIT · last release 2026-11-04 · 33666205 downloads · fit 0.35, maintained
- [pdf-extract](https://crates.io/crates/pdf-extract) · MIT · last release 2026-09-16 · 9128571 downloads · fit 0.35, maintained
- [pdfium-render](https://crates.io/crates/pdfium-render) · MIT OR Apache-2.0 · last release 2026-11-21 · 4347013 downloads · fit 0.35, maintained

### stream decoding: BORROW
- borrow flate2
- best: flate2, fit 0.45, score 0.753, maintained
- [flate2](https://crates.io/crates/flate2) · MIT OR Apache-2.0 · last release 2026-11-06 · 905610164 downloads · fit 0.45, maintained
- [weezl](https://crates.io/crates/weezl) · MIT OR Apache-2.0 · last release 2026-05-15 · 205443083 downloads · fit 0.10, maintained
- [miniz_oxide](https://crates.io/crates/miniz_oxide) · MIT OR Zlib OR Apache-2.0 · last release 2026-03-13 · 1187168516 downloads · fit 0.00, maintained

### text content extraction: BORROW
- borrow pdf-extract
- best: pdf-extract, fit 0.47, score 0.760, maintained
- [pdf-extract](https://crates.io/crates/pdf-extract) · MIT · last release 2026-09-16 · 9128571 downloads · fit 0.47, maintained
- [pdf_oxide](https://crates.io/crates/pdf_oxide) · MIT OR Apache-2.0 · last release 2026-09-08 · 1791300 downloads · fit 0.47, maintained
- [lopdf](https://crates.io/crates/lopdf) · MIT · last release 2026-11-04 · 33666205 downloads · fit 0.00, maintained

### reading order: KITBASH
- kitbash lopdf
- best: lopdf, fit 0.00, score 0.550, maintained
- [lopdf](https://crates.io/crates/lopdf) · MIT · last release 2026-11-04 · 33666205 downloads · fit 0.00, maintained
- [pdf-extract](https://crates.io/crates/pdf-extract) · MIT · last release 2026-09-16 · 9128571 downloads · fit 0.00, maintained
- [rev_buf_reader](https://crates.io/crates/rev_buf_reader) · Apache-2.0 OR MIT · last release 2022-01-31 · 1091289 downloads · fit 0.70, not maintained

### integration glue: WRITE
- our code: the wiring of the parts above into this goal (the WRITE that is always ours)


## Q3 TypeScript-to-Rust extension conversion

Stack: rust · cached: no · generated 2026-11-28T19:05:56.762Z

### TypeScript source analysis: KITBASH
- kitbash oxc_parser
- best: oxc_parser, fit 0.05, score 0.573, maintained
- [oxc_parser](https://crates.io/crates/oxc_parser) · MIT · last release 2026-11-23 · 13127154 downloads · fit 0.05, maintained
- [swc_ecma_parser](https://crates.io/crates/swc_ecma_parser) · Apache-2.0 · last release 2026-11-23 · 45800296 downloads · fit 0.05, maintained
- [ezno](https://crates.io/crates/ezno) · MIT · last release 2024-11-13 · 27696 downloads · fit 0.23, not maintained

### JavaScript runtime for extension logic: BORROW
- borrow deno_core
- best: deno_core, fit 0.45, score 0.753, maintained
- [deno_core](https://crates.io/crates/deno_core) · MIT · last release 2026-10-21 · 10958206 downloads · fit 0.45, maintained
- [boa_engine](https://crates.io/crates/boa_engine) · Unlicense OR MIT · last release 2026-08-28 · 6973260 downloads · fit 0.27, maintained
- [rquickjs](https://crates.io/crates/rquickjs) · MIT · last release 2026-11-27 · 8521261 downloads · fit 0.18, maintained

### event replay harness: KITBASH
- kitbash codecoradev/tole
- best: codecoradev/tole, fit 0.47, score 0.530, maintained
- [codecoradev/tole](https://github.com/codecoradev/tole) · MIT · last release 2026-11-28 · 1 stars · fit 0.47, maintained
- [saltnpepper97/eventline](https://github.com/saltnpepper97/eventline) · MIT · last release 2026-10-16 · 2 stars · fit 0.33, maintained
- [photon-grove/evt](https://github.com/photon-grove/evt) · Apache-2.0 · last release 2026-11-23 · 0 stars · fit 0.28, maintained

### Rust code emitter: BORROW
- borrow syn
- best: syn, fit 0.47, score 0.762, maintained
- [syn](https://crates.io/crates/syn) · MIT OR Apache-2.0 · last release 2026-11-09 · 3244819663 downloads · fit 0.47, maintained
- [quote](https://crates.io/crates/quote) · MIT OR Apache-2.0 · last release 2026-07-19 · 2068954392 downloads · fit 0.00, maintained
- [prettyplease](https://crates.io/crates/prettyplease) · MIT OR Apache-2.0 · last release 2026-07-18 · 642607128 downloads · fit 0.00, maintained

### integration glue: WRITE
- our code: the wiring of the parts above into this goal (the WRITE that is always ours)


## Read these before trusting the verdicts

Fact check, per verdict, against the numbers in the output above. "Rule-consistent" means the verdict follows from the printed license, releases, downloads, fit and score. Whether the candidate really does the part's job is a separate question, and the output cannot answer it; I say so where it matters.

Q1 fuzzy text find in Rust
- fuzzy matcher: BORROW skim. License MIT, last release 2026-10-27, 2,209,149 downloads, fit 0.35, maintained, score 0.684. Rule-consistent (named, credible, score 0.6+). Borderline: fit 0.35 is weak and the score is only 0.08 over the line. fuzzy-matcher (MIT, 40M downloads, fit 0.70) is named and credible too, but it is not maintained (last release 2020-10-04), so it scored below skim. That is the rule working, not an error. Check skim by hand before borrowing: it is a fuzzy finder crate and the output does not show that its matcher API is usable on its own.
- file text search: BORROW ignore. Unlicense OR MIT, last release 2026-11-22, 224,959,755 downloads, fit 0.35. Rule-consistent, but I think this verdict is WRONG for the part as written. The part is "walk a directory and scan files for matches". `ignore` covers the directory walk (gitignore-aware), not the scan. The output's own grep-searcher (Unlicense OR MIT, 25.8M downloads, fit 0.23) is the scan half. The part needs both, so it is a KITBASH at best, not a BORROW of one crate. (This comes from what the crates do, not from the output.)
- match ranking and output: KITBASH skim. Not BORROW because the best's score is 0.527, under 0.6. Skim is named and credible, so KITBASH is the rule's outcome. Fit 0.00 means skim's name and description share no keyword with "order and print matching lines". Verdict is fine as a "look at it" but gives no reuse guidance; the part is better read as ordinary code.

Q2 PDF text extraction in Rust
- PDF parser: BORROW lopdf. MIT, last release 2026-11-04, 33,666,205 downloads, fit 0.35, maintained, score 0.708. Rule-consistent, and lopdf is a PDF object/xref parser, so it fits the role.
- stream decoding: BORROW flate2. MIT OR Apache-2.0, last release 2026-11-06, 905,610,164 downloads, fit 0.45, maintained, score 0.753. Rule-consistent. Partly right: the role says "Flate and LZW filters", and flate2 does Flate only. LZW is weezl (fit 0.10, 205M downloads); the BORROW covers half the part. Not a wrong verdict, but the part is not fully borrowed.
- text content extraction: BORROW pdf-extract. MIT, last release 2026-09-16, 9,128,571 downloads, fit 0.47, maintained, score 0.760. Rule-consistent, and pdf-extract is a text extraction crate, so the fit is plausible. Whether it reads ToUnicode maps correctly is not shown by the output; test it on a real file.
- reading order: KITBASH lopdf. lopdf is named, credible (33M downloads), but its score is 0.550 (fit 0.00), under 0.6, so it is KITBASH and not BORROW. The verdict is weak: lopdf does not do reading order, and fit 0.00 says so. I would not treat this as a borrowable part; write the ordering (text blocks to lines) ourselves over the extracted text. The named list for this part was lopdf and pdf-extract only.

Q3 TypeScript-to-Rust extension conversion
- TypeScript source analysis: KITBASH oxc_parser. oxc_parser is named and credible (MIT, last release 2026-11-23, 13,127,154 downloads), but fit 0.05 pulls the score to 0.573, under 0.6, so the rule gives KITBASH. I think this is WRONG in the direction of understatement: a TypeScript AST parser is what oxc_parser is, and the fit number only reflects that the role words do not appear in its name or description. A reviewer should treat this part as BORROW oxc_parser (or swc_ecma_parser, 45.8M downloads, Apache-2.0, same fit). The rule's keyword fit is the problem here, not the candidate.
- JavaScript runtime for extension logic: BORROW deno_core. MIT, last release 2026-10-21, 10,958,206 downloads, fit 0.45, maintained, score 0.753. Rule-consistent. deno_core embeds V8, a heavy dependency; rquickjs (MIT, fit 0.18) and boa_engine (fit 0.27) are the lighter alternatives in the same output. The verdict says nothing about weight, so decide that yourself.
- event replay harness: KITBASH codecoradev/tole (MIT, last release 2026-11-28, 1 star, fit 0.47, score 0.530). No candidates were named, so this is the search's best, with 1 star, and it is not credible (under 100 stars, under 5000 downloads). KITBASH from fit 0.47 with one star is a weak basis; I would read this part as WRITE. The verdict is rule-consistent, but I would not reuse tole on this evidence.
- Rust code emitter: BORROW syn. MIT OR Apache-2.0, last release 2026-11-09, 3,244,819,663 downloads, fit 0.47, maintained, score 0.762. I think this verdict is WRONG. syn parses Rust source; the part is "generate Rust code and a plugin scaffold". The code generator in the output is quote (fit 0.00, 2.07B downloads), which pairs with syn in most proc-macro code. syn was picked on keyword fit (0.47) and score, not on what it does. The part should be BORROW quote (with prettyplease for formatting), not syn.

Flagged as wrong (my judgment, with the reason above):
- Q1 file text search: BORROW ignore. Covers the walk, not the scan. Should be KITBASH (ignore + grep-searcher).
- Q2 stream decoding: BORROW flate2 is right for Flate but leaves LZW (weezl) out. Partial, not wrong.
- Q3 Rust code emitter: BORROW syn. Wrong crate: syn parses, quote generates. Should be BORROW quote.
- Q3 TypeScript source analysis: KITBASH oxc_parser. Understated by the fit measure; should be BORROW oxc_parser.

Flagged as weak but rule-consistent: Q1 fuzzy matcher (skim, fit 0.35, score 0.684), Q2 reading order (KITBASH lopdf, fit 0.00), Q3 event replay harness (KITBASH tole, 1 star).

Overall: the glue rule now does what the code says (it appended one WRITE part to Q1, Q2 and Q3, and flipped nothing). The fit measure for named candidates is keyword-based, and it is the weak point: it gives oxc_parser 0.05 on a parser role, syn 0.47 on a generator role, and quote 0.00 on that same generator role. Do not borrow on a verdict from this run without reading the crate.

Driver (`~/works/reuse-demo/run-named.mjs`, kept outside the repo; same questions and deps as the earlier driver, plus a usage check; moved to this path):

```js
import { runScout } from "/home/user/src/dev/harness_reuse-scout/extensions/reuse-scout/pipeline.ts";

const QUESTIONS = {
  1: { goal: "fuzzy text find in Rust", stack: "rust", parts: [
    { name: "fuzzy matcher", role: "score a query against a line, subsequence and typo tolerant", candidates: ["nucleo", "nucleo-matcher", "fuzzy-matcher", "skim"] },
    { name: "file text search", role: "walk a directory and scan files for matches", candidates: ["grep-searcher", "grep-regex", "ignore", "ripgrep"] },
    { name: "match ranking and output", role: "order and print matching lines", candidates: ["skim", "nucleo"] },
  ] },
  2: { goal: "PDF text extraction in Rust", stack: "rust", parts: [
    { name: "PDF parser", role: "read PDF objects, xref and object streams", candidates: ["lopdf", "pdf-extract", "pdfium-render", "pdf-rs/pdf"] },
    { name: "stream decoding", role: "Flate and LZW filters", candidates: ["flate2", "miniz_oxide", "weezl"] },
    { name: "text content extraction", role: "glyph to Unicode via ToUnicode maps, text operators", candidates: ["pdf-extract", "lopdf", "pdf_oxide"] },
    { name: "reading order", role: "order text blocks into lines", candidates: ["pdf-extract", "lopdf"] },
  ] },
  3: { goal: "TypeScript-to-Rust extension conversion", stack: "rust", parts: [
    { name: "TypeScript source analysis", role: "parse a TypeScript extension file and walk its AST", candidates: ["oxc_parser", "swc_ecma_parser", "ezno"] },
    { name: "JavaScript runtime for extension logic", role: "run the extension's JavaScript inside Rust", candidates: ["rquickjs", "boa_engine", "deno_core"] },
    { name: "event replay harness", role: "replay recorded JSONL session events and compare outputs", candidates: [] },
    { name: "Rust code emitter", role: "generate Rust code and a plugin scaffold from the analysis", candidates: ["quote", "prettyplease", "syn"] },
  ] },
};

const n = Number(process.argv[2]);
if (!QUESTIONS[n]) {
  process.stderr.write("usage: run-named.mjs <1|2|3>\n");
  process.exit(2);
}
const t0 = Date.now();
const out = await runScout(QUESTIONS[n], {});
process.stdout.write(out + "\n");
process.stderr.write(`Q${n} done in ${((Date.now() - t0) / 1000).toFixed(1)}s\n`);
```
