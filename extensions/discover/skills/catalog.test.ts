import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { defaultAgentDir, loadSkillsConfig, SKILLS_DEFAULTS, SkillCatalog, skillKey, type SkillsConfig } from "./catalog.ts";
import { RequestBudget, Sources } from "./sources.ts";
import type { SkillEntry } from "./types.ts";
import { githubRouter, json, startServer, type Router } from "./fixtures/server.ts";

const NOW = Date.parse("2026-11-22T18:00:00Z");
const DAY = 86_400_000;
const RESET_EPOCH = 1795372614;
const ADDY = "addyosmani/agent-skills";
const ANTH = "anthropics/skills";

// Preferred sources only, so a run touches exactly the two captured repos.
function cfg(over: Partial<SkillsConfig> = {}): SkillsConfig {
  return { ...SKILLS_DEFAULTS, preferredSources: [ADDY, ANTH], curatedRepos: [], ...over };
}

function sourcesFor(base: string, budget = 150, now = NOW): Sources {
  return new Sources({ budget: new RequestBudget(budget), apiBase: base, rawBase: `${base}/raw`, skillsMpBase: base, now: () => now });
}

function tmp(): string {
  return mkdtempSync(join(tmpdir(), "discover-skills-"));
}

function entry(over: Partial<SkillEntry> = {}): SkillEntry {
  return {
    id: "x/y#skills/a/SKILL.md",
    name: "a",
    description: "first description",
    sourceRepo: "X/Y",
    path: "skills/a/SKILL.md",
    ref: "main",
    stars: 1,
    updatedAt: "2026-01-01T00:00:00Z",
    harnessHints: [],
    origin: "curated",
    ...over,
  };
}

// The captured addy tree with one SKILL.md removed, to simulate a deleted skill.
function dropSkillRouter(base: Router, path: string): Router {
  return (req) => {
    const r = base(req);
    if (req.path !== `/repos/${ADDY}/git/trees/main` || !r) return r;
    const t = JSON.parse(r.body) as { tree: { path: string }[] };
    t.tree = t.tree.filter((i) => i.path !== path);
    return { ...r, body: JSON.stringify(t) };
  };
}

