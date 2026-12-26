import { test } from "node:test";
import assert from "node:assert/strict";
import { readdirSync } from "node:fs";
import {
  HttpError,
  harnessHints,
  githubLocation,
  parseFrontmatter,
  parseRepo,
  parseSearch,
  parseSkillsMp,
  parseTree,
  RequestBudget,
  skillEntry,
  Sources,
  StopRun,
} from "./sources.ts";
import { fixtureJson, fixtureText, githubRouter, json, startServer, type Router } from "./fixtures/server.ts";

const IGNORE = ["node_modules", "template", "templates"];
const NOW = Date.parse("2026-11-22T18:00:00Z");
const RESET_EPOCH = 1795372614;

type Tree = { tree: { path: string; type: string }[]; truncated?: boolean };

test("parseTree lists the captured addyosmani tree as 26 SKILL.md files", () => {
  const listing = parseTree(fixtureJson("addy-tree.json"), IGNORE);
  assert.equal(listing.skillPaths.length, 26);
  assert.equal(listing.truncated, false);
  assert.ok(listing.skillPaths.includes("skills/spec-driven-development/SKILL.md"));
  assert.ok(listing.rootFiles.includes("AGENTS.md"));
  assert.ok(listing.rootFiles.includes("CLAUDE.md"));
});

test("parseTree drops template folders from anthropics/skills and keeps them when asked", () => {
  const captured = fixtureJson("anth-tree.json");
  const withIgnore = parseTree(captured, IGNORE);
  const without = parseTree(captured, []);
  assert.equal(without.skillPaths.length, 20);
  assert.equal(withIgnore.skillPaths.length, 19);
  assert.ok(!withIgnore.skillPaths.some((p) => p.startsWith("template/")));
  assert.ok(without.skillPaths.includes("template/SKILL.md"));
});

test("parseTree takes only blobs named SKILL.md, at any depth, and reads the truncated flag", () => {
  const tree: Tree = {
    truncated: true,
    tree: [
      { path: ".claude/skills/a/SKILL.md", type: "blob" },
      { path: "docs/SKILL.md.txt", type: "blob" },
      { path: "old/SKILL.md", type: "tree" },
      { path: "node_modules/pkg/SKILL.md", type: "blob" },
      { path: "SKILL.md", type: "blob" },
      { path: "README.md", type: "blob" },
    ],
  };
  const listing = parseTree(tree, IGNORE);
  assert.deepEqual(listing.skillPaths, [".claude/skills/a/SKILL.md", "SKILL.md"]);
  assert.deepEqual(listing.rootFiles, ["SKILL.md", "README.md"]);
  assert.equal(listing.truncated, true);
});

test("parseFrontmatter reads every captured SKILL.md", () => {
  const files = readdirSync(new URL("./fixtures/", import.meta.url)).filter((f) => f.startsWith("raw-"));
  assert.equal(files.length, 12);
  for (const f of files) {
    const fm = parseFrontmatter(fixtureText(f));
    assert.ok(fm.name, `name missing in ${f}`);
    assert.ok(fm.description, `description missing in ${f}`);
  }
  const pdf = parseFrontmatter(fixtureText("raw-anth-skills_pdf.md"));
  assert.equal(pdf.name, "pdf");
  assert.match(pdf.description ?? "", /^Use this skill whenever the user wants to do anything with PDF files/);
});

test("parseFrontmatter keeps unquoted colons in plain values", () => {
  const fm = parseFrontmatter(
    '---\nname: triage\ndescription: Use when: the bug report is vague. Ask for: logs, steps, versions.\n---\n# Body',
  );
  assert.equal(fm.description, "Use when: the bug report is vague. Ask for: logs, steps, versions.");
});

test("parseFrontmatter handles double and single quotes, with escapes", () => {
  const dq = parseFrontmatter('---\nname: "pdf: tools"\ndescription: "Edit PDFs: merge. Say \\"pdf\\" often."\n---');
  assert.equal(dq.name, "pdf: tools");
  assert.equal(dq.description, 'Edit PDFs: merge. Say "pdf" often.');
  const sq = parseFrontmatter("---\ndescription: 'It''s a tool: use it.'\n---");
  assert.equal(sq.description, "It's a tool: use it.");
});

