import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { assessEntry, rankServers } from "./rank.ts";
import { parsePage } from "./registry.ts";
import { StarsError, type RepoStats } from "./stars.ts";
import type { OfficialMeta, RegistryPackage, RegistryRemote, RegistryServerEntry, ServerDetail } from "./types.ts";

const NOW = Date.parse("2026-11-22T12:00:00Z");
const DAY = 86_400_000;
const DESCRIPTION = "A test server with a description long enough for the filter.";
const npm: RegistryPackage = { registryType: "npm", identifier: "pkg", version: "1.0.0", transport: { type: "stdio" } };
const remote: RegistryRemote = { type: "streamable-http", url: "https://svc.example/mcp" };

function entry(
  server: { name: string } & Partial<ServerDetail>,
  meta?: OfficialMeta,
  extraMeta?: Record<string, unknown>,
): RegistryServerEntry {
  const base = { version: "1.0.0", description: DESCRIPTION, repository: { url: "https://github.com/acme/tool" } };
  return {
    server: { ...base, ...server },
    _meta: {
      "io.modelcontextprotocol.registry/official": { status: "active", isLatest: true, updatedAt: new Date(NOW - 5 * DAY).toISOString(), ...meta },
      ...(extraMeta ? { "io.modelcontextprotocol.registry/publisher-provided": extraMeta } : {}),
    },
  };
}

const recent = (days: number): OfficialMeta => ({ updatedAt: new Date(NOW - days * DAY).toISOString() });

test("ranking order: installable namespaced recent beats remote older beats older package", async () => {
  const old = entry({ name: "plain-old", packages: [npm] }, recent(900));
  const fresh = entry({ name: "acme.dev/fresh", packages: [npm] }, recent(5));
  const remoteRecent = entry({ name: "svc.example/remote", remotes: [remote] }, recent(100));
  const r = await rankServers([old, remoteRecent, fresh], { now: NOW });
  assert.deepEqual(
    r.ranked.map((x) => x.name),
    ["acme.dev/fresh", "svc.example/remote", "plain-old"],
  );
  assert.ok(r.ranked[0].score > r.ranked[1].score && r.ranked[1].score > r.ranked[2].score);
  assert.ok(r.ranked[0].reasons.includes("namespaced name"));
  assert.ok(r.ranked[0].reasons.includes("updated 5 days ago"));
});

test("hides empty descriptions, inactive status, missing routes and entries without a repository by default", () => {
  const ok = entry({ name: "ok/ok", packages: [npm] });
  const cases: Array<[string, RegistryServerEntry, RegExp]> = [
    ["empty", entry({ name: "e/e", description: "   ", packages: [npm] }), /empty description/],
    ["deleted", entry({ name: "d/d", packages: [npm] }, { status: "deleted" }), /status deleted/],
    ["no route", entry({ name: "n/n", remotes: [{ type: "sse", url: "https://x/sse" }] }), /no usable install route/],
    ["no repo", entry({ name: "r/r", packages: [npm], repository: undefined }), /no repository link/],
  ];
  assert.equal(assessEntry(ok, { now: NOW, requireRepository: true }).ok, true);
  for (const [label, e, reason] of cases) {
    const a = assessEntry(e, { now: NOW, requireRepository: true });
    assert.equal(a.ok, false, label);
    if (!a.ok) assert.match(a.reason, reason, label);
  }
});

test("without requireRepository, a repo-less entry stays visible with a penalty and a risk", () => {
  const noRepo = entry({ name: "r/r", packages: [npm], repository: undefined });
  const a = assessEntry(noRepo, { now: NOW, requireRepository: false });
  assert.equal(a.ok, true);
  if (a.ok) {
    assert.ok(a.scored.reasons.includes("no repository link"));
    assert.ok(a.scored.risks.some((x) => x.includes("no source repository")));
  }
});

test("one entry per name: the latest version wins", async () => {
  const older = entry({ name: "acme.dev/tool", version: "0.9.0", packages: [npm] }, { isLatest: false, updatedAt: new Date(NOW - 50 * DAY).toISOString() });
  const latest = entry({ name: "acme.dev/tool", version: "1.0.0", packages: [npm] }, { isLatest: true, updatedAt: new Date(NOW - 2 * DAY).toISOString() });
  const r = await rankServers([older, latest], { now: NOW });
  assert.equal(r.ranked.length, 1);
  assert.equal(r.ranked[0].version, "1.0.0");
});