test("refresh expands the preferred sources first and caches every real SKILL.md", async () => {
  const dir = tmp();
  const srv = await startServer(githubRouter());
  try {
    const catalog = new SkillCatalog({ dir, now: () => NOW });
    const report = await catalog.refresh(sourcesFor(srv.base), cfg());
    assert.equal(report.stopped, "done");
    assert.deepEqual(report.reposExpanded, [ADDY, ANTH]);
    assert.equal(report.skillsFetched, 11);
    assert.equal(report.skillsInvalid, 0);
    assert.equal(report.topicSearches, 3);
    assert.deepEqual(report.errors, []);
    // 2 repo calls + 2 tree calls + 11 raw files + 3 topic searches.
    assert.equal(report.requests, 18);
    assert.equal(srv.hits[0], `GET /repos/${ADDY}`);
    assert.ok(srv.hits.indexOf(`GET /repos/${ANTH}`) > srv.hits.indexOf(`GET /repos/${ADDY}/git/trees/main?recursive=1`));
    const entries = catalog.entries();
    assert.equal(entries.length, 11);
    assert.ok(!entries.some((e) => e.path.startsWith("template/")));
    const pdf = entries.find((e) => e.sourceRepo === ANTH && e.path === "skills/pdf/SKILL.md");
    assert.equal(pdf?.name, "pdf");
    assert.equal(pdf?.ref, "main");
    assert.equal(pdf?.stars, 198910);
  } finally {
    await srv.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the cache file reloads to the same entries and repo records", async () => {
  const dir = tmp();
  const srv = await startServer(githubRouter());
  try {
    await new SkillCatalog({ dir, now: () => NOW }).refresh(sourcesFor(srv.base), cfg());
    const reloaded = new SkillCatalog({ dir, now: () => NOW });
    const loaded = await reloaded.load();
    assert.deepEqual(loaded, { records: 16, skipped: 0 });
    assert.equal(reloaded.entries().length, 11);
    assert.equal(reloaded.repoRecords().length, 2);
    const lines = readFileSync(join(dir, "skills-index.jsonl"), "utf8").trim().split("\n");
    assert.equal(lines.length, 16);
  } finally {
    await srv.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a fresh cache costs no requests, and an entry at 6 days is still fresh", async () => {
  const dir = tmp();
  const srv = await startServer(githubRouter());
  try {
    await new SkillCatalog({ dir, now: () => NOW }).refresh(sourcesFor(srv.base), cfg());
    const later = new SkillCatalog({ dir, now: () => NOW + 6 * DAY });
    await later.load();
    const report = await later.refresh(sourcesFor(srv.base, 150, NOW + 6 * DAY), cfg());
    assert.equal(report.requests, 0);
    assert.deepEqual(report.reposFresh, [ADDY, ANTH]);
  } finally {
    await srv.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("after 7 days the refresh fetches only what is stale, which here is everything", async () => {
  const dir = tmp();
  const srv = await startServer(githubRouter());
  try {
    await new SkillCatalog({ dir, now: () => NOW }).refresh(sourcesFor(srv.base), cfg());
    const later = new SkillCatalog({ dir, now: () => NOW + 7 * DAY });
    await later.load();
    const report = await later.refresh(sourcesFor(srv.base, 150, NOW + 7 * DAY), cfg());
    assert.equal(report.requests, 18);
    assert.equal(report.skillsFetched, 11);
    assert.equal(later.entries().find((e) => e.name === "pdf")?.description.startsWith("Use this skill"), true);
  } finally {
    await srv.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the request budget stops a run, and the next run picks up where it stopped", async () => {
  const dir = tmp();
  const srv = await startServer(githubRouter());
  try {
    const first = new SkillCatalog({ dir, now: () => NOW });
    const report = await first.refresh(sourcesFor(srv.base, 5), cfg());
    assert.equal(report.stopped, "budget");
    assert.equal(report.requests, 5);
    assert.equal(report.skillsFetched, 3);
    assert.equal(srv.hits.length, 5);

    const second = new SkillCatalog({ dir, now: () => NOW });
    await second.load();
    const rest = await second.refresh(sourcesFor(srv.base), cfg());
    assert.equal(rest.stopped, "done");
    assert.equal(rest.skillsFresh, 3);
    assert.equal(rest.skillsFetched, 8);
    assert.equal(second.entries().length, 11);
  } finally {
    await srv.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a rate limit stops the run, keeps what was fetched, and reports the reset time", async () => {
  const dir = tmp();
  const base = githubRouter();
  const srv = await startServer((req) => {
    if (req.path === `/repos/${ANTH}/git/trees/main`) {
      return {
        status: 403,
        type: "application/json",
        headers: { "x-ratelimit-remaining": "0", "x-ratelimit-reset": String(RESET_EPOCH) },
        body: '{"message":"API rate limit exceeded"}',
      };
    }
    return base(req);
  });
  try {
    const catalog = new SkillCatalog({ dir, now: () => NOW });
    const report = await catalog.refresh(sourcesFor(srv.base), cfg());
    assert.equal(report.stopped, "rate-limit");
    assert.equal(report.retryAt, new Date(RESET_EPOCH * 1000).toISOString());
    assert.deepEqual(report.reposExpanded, [ADDY]);
    assert.equal(catalog.entries().length, 6);
    const reloaded = new SkillCatalog({ dir, now: () => NOW });
    await reloaded.load();
    assert.equal(reloaded.entries().length, 6);
  } finally {
    await srv.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a repo that is not found is reported, and the run goes on", async () => {
  const dir = tmp();
  const srv = await startServer(githubRouter());
  try {
    const catalog = new SkillCatalog({ dir, now: () => NOW });
    const report = await catalog.refresh(sourcesFor(srv.base), cfg({ curatedRepos: ["nobody/missing"] }));
    assert.equal(report.stopped, "done");
    assert.deepEqual(report.reposExpanded, [ADDY, ANTH]);
    assert.equal(report.errors.length, 1);
    assert.equal(report.errors[0].target, "nobody/missing");
    assert.match(report.errors[0].message, /HTTP 404/);
  } finally {
    await srv.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a skill that left the tree is removed on the next stale refresh", async () => {
  const dir = tmp();
  const base = githubRouter();
  const srv = await startServer(base);
  try {
    await new SkillCatalog({ dir, now: () => NOW }).refresh(sourcesFor(srv.base), cfg());
    const gone = await startServer(dropSkillRouter(base, "skills/using-agent-skills/SKILL.md"));
    try {
      const later = new SkillCatalog({ dir, now: () => NOW + 8 * DAY });
      await later.load();
      await later.refresh(sourcesFor(gone.base, 150, NOW + 8 * DAY), cfg());
      assert.equal(later.entries().length, 10);
      assert.ok(!later.entries().some((e) => e.name === "using-agent-skills"));
    } finally {
      await gone.close();
    }
  } finally {
    await srv.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("dedup keeps one entry per repo and path, ignoring the case of the repo name", () => {
  const catalog = new SkillCatalog({ dir: tmp(), now: () => NOW });
  catalog.upsertSkill(entry({ sourceRepo: "X/Y", description: "old" }));
  catalog.upsertSkill(entry({ sourceRepo: "x/y", description: "new" }));
  assert.equal(catalog.entries().length, 1);
  assert.equal(catalog.entries()[0].description, "new");
  assert.equal(skillKey("X/Y", "a"), skillKey("x/y", "a"));
  assert.notEqual(skillKey("x/y", "a"), skillKey("x/y", "b"));
});

test("load skips malformed lines and counts them", async () => {
  const dir = tmp();
  const catalog = new SkillCatalog({ dir, now: () => NOW });
  writeFileSync(
    catalog.file,
    [
      "not json",
      JSON.stringify({ kind: "skill", sourceRepo: "x/y", path: "a/SKILL.md", description: "d", fetchedAt: "2026-11-22T00:00:00Z" }),
      JSON.stringify({ kind: "mystery" }),
      "",
    ].join("\n"),
  );
  const loaded = await catalog.load();
  assert.deepEqual(loaded, { records: 1, skipped: 2 });
  assert.equal(catalog.entries().length, 1);
  rmSync(dir, { recursive: true, force: true });
});

test("topic search finds new repos, skips forks, and expands the rest with topic hints", async () => {
  const dir = tmp();
  const base = githubRouter();
  const pack = "someone/skill-pack";
  const srv = await startServer((req) => {
    if (req.path === "/search/repositories") {
      const repo = (name: string, fork: boolean) => ({
        full_name: name,
        stargazers_count: 300,
        pushed_at: "2026-11-01T00:00:00Z",
        default_branch: "main",
        topics: ["claude-skills"],
        license: null,
        archived: false,
        fork,
      });
      return json({ items: [repo(pack, false), repo("someone/forked", true)] });
    }
    if (req.path === `/repos/${pack}/git/trees/main`) {
      return json({
        tree: [
          { path: ".claude/skills/hello/SKILL.md", type: "blob" },
          { path: "README.md", type: "blob" },
        ],
      });
    }
    if (req.path === `/raw/${pack}/main/.claude/skills/hello/SKILL.md`) {
      return { type: "text/plain", body: "---\nname: hello\ndescription: Greets: the user, politely.\n---\n" };
    }
    return base(req);
  });
  try {
    const catalog = new SkillCatalog({ dir, now: () => NOW });
    const report = await catalog.refresh(sourcesFor(srv.base), cfg({ preferredSources: [], curatedRepos: [] }));
    assert.equal(report.stopped, "done");
    assert.equal(report.topicSearches, 3);
    assert.deepEqual(report.reposExpanded, [pack]);
    assert.equal(srv.hits.filter((h) => h.startsWith("GET /search/repositories")).length, 3);
    const hit = catalog.entries().find((e) => e.sourceRepo === pack);
    assert.equal(hit?.origin, "topic");
    assert.deepEqual(hit?.harnessHints, ["claude"]);
    assert.equal(hit?.description, "Greets: the user, politely.");
    assert.equal(catalog.repoRecords().some((r) => r.fullName === "someone/forked"), false);
  } finally {
    await srv.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("SkillsMP results are stored, and a later refresh keeps them", async () => {
  const dir = tmp();
  const srv = await startServer(githubRouter());
  try {
    const catalog = new SkillCatalog({ dir, now: () => NOW });
    const found = await catalog.searchSkillsMp(sourcesFor(srv.base), "pdf", { limit: 5 });
    assert.equal(found.length, 5);
    assert.equal(catalog.entries().filter((e) => e.origin === "skillsmp").length, 5);
    await catalog.refresh(sourcesFor(srv.base), cfg());
    assert.equal(catalog.entries().filter((e) => e.origin === "skillsmp").length, 5);
    assert.equal(catalog.entries().length, 16);
  } finally {
    await srv.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("loadSkillsConfig merges the discover.skills namespace over the defaults", () => {
  const dir = tmp();
  const file = join(dir, "config.json");
  writeFileSync(file, JSON.stringify({ discover: { skills: { minStars: 10, topics: ["agent-skills"] } } }));
  const prev = process.env.SPIDAIR_CONFIG;
  process.env.SPIDAIR_CONFIG = file;
  try {
    const cfgNow = loadSkillsConfig();
    assert.equal(cfgNow.minStars, 10);
    assert.deepEqual(cfgNow.topics, ["agent-skills"]);
    assert.deepEqual(cfgNow.preferredSources, SKILLS_DEFAULTS.preferredSources);
    assert.equal(cfgNow.requestBudget, 150);
  } finally {
    if (prev === undefined) delete process.env.SPIDAIR_CONFIG;
    else process.env.SPIDAIR_CONFIG = prev;
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the default index lives in <agent dir>/discover, and SPIDAIR_AGENT_DIR overrides the agent dir", () => {
  assert.equal(defaultAgentDir({ SPIDAIR_AGENT_DIR: "/srv/agent" }), "/srv/agent");
  assert.match(defaultAgentDir({}), /\.config[\\/]spidair[\\/]agent$/);
  const dir = tmp();
  const prev = process.env.SPIDAIR_AGENT_DIR;
  process.env.SPIDAIR_AGENT_DIR = dir;
  try {
    assert.equal(new SkillCatalog().file, join(dir, "discover", "skills-index.jsonl"));
  } finally {
    if (prev === undefined) delete process.env.SPIDAIR_AGENT_DIR;
    else process.env.SPIDAIR_AGENT_DIR = prev;
    rmSync(dir, { recursive: true, force: true });
  }
});