test("parseFrontmatter reads a quoted value that runs over several lines", () => {
  const fm = parseFrontmatter('---\ndescription: "first part,\n  second part: done"\nname: multi\n---');
  assert.equal(fm.description, "first part, second part: done");
  assert.equal(fm.name, "multi");
});

test("parseFrontmatter reads literal and folded block scalars", () => {
  const literal = parseFrontmatter("---\ndescription: |\n  line one\n  line two\nlicense: MIT\n---");
  assert.equal(literal.description, "line one\nline two");
  const folded = parseFrontmatter("---\ndescription: >-\n  folded one\n  folded two\n\n  para two\nname: y\n---");
  assert.equal(folded.description, "folded one folded two\npara two");
  assert.equal(folded.name, "y");
});

test("parseFrontmatter joins indented continuation lines of a plain value", () => {
  const fm = parseFrontmatter("---\ndescription: plain start\n  continued here\n---");
  assert.equal(fm.description, "plain start continued here");
});

test("parseFrontmatter copes with CRLF, a BOM and missing frontmatter", () => {
  assert.equal(parseFrontmatter("\uFEFF---\r\nname: crlf\r\ndescription: ok\r\n---\r\n").description, "ok");
  assert.deepEqual(parseFrontmatter("# no frontmatter\ndescription: nope"), {});
});

test("parseFrontmatter reads only the first 40 lines", () => {
  const filler = Array.from({ length: 45 }, (_, i) => `# line ${i}`).join("\n");
  const late = parseFrontmatter(`---\nname: late\n${filler}\ndescription: too late\n---`);
  assert.equal(late.description, undefined);
  assert.equal(late.name, "late");
});

test("parseRepo reads the captured repo objects", () => {
  const addy = parseRepo(fixtureJson("addy-meta.json"));
  assert.equal(addy.fullName, "addyosmani/agent-skills");
  assert.equal(addy.stars, 119727);
  assert.equal(addy.defaultBranch, "main");
  assert.equal(addy.license, "MIT");
  assert.ok(addy.topics.includes("claude-code"));
  const anth = parseRepo(fixtureJson("anth-meta.json"));
  assert.equal(anth.license, undefined);
});

test("parseSearch reads 30 captured items and skips a bad one", () => {
  const search = fixtureJson("topic-search.json") as { items: unknown[] };
  assert.equal(parseSearch(search).length, 30);
  const broken = { items: [{ stargazers_count: 3 }, search.items[0]] };
  assert.equal(parseSearch(broken).length, 1);
});

test("parseSkillsMp keeps entries with a github location and drops the rest", () => {
  const out = parseSkillsMp(fixtureJson("skillsmp-search.json"));
  assert.equal(out.length, 5);
  const first = out[0];
  assert.equal(first.sourceRepo, "openclaw/openclaw");
  assert.equal(first.path, "skills/nano-pdf/SKILL.md");
  assert.equal(first.ref, "main");
  assert.equal(first.origin, "skillsmp");
  assert.equal(first.updatedAt, new Date(1779015027 * 1000).toISOString());
  assert.throws(() => parseSkillsMp({ success: false, data: {} }));
  const none = parseSkillsMp({ success: true, data: { skills: [{ name: "x", description: "d", githubUrl: "https://example.com/x" }] } });
  assert.equal(none.length, 0);
});

test("githubLocation maps tree and blob URLs and rejects other files", () => {
  assert.deepEqual(githubLocation("https://github.com/a/b/tree/main/skills/x"), {
    sourceRepo: "a/b",
    ref: "main",
    path: "skills/x/SKILL.md",
  });
  assert.deepEqual(githubLocation("https://github.com/a/b/blob/main/x/SKILL.md"), {
    sourceRepo: "a/b",
    ref: "main",
    path: "x/SKILL.md",
  });
  assert.equal(githubLocation("https://github.com/a/b/blob/main/README.md"), undefined);
  assert.equal(githubLocation("https://github.com/a/b"), undefined);
  assert.equal(githubLocation(42), undefined);
});