test("keyword match raises the score and is listed in the reasons", async () => {
  const plain = entry({ name: "a.one/x", packages: [npm], description: "Something unrelated that is long enough to pass." });
  const match = entry({ name: "a.two/filesystem", packages: [npm], description: "Files on disk, long enough to pass the filter." });
  const r = await rankServers([plain, match], { now: NOW, query: "filesystem" });
  assert.equal(r.ranked[0].name, "a.two/filesystem");
  assert.ok(r.ranked[0].reasons.includes("matches: filesystem"));
});

test("topN limits the output and rejected lists every hidden entry", async () => {
  const many = [1, 2, 3, 4, 5].map((i) => entry({ name: `acme.dev/s${i}`, packages: [npm] }, recent(i)));
  const hidden = entry({ name: "h/h", packages: [npm], description: "" });
  const r = await rankServers([...many, hidden], { now: NOW, topN: 3 });
  assert.equal(r.ranked.length, 3);
  assert.deepEqual(r.rejected.map((x) => x.name), ["h/h"]);
});

test("stars: the lookup budget is respected, stars and archived change the score", async () => {
  const calls: string[] = [];
  const stars = async (owner: string, repo: string): Promise<RepoStats | null> => {
    calls.push(`${owner}/${repo}`);
    if (repo === "archived") return { stars: 5000, archived: true };
    if (repo === "popular") return { stars: 9999, archived: false };
    return { stars: 1, archived: false };
  };
  const list = [
    entry({ name: "acme.dev/popular", packages: [npm], repository: { url: "https://github.com/acme/popular" } }),
    entry({ name: "acme.dev/archived", packages: [npm], repository: { url: "https://github.com/acme/archived" } }),
    entry({ name: "acme.dev/third", packages: [npm], repository: { url: "https://github.com/acme/third" } }),
  ];
  const r = await rankServers(list, { now: NOW, stars, starLookups: 2 });
  assert.equal(calls.length, 2, "budget of two lookups");
  assert.equal(r.starLookups, 2);
  const popular = r.ranked.find((x) => x.name === "acme.dev/popular");
  const archived = r.ranked.find((x) => x.name === "acme.dev/archived");
  assert.ok(popular?.reasons.includes("9999 GitHub stars"));
  assert.ok(archived?.risks.includes("repository is archived"));
  assert.equal(r.ranked[0].name, "acme.dev/popular");
});

test("stars: a GitHub error is recorded and ranking goes on; a rate limit stops further lookups", async () => {
  const list = [
    entry({ name: "acme.dev/one", packages: [npm], repository: { url: "https://github.com/acme/one" } }),
    entry({ name: "acme.dev/two", packages: [npm], repository: { url: "https://github.com/acme/two" } }),
  ];
  let calls = 0;
  const stars = async (): Promise<RepoStats | null> => {
    calls++;
    throw new StarsError("github: HTTP 403", true);
  };
  const r = await rankServers(list, { now: NOW, stars, starLookups: 5 });
  assert.equal(calls, 1, "a rate limit stops the lookups");
  assert.equal(r.starErrors.length, 1);
  assert.equal(r.ranked.length, 2);
});

test("stars: a missing repository gets a penalty and a risk", async () => {
  const list = [entry({ name: "acme.dev/gone", packages: [npm], repository: { url: "https://github.com/acme/gone" } })];
  const r = await rankServers(list, { now: NOW, stars: async () => null, starLookups: 1 });
  assert.ok(r.ranked[0].risks.some((x) => x.includes("not found")));
});

test("recorded page (100 real entries): quality filter pass count and order", async () => {
  const page = parsePage(JSON.parse(readFileSync(new URL("./fixtures/registry-latest-page1.json", import.meta.url), "utf8")));
  const passing = page.entries.filter((e) => assessEntry(e, { now: NOW, requireRepository: true }).ok).length;
  assert.equal(passing, 23, "entries with a repository link and an install route");

  const r = await rankServers(page.entries, { now: NOW, topN: 50 });
  assert.equal(r.ranked.length, 23);
  assert.equal(r.rejected.length, 77);
  assert.ok(r.ranked.every((x) => x.repository !== undefined));
  for (let i = 1; i < r.ranked.length; i++) assert.ok(r.ranked[i - 1].score >= r.ranked[i].score);

  const open = await rankServers(page.entries, { now: NOW, topN: 100, requireRepository: false });
  assert.equal(open.ranked.length, 100);
});
