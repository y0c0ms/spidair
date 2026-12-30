import { test } from "node:test";
import assert from "node:assert/strict";
import { buildIndex, search, tokenize } from "./search.ts";
import { parseFrontmatter, skillEntry, parseRepo } from "./sources.ts";
import { fixtureJson, fixtureText } from "./fixtures/server.ts";
import type { SkillEntry } from "./types.ts";

function entry(over: Partial<SkillEntry> & { name: string; description: string }): SkillEntry {
  return {
    id: `${over.sourceRepo ?? "x/y"}#${over.path ?? `skills/${over.name}/SKILL.md`}`,
    sourceRepo: "x/y",
    path: `skills/${over.name}/SKILL.md`,
    ref: "main",
    stars: 0,
    updatedAt: "2026-01-01T00:00:00Z",
    harnessHints: [],
    origin: "curated",
    ...over,
  };
}

test("tokenize lower-cases, drops stopwords and short words, and folds plurals", () => {
  assert.deepEqual(tokenize("The PDFs: merge, split & a/b"), ["pdf", "merge", "split"]);
  assert.deepEqual(tokenize("Édition café 42"), ["édition", "café", "42"]);
  assert.deepEqual(tokenize("constructor"), ["constructor"]);
});

test("a name match ranks above the same word in the description only", () => {
  const index = buildIndex([
    entry({ name: "notes", description: "Summarise a pdf file into notes." }),
    entry({ name: "pdf", description: "Read and write files." }),
  ]);
  const hits = search(index, "pdf");
  assert.equal(hits[0].entry.name, "pdf");
  assert.deepEqual(hits[0].reasons, ["name: pdf", "path: pdf"]);
  assert.equal(hits[1].entry.name, "notes");
  assert.deepEqual(hits[1].reasons, ["description: pdf"]);
});

test("a multi-word query ranks the entry that matches both words first", () => {
  const index = buildIndex([
    entry({ name: "tables", description: "Extract tables from documents." }),
    entry({ name: "pdf-tables", description: "Extract tables from PDF files." }),
    entry({ name: "pdf", description: "Read PDF pages." }),
  ]);
  const hits = search(index, "pdf tables");
  assert.equal(hits[0].entry.name, "pdf-tables");
  assert.ok(hits.findIndex((h) => h.entry.name === "tables") > 0);
});

test("preferred sources rank first, even with a lower text score", () => {
  const index = buildIndex([
    entry({ name: "pdf", description: "pdf pdf pdf pdf reader.", sourceRepo: "other/one", stars: 9000 }),
    entry({ name: "reader", description: "Open a pdf.", sourceRepo: "addyosmani/agent-skills" }),
  ]);
  const hits = search(index, "pdf", { preferredSources: ["addyosmani/agent-skills"] });
  assert.equal(hits[0].entry.sourceRepo, "addyosmani/agent-skills");
  assert.ok(hits[0].reasons.includes("preferred source addyosmani/agent-skills"));
});

test("stars break ties between equal text matches, on a log scale", () => {
  const index = buildIndex([
    entry({ name: "pdf", description: "Read pdf.", sourceRepo: "a/one", stars: 10 }),
    entry({ name: "pdf", description: "Read pdf.", sourceRepo: "b/two", stars: 100000 }),
  ]);
  const hits = search(index, "pdf");
  assert.equal(hits[0].entry.sourceRepo, "b/two");
  assert.ok(hits[0].reasons.includes("100000 stars"));
  assert.ok(hits[0].score > hits[1].score);
});

test("entries with no matching word are left out, and the limit is respected", () => {
  const entries = Array.from({ length: 30 }, (_, i) => entry({ name: `pdf-${i}`, description: "pdf tool", stars: i }));
  entries.push(entry({ name: "unrelated", description: "Cooking recipes." }));
  const index = buildIndex(entries);
  const hits = search(index, "pdf", { limit: 5 });
  assert.equal(hits.length, 5);
  assert.ok(!hits.some((h) => h.entry.name === "unrelated"));
  assert.deepEqual(search(index, "zzzz"), []);
  assert.deepEqual(search(index, "the and of"), []);
  assert.deepEqual(search(index, ""), []);
});

test("the captured skills rank the Anthropic pdf skill first for pdf", () => {
  const repo = parseRepo(fixtureJson("anth-meta.json"));
  const addy = parseRepo(fixtureJson("addy-meta.json"));
  const files: [typeof repo, string, string][] = [
    [repo, "skills/pdf/SKILL.md", "raw-anth-skills_pdf.md"],
    [repo, "skills/docx/SKILL.md", "raw-anth-skills_docx.md"],
    [repo, "skills/mcp-builder/SKILL.md", "raw-anth-skills_mcp-builder.md"],
    [addy, "skills/spec-driven-development/SKILL.md", "raw-addy-spec-driven-development.md"],
    [addy, "skills/test-driven-development/SKILL.md", "raw-addy-test-driven-development.md"],
  ];
  const entries: SkillEntry[] = [];
  for (const [r, path, file] of files) {
    const e = skillEntry({ repo: r, path, fm: parseFrontmatter(fixtureText(file)), rootFiles: [], origin: "curated" });
    if (e) entries.push(e);
  }
  assert.equal(entries.length, 5);
  const hits = search(buildIndex(entries), "pdf files", { preferredSources: ["anthropics/skills", "addyosmani/agent-skills"] });
  assert.equal(hits[0].entry.name, "pdf");
  assert.ok(hits[0].reasons.some((r) => r.startsWith("name: pdf")));
});

test("search over 5000 entries stays under 20 ms per query", () => {
  // Deterministic data: a small vocabulary, mixed names, descriptions and star counts.
  const vocab = Array.from({ length: 400 }, (_, i) => `word${i.toString(36)}`);
  let seed = 7;
  const pick = (): string => {
    seed = (seed * 1103515245 + 12345) & 0x7fffffff;
    return vocab[seed % vocab.length];
  };
  const entries: SkillEntry[] = [];
  for (let i = 0; i < 5000; i++) {
    const words = (n: number): string => Array.from({ length: n }, pick).join(" ");
    entries.push(
      entry({
        name: `${words(2)}-${i}`,
        description: `Use when ${words(20)}.`,
        sourceRepo: `owner${i % 50}/repo${i % 97}`,
        path: `skills/s${i}/SKILL.md`,
        stars: (i * 37) % 200000,
      }),
    );
  }
  const index = buildIndex(entries);
  const queries = ["word1 word2 word3", "word10", "word200 word5", "word399 word0 word77 word12", "nothing matches here"];
  const times: number[] = [];
  for (let round = 0; round < 5; round++) {
    for (const q of queries) {
      const t0 = performance.now();
      search(index, q, { limit: 10, preferredSources: ["owner1/repo1"] });
      times.push(performance.now() - t0);
    }
  }
  times.sort((a, b) => a - b);
  const median = times[Math.floor(times.length / 2)];
  console.log(`search over 5000 entries: median ${median.toFixed(2)} ms, max ${times[times.length - 1].toFixed(2)} ms`);
  assert.ok(median < 20, `median ${median.toFixed(2)} ms is over 20 ms`);
});