test("harnessHints reads path segments, root files and topics", () => {
  assert.deepEqual(harnessHints(".claude/skills/x/SKILL.md", [], []), ["claude"]);
  assert.deepEqual(harnessHints(".codex/skills/x/SKILL.md", [], []), ["codex"]);
  assert.deepEqual(harnessHints(".pi/skills/x/SKILL.md", [], []), ["pi"]);
  assert.deepEqual(harnessHints("skills/x/SKILL.md", [], ["AGENTS.md"]), ["agents-md"]);
  assert.deepEqual(harnessHints("skills/x/SKILL.md", ["claude-code", "codex", "cursor"], ["CLAUDE.md"]), ["claude", "codex"]);
  assert.deepEqual(harnessHints(".claude-plugin/x/SKILL.md", [], []), []);
  assert.deepEqual(harnessHints("skills/x/SKILL.md", ["agent-skills"], []), []);
});

test("skillEntry drops entries without a description and falls back to the folder name", () => {
  const repo = parseRepo(fixtureJson("anth-meta.json"));
  assert.equal(skillEntry({ repo, path: "skills/x/SKILL.md", fm: { name: "x" }, rootFiles: [], origin: "curated" }), undefined);
  const entry = skillEntry({
    repo,
    path: "skills/pdf/SKILL.md",
    fm: { description: "Read PDFs." },
    rootFiles: [],
    origin: "curated",
  });
  assert.equal(entry?.name, "pdf");
  assert.equal(entry?.ref, "main");
  assert.equal(entry?.sourceRepo, "anthropics/skills");
  assert.equal(entry?.stars, 198910);
});

test("Sources sends the GitHub token only to the API, and never leaks it in an error", async () => {
  const seen: Record<string, string | undefined> = {};
  const router: Router = (req) => {
    seen[req.path] = req.headers.authorization;
    if (req.path === "/repos/addyosmani/agent-skills") return json(fixtureJson("addy-meta.json"));
    if (req.path === "/repos/nobody/missing") return { status: 404, body: "{}" };
    return githubRouter()(req);
  };
  const srv = await startServer(router);
  try {
    const src = new Sources({
      budget: new RequestBudget(10),
      apiBase: srv.base,
      rawBase: `${srv.base}/raw`,
      githubToken: "tok-secret-123",
    });
    const repo = await src.repo("addyosmani/agent-skills");
    assert.equal(seen["/repos/addyosmani/agent-skills"], "Bearer tok-secret-123");
    await assert.rejects(src.repo("nobody/missing"), (err: unknown) => {
      assert.ok(err instanceof HttpError);
      assert.equal(err.status, 404);
      assert.ok(!err.message.includes("tok-secret-123"));
      return true;
    });
    await src.frontmatter(repo, "skills/using-agent-skills/SKILL.md");
    assert.equal(seen["/raw/addyosmani/agent-skills/main/skills/using-agent-skills/SKILL.md"], undefined);
  } finally {
    await srv.close();
  }
});

test("a 403 with remaining 0 stops the run and reports the reset time", async () => {
  const srv = await startServer(() => ({
    status: 403,
    type: "application/json",
    headers: { "x-ratelimit-remaining": "0", "x-ratelimit-reset": String(RESET_EPOCH) },
    body: '{"message":"API rate limit exceeded"}',
  }));
  try {
    const src = new Sources({ budget: new RequestBudget(10), apiBase: srv.base, now: () => NOW });
    await assert.rejects(src.repo("addyosmani/agent-skills"), (err: unknown) => {
      assert.ok(err instanceof StopRun);
      assert.equal(err.reason, "rate-limit");
      assert.equal(err.retryAt, new Date(RESET_EPOCH * 1000).toISOString());
      return true;
    });
  } finally {
    await srv.close();
  }
});

