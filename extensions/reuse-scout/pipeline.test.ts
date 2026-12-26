// runScout with injected fetch, gh and ask (no network): instruction and limit paths, the report, the cache,
// failing sources, the license policy, cancel. A temp agentDir holds the cache; the clock is fixed.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { nameQuery, runScout, uniqueCandidates } from "./pipeline.ts";
import type { ReuseScoutDeps } from "./pipeline.ts";
import type { Candidate, PartSpec } from "./types.ts";

const fixture = (p: string) => readFileSync(new URL(`./fixtures/${p}`, import.meta.url), "utf8");
const NOW = Date.parse("2026-09-01T00:00:00Z");
const PARTS: PartSpec[] = [
  { name: "pdf text extraction", role: "extract plain text from PDF files" },
  { name: "fuzzy text find", role: "match a query against text lines with a fuzzy score" },
  { name: "retry with backoff", role: "retry a failing async call with exponential backoff" },
];

interface World {
  deps: ReuseScoutDeps;
  calls: { fetch: string[]; gh: string[][]; ask: string[] };
  dir: string;
}

// Registry, GitHub and Gemini stand-ins built from the fixtures. `failGh` and `failAsk` make those sources fail.
async function world(opts: { failGh?: boolean; failAsk?: boolean } = {}): Promise<World> {
  const calls = { fetch: [] as string[], gh: [] as string[][], ask: [] as string[] };
  const dir = await mkdtemp(join(tmpdir(), "reuse-scout-"));
  const reply = (body: string, status = 200) => new Response(body, { status });
  const fetch = async (input: string | URL | Request): Promise<Response> => {
    const url = String(input);
    calls.fetch.push(url);
    if (url.startsWith("https://crates.io/api/v1/crates?")) return reply(fixture("registries/crates-search.json"));
    if (url === "https://crates.io/api/v1/crates/lopdf") return reply(fixture("registries/crates-lopdf.json"));
    if (url.startsWith("https://registry.npmjs.org/-/v1/search")) return reply(fixture("registries/npm-search.json"));
    if (url === "https://registry.npmjs.org/fuse.js") return reply(fixture("registries/npm-fuse.json"));
    if (url === "https://pypi.org/pypi/pypdf/json") return reply(fixture("registries/pypi-pypdf.json"));
    return reply("{}", 404);
  };
  const gh = async (args: string[]): Promise<string> => {
    calls.gh.push(args);
    if (opts.failGh) throw new Error("gh failed: 1");
    if (args[0] === "search") return fixture("github/search-pdf-text-extraction.json");
    // gh api repos/<owner>/<repo>: the active fixture under the asked name; anything "missing" is Not Found.
    const slug = String(args[1]).replace(/^repos\//, "");
    if (slug.includes("missing")) throw new Error("gh failed: Not Found");
    const repo = JSON.parse(fixture("github/repo-active.json")) as Record<string, unknown>;
    return JSON.stringify({ ...repo, full_name: slug, html_url: `https://github.com/${slug}` });
  };
  const ask = async (query: string, mode: "repos") => {
    calls.ask.push(query);
    if (opts.failAsk) throw new Error("gemini_answer: browser search server unreachable");
    return { text: fixture("gemini/pdf-text-rust.txt") };
  };
  const deps: ReuseScoutDeps = { agentDir: dir, now: () => NOW, fetch, gh, ask, sleep: async () => {} };
  return { deps, calls, dir };
}

const total = (c: World["calls"]) => c.fetch.length + c.gh.length + c.ask.length;
const verdictLines = (out: string) => out.split("\n").filter((l) => l.startsWith("### "));

test("no parts: the split instruction, with no network call", async () => {
  const w = await world();
  try {
    const out = await runScout({ goal: "find fuzzy text", stack: "rust" }, w.deps);
    assert.match(out, /Split this goal into 3 to 6 parts/);
    assert.match(out, /stack: rust/);
    const empty = await runScout({ goal: "find fuzzy text", stack: "rust", parts: [] }, w.deps);
    assert.equal(empty, out);
    assert.equal(total(w.calls), 0);
  } finally {
    await rm(w.dir, { recursive: true, force: true });
  }
});

test("more than 6 parts: a one-line error, with no network call", async () => {
  const w = await world();
  try {
    const parts = Array.from({ length: 7 }, (_, i) => ({ name: `part ${i}`, role: "does a thing" }));
    const out = await runScout({ goal: "g", stack: "rust", parts }, w.deps);
    assert.equal(out.trim().split("\n").length, 1);
    assert.match(out, /at most 6 parts \(got 7\)/);
    assert.equal(total(w.calls), 0);
  } finally {
    await rm(w.dir, { recursive: true, force: true });
  }
});

test("three parts: one verdict line per part, in order, with a fixed timestamp", async () => {
  const w = await world();
  try {
    const out = await runScout({ goal: "search PDFs", stack: "rust", parts: PARTS }, w.deps);
    const lines = verdictLines(out);
    assert.equal(lines.length, 3);
    PARTS.forEach((p, i) => assert.match(lines[i] ?? "", new RegExp(`^### ${p.name}: (BORROW|KITBASH|WRITE)$`)));
    assert.match(out, /Stack: rust · cached: no · generated 2026-09-01T00:00:00\.000Z/);
    assert.ok(w.calls.ask.length >= 3, "Gemini asked once per part");
  } finally {
    await rm(w.dir, { recursive: true, force: true });
  }
});

test("a second identical run is served from the cache, with zero network calls", async () => {
  const w = await world();
  try {
    const first = await runScout({ goal: "search PDFs", stack: "rust", parts: PARTS }, w.deps);
    const before = total(w.calls);
    const second = await runScout({ goal: "search PDFs", stack: "rust", parts: PARTS }, w.deps);
    assert.equal(total(w.calls), before);
    assert.match(second, /cached: yes/);
    assert.deepEqual(verdictLines(second), verdictLines(first));
  } finally {
    await rm(w.dir, { recursive: true, force: true });
  }
});

test("failing GitHub and Gemini: the report still comes, with notes, and is not cached", async () => {
  const w = await world({ failGh: true, failAsk: true });
  try {
    const out = await runScout({ goal: "search PDFs", stack: "rust", parts: PARTS }, w.deps);
    assert.equal(verdictLines(out).length, 3);
    assert.match(out, /GitHub search failed/);
    assert.match(out, /Gemini repo hints failed/);
    // Nothing was cached, so a later run with working sources is a fresh one.
    const healthy = await world();
    const again = await runScout({ goal: "search PDFs", stack: "rust", parts: PARTS }, { ...w.deps, ...healthy.deps, agentDir: w.dir });
    assert.match(again, /cached: no/);
    await rm(healthy.dir, { recursive: true, force: true });
  } finally {
    await rm(w.dir, { recursive: true, force: true });
  }
});

test("license_policy ['GPL-2.0'] drops the MIT candidates, so every part is WRITE", async () => {
  const w = await world();
  try {
    const out = await runScout({ goal: "search PDFs", stack: "rust", parts: PARTS, license_policy: ["GPL-2.0"] }, w.deps);
    const lines = verdictLines(out);
    assert.equal(lines.length, 3);
    for (const l of lines) assert.match(l, /: WRITE$/);
    assert.equal((out.match(/no usable candidate/g) ?? []).length, 3);
  } finally {
    await rm(w.dir, { recursive: true, force: true });
  }
});

test("a cancelled request and an unexpected failure give short text, never a throw", async () => {
  const w = await world();
  try {
    const ctrl = new AbortController();
    ctrl.abort();
    assert.equal(await runScout({ goal: "g", stack: "rust", parts: PARTS }, w.deps, ctrl.signal), "reuse_scout cancelled.");
    const broken = await runScout({ goal: "g", stack: "rust", parts: PARTS }, { ...w.deps, now: () => { throw new Error("clock /secret/path"); } });
    assert.equal(broken, "reuse_scout failed: unexpected error. Try again, or split the goal differently.");
  } finally {
    await rm(w.dir, { recursive: true, force: true });
  }
});

test("nameQuery: name keywords (first 4) and the stack word, no role words", () => {
  const part = { name: "fuzzy matcher", role: "score a query against a line, subsequence and typo tolerant" };
  assert.equal(nameQuery(part, "rust"), "fuzzy matcher rust");
  assert.equal(nameQuery({ name: "PDF text extraction", role: "x" }, "rust"), "pdf text extraction rust");
  assert.equal(nameQuery({ name: "PDF text extraction of the pages", role: "x" }, "rust"), "pdf text extraction pages rust");
});

test("registry and GitHub searches use the name query, Gemini gets the full question", async () => {
  const w = await world();
  try {
    await runScout({ goal: "g", stack: "rust", parts: [PARTS[1] as PartSpec] }, w.deps);
    assert.ok(w.calls.fetch.some((u) => u.includes("q=fuzzy+text+find+rust")), "crates search by name");
    assert.ok(w.calls.gh.some((a) => a[0] === "search" && a[2] === "fuzzy text find rust"), "GitHub search by name");
    assert.ok(w.calls.ask.some((q) => q.includes("match a query against text lines")), "Gemini keeps the role");
  } finally {
    await rm(w.dir, { recursive: true, force: true });
  }
});

test("a named crate that exists is verified live: named, measured fit, shown in the report", async () => {
  const w = await world();
  try {
    const part: PartSpec = { name: "stream decoding", role: "Flate and LZW filters", candidates: ["lopdf"] };
    const out = await runScout({ goal: "g", stack: "rust", parts: [part] }, w.deps);
    assert.ok(w.calls.fetch.includes("https://crates.io/api/v1/crates/lopdf"), "the named crate is looked up by name");
    const line = out.split("\n").find((l) => l.includes("[lopdf](https://crates.io/crates/lopdf)"));
    assert.ok(line, "lopdf is in the top list");
    const fit = Number(/fit (\d\.\d\d)/.exec(line ?? "")?.[1]);
    // lopdf's description does not match 'stream decoding', so its measured fit is 0 (no floor for named candidates).
    assert.equal(fit, 0, `fit ${fit} is the measured fit`);
    assert.ok(!line?.includes("assumed"), "no 'assumed' text");
    assert.equal((out.match(/\[lopdf\]\(/g) ?? []).length, 1, "the named crate is not listed twice (searched copy deduped)");
  } finally {
    await rm(w.dir, { recursive: true, force: true });
  }
});

test("a named credible crate can be BORROW, with the caller's name as the best candidate", async () => {
  const w = await world();
  try {
    const part: PartSpec = { name: "PDF parser", role: "read PDF objects, xref and object streams", candidates: ["lopdf"] };
    // A second part that has no candidate, so the glue rule does not force the named part to WRITE.
    const other: PartSpec = { name: "retry with backoff", role: "retry a failing async call with exponential backoff" };
    const out = await runScout({ goal: "g", stack: "rust", parts: [part, other] }, w.deps);
    assert.match(out, /### PDF parser: BORROW/);
    assert.match(out, /- borrow lopdf/);
  } finally {
    await rm(w.dir, { recursive: true, force: true });
  }
});

test("a named name that does not exist is dropped with a note, never in the top list, and is not a failure", async () => {
  const w = await world();
  try {
    const part: PartSpec = { name: "stream decoding", role: "Flate and LZW filters", candidates: ["no-such-crate-zz", "  "] };
    const out = await runScout({ goal: "g", stack: "rust", parts: [part] }, w.deps);
    assert.match(out, /- 1 named candidates do not exist or failed/);
    assert.ok(!out.includes("no-such-crate-zz"), "the dropped name is not shown");
    assert.doesNotMatch(out, /lookup failed/);
    // A 'does not exist' is a normal result: the part is cached.
    const again = await runScout({ goal: "g", stack: "rust", parts: [part] }, w.deps);
    assert.match(again, /cached: yes/);
  } finally {
    await rm(w.dir, { recursive: true, force: true });
  }
});

test("named candidates are capped at 8; bare names on a stack with no registry are dropped with the note", async () => {
  const w = await world();
  try {
    const part: PartSpec = { name: "stream decoding", role: "Flate and LZW filters", candidates: ["lopdf", "a1", "a2", "a3", "a4", "a5", "a6", "a7", "a8"] };
    const out = await runScout({ goal: "g", stack: "go", parts: [part] }, w.deps);
    // 9 names given, 8 kept by the cap; none is a registry name on "go", so all 8 are dropped.
    assert.match(out, /- 8 named candidates do not exist or failed/);
    assert.equal(w.calls.fetch.filter((u) => u.startsWith("https://crates.io/api/v1/crates/")).length, 0);
  } finally {
    await rm(w.dir, { recursive: true, force: true });
  }
});

test("dedupe: a named candidate keeps named: true and its fields when a search hit has the same key", () => {
  const search: Candidate = { source: "crates", name: "oxc_parser", url: "https://crates.io/crates/oxc_parser", verified: true, downloads: 5, description: "search copy" };
  const named: Candidate = { source: "crates", name: "oxc_parser", url: "https://crates.io/crates/oxc_parser", verified: true, named: true, downloads: 13127154, description: "named copy" };
  // The search hit listed first: it must not overwrite the named candidate.
  const out = uniqueCandidates([search, named]);
  assert.equal(out.length, 1);
  assert.equal(out[0]?.named, true);
  assert.equal(out[0]?.downloads, 13127154);
  assert.equal(out[0]?.description, "named copy");
  // The named candidate listed first: the same result.
  assert.deepEqual(uniqueCandidates([named, search]), out);
  // Two search hits with one key: the first wins, and nothing gets named.
  const dupes = uniqueCandidates([search, { ...search, downloads: 9 }]);
  assert.equal(dupes.length, 1);
  assert.equal(dupes[0]?.named, undefined);
  assert.equal(dupes[0]?.downloads, 5);
});