test("a low remaining count stops before the next call, without sending it", async () => {
  const srv = await startServer(() => ({
    type: "application/json",
    headers: { "x-ratelimit-remaining": "3", "x-ratelimit-reset": String(RESET_EPOCH) },
    body: JSON.stringify(fixtureJson("addy-meta.json")),
  }));
  try {
    const src = new Sources({ budget: new RequestBudget(10), apiBase: srv.base, apiReserve: 5 });
    await src.repo("addyosmani/agent-skills");
    await assert.rejects(src.repo("addyosmani/agent-skills"), (err: unknown) => err instanceof StopRun && err.reason === "rate-limit");
    assert.equal(srv.hits.length, 1);
  } finally {
    await srv.close();
  }
});

test("a 429 on raw SKILL.md honours Retry-After", async () => {
  const srv = await startServer(() => ({ status: 429, headers: { "retry-after": "120" }, body: "slow down" }));
  try {
    const src = new Sources({ budget: new RequestBudget(10), rawBase: `${srv.base}/raw`, now: () => NOW });
    const repo = parseRepo(fixtureJson("addy-meta.json"));
    await assert.rejects(src.frontmatter(repo, "skills/a/SKILL.md"), (err: unknown) => {
      assert.ok(err instanceof StopRun);
      assert.equal(err.retryAt, new Date(NOW + 120_000).toISOString());
      return true;
    });
  } finally {
    await srv.close();
  }
});

test("the request budget stops the run before the next request", async () => {
  const srv = await startServer(githubRouter());
  try {
    const budget = new RequestBudget(2);
    const src = new Sources({ budget, apiBase: srv.base, rawBase: `${srv.base}/raw` });
    const repo = await src.repo("addyosmani/agent-skills");
    await src.tree(repo);
    await assert.rejects(src.frontmatter(repo, "skills/using-agent-skills/SKILL.md"), (err: unknown) => err instanceof StopRun && err.reason === "budget");
    assert.equal(srv.hits.length, 2);
    assert.equal(src.requests, 2);
  } finally {
    await srv.close();
  }
});

test("SkillsMP: sends the key as a bearer header and stops once the minute counter is spent", async () => {
  let auth: string | undefined;
  const srv = await startServer((req) => {
    if (req.path !== "/api/v1/skills/search") return undefined;
    auth = req.headers.authorization;
    return json(fixtureJson("skillsmp-search.json"), {
      "x-ratelimit-minute-remaining": "0",
      "x-ratelimit-daily-remaining": "48",
      "x-ratelimit-daily-reset": String(RESET_EPOCH),
    });
  });
  try {
    const src = new Sources({ budget: new RequestBudget(10), skillsMpBase: srv.base, skillsMpKey: "key-abc-456", now: () => NOW });
    const first = await src.skillsMp("pdf", { limit: 5 });
    assert.equal(first.length, 5);
    assert.equal(auth, "Bearer key-abc-456");
    assert.equal(srv.hits.length, 1);
    assert.match(srv.hits[0], /q=pdf/);
    assert.match(srv.hits[0], /limit=5/);
    await assert.rejects(src.skillsMp("pdf"), (err: unknown) => {
      assert.ok(err instanceof StopRun);
      assert.equal(err.retryAt, new Date(NOW + 60_000).toISOString());
      return true;
    });
    assert.equal(srv.hits.length, 1);
  } finally {
    await srv.close();
  }
});

test("SkillsMP: a 429 with Retry-After is reported, not thrown as a failure", async () => {
  const srv = await startServer(() => ({ status: 429, headers: { "retry-after": "30" }, body: "{}" }));
  try {
    const src = new Sources({ budget: new RequestBudget(10), skillsMpBase: srv.base, now: () => NOW });
    await assert.rejects(src.skillsMp("pdf"), (err: unknown) => {
      assert.ok(err instanceof StopRun);
      assert.equal(err.retryAt, new Date(NOW + 30_000).toISOString());
      return true;
    });
  } finally {
    await srv.close();
  }
});
