// crates.io, npm and PyPI lookups against recorded (trimmed) fixtures: no network. fetch, sleep and the clock are injected.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import type { Candidate, Fetch } from "../types.ts";
import {
  githubRepo,
  lookupPypi,
  registryCandidates,
  searchCrates,
  searchNpm,
  verifyRegistryCandidate,
  type RegistryDeps,
} from "./registries.ts";

const fixture = (name: string): unknown =>
  JSON.parse(readFileSync(new URL(`../fixtures/registries/${name}`, import.meta.url), "utf8"));

const UA = "reuse-scout/0.1 (+https://github.com/y0c0ms/spidair)";

interface Call {
  url: string;
  headers: Record<string, string>;
  at: number;
}

// A fake fetch that routes by URL and records every call with its headers and the fake clock time.
function fakeFetch(route: (url: URL) => Response, clock: { t: number }) {
  const calls: Call[] = [];
  const fetchFn = (async (input: string | URL | Request, init?: RequestInit) => {
    const url = String(input);
    const headers = Object.fromEntries(Object.entries((init?.headers ?? {}) as Record<string, string>));
    calls.push({ url, headers, at: clock.t });
    return route(new URL(url));
  }) as unknown as Fetch;
  return { fetch: fetchFn, calls };
}

const json = (body: unknown, status = 200): Response =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

// Fake clock: sleep advances it, so the throttle is observable without waiting.
function fakeTime() {
  const clock = { t: 0 };
  const sleepCalls: number[] = [];
  const deps = {
    now: () => clock.t,
    sleep: async (ms: number) => {
      sleepCalls.push(ms);
      clock.t += ms;
    },
  };
  return { clock, sleepCalls, deps };
}

// The lopdf detail fixture, re-labelled with another crate name, for the throttle test.
function cratesDetail(name: string): unknown {
  const base = fixture("crates-lopdf.json") as { crate: Record<string, unknown> };
  return { ...base, crate: { ...base.crate, name, repository: null } };
}

test("searchCrates maps the search fixture and sends the crates User-Agent", async () => {
  const { clock, deps } = fakeTime();
  const { fetch, calls } = fakeFetch(() => json(fixture("crates-search.json")), clock);
  const out = await searchCrates("pdf text extraction", { ...deps, fetch }, 3);

  assert.equal(calls.length, 1);
  const url = new URL(calls[0].url);
  assert.equal(url.origin + url.pathname, "https://crates.io/api/v1/crates");
  assert.equal(url.searchParams.get("q"), "pdf text extraction");
  assert.equal(url.searchParams.get("per_page"), "3");
  assert.equal(url.searchParams.get("sort"), "relevance");
  assert.equal(calls[0].headers["User-Agent"], UA);

  assert.equal(out.length, 3);
  assert.deepEqual(out[0], {
    source: "crates",
    name: "pdf-text-extract",
    url: "https://crates.io/crates/pdf-text-extract",
    description: "Extract text, tables, and structured content from PDF files",
    downloads: 50894,
    lastRelease: "2026-03-14T08:37:04.202347Z",
    repo: "yosephbernandus/pdf-parser",
    verified: false,
  });
});

test("searchNpm maps the search fixture (repo from git+https, verified false)", async () => {
  const { clock, deps } = fakeTime();
  const { fetch, calls } = fakeFetch(() => json(fixture("npm-search.json")), clock);
  const out = await searchNpm("fuzzy search", { ...deps, fetch }, 3);

  const url = new URL(calls[0].url);
  assert.equal(url.origin + url.pathname, "https://registry.npmjs.org/-/v1/search");
  assert.equal(url.searchParams.get("text"), "fuzzy search");
  assert.equal(url.searchParams.get("size"), "3");

  assert.equal(out.length, 3);
  assert.deepEqual(out[0], {
    source: "npm",
    name: "fuzzy-search",
    url: "https://www.npmjs.com/package/fuzzy-search",
    description: "Simple fuzzy search",
    lastRelease: "2026-09-19T19:49:46.211Z",
    repo: "wouterrutgers/fuzzy-search",
    verified: false,
  });
  assert.equal(out[1].repo, "krisk/Fuse");
});

test("verify crates: license and lastRelease of the newest version, downloads, repo", async () => {
  const { clock, deps } = fakeTime();
  const { fetch, calls } = fakeFetch(() => json(fixture("crates-lopdf.json")), clock);
  const c: Candidate = { source: "crates", name: "lopdf", url: "https://crates.io/crates/lopdf", verified: false };
  const out = await verifyRegistryCandidate(c, { ...deps, fetch });

  assert.equal(calls[0].url, "https://crates.io/api/v1/crates/lopdf");
  assert.equal(calls[0].headers["User-Agent"], UA);
  assert.equal(out.verified, true);
  assert.equal(out.dropReason, undefined);
  assert.equal(out.license, "MIT");
  assert.equal(out.lastRelease, "2026-11-04T02:14:10.293460Z");
  assert.equal(out.downloads, 33651490);
  assert.equal(out.repo, "J-F-Liu/lopdf");
  assert.equal(out.description, "A Rust library for PDF document manipulation."); // fit is measured from it
});

test("verify npm: license and time of the latest dist-tag, repo owner/repo", async () => {
  const { clock, deps } = fakeTime();
  const { fetch, calls } = fakeFetch(() => json(fixture("npm-fuse.json")), clock);
  const c: Candidate = { source: "npm", name: "fuse.js", url: "https://www.npmjs.com/package/fuse.js", verified: false };
  const out = await verifyRegistryCandidate(c, { ...deps, fetch });

  assert.equal(calls[0].url, "https://registry.npmjs.org/fuse.js");
  assert.equal(out.verified, true);
  assert.equal(out.license, "Apache-2.0");
  assert.equal(out.lastRelease, "2026-07-13T17:23:36.705Z");
  assert.equal(out.repo, "krisk/Fuse");
  const base = fixture("npm-fuse.json") as Record<string, unknown>;
  const { clock: c2, deps: d2 } = fakeTime();
  const withDesc = fakeFetch(() => json({ ...base, description: "Lightweight fuzzy-search library" }), c2);
  const described = await verifyRegistryCandidate(c, { ...d2, fetch: withDesc.fetch });
  assert.equal(described.description, "Lightweight fuzzy-search library");
});

test("verify pypi: license null falls back to classifiers; lastRelease is the newest upload", async () => {
  const { clock, deps } = fakeTime();
  const { fetch, calls } = fakeFetch(() => json(fixture("pypi-pypdf.json")), clock);
  const out = await lookupPypi("pypdf", { ...deps, fetch });

  assert.equal(calls[0].url, "https://pypi.org/pypi/pypdf/json");
  assert.equal(out.verified, true);
  assert.equal(out.license, undefined); // fixture: license null, no license classifier
  assert.equal(out.lastRelease, "2026-11-26T15:38:52.262761Z");
  assert.equal(out.url, "https://github.com/py-pdf/pypdf"); // no Homepage in project_urls, so Source
  assert.equal(out.repo, "py-pdf/pypdf");
  assert.equal(out.description, "A pure-python PDF library capable of splitting, merging, cropping, and transforming PDF files");
});

test("verify pypi: MIT classifier maps to MIT when info.license is empty", async () => {
  const base = fixture("pypi-pypdf.json") as { info: Record<string, unknown> };
  const body = {
    ...base,
    info: { ...base.info, license: null, classifiers: ["License :: OSI Approved :: MIT License"] },
  };
  const { clock, deps } = fakeTime();
  const { fetch } = fakeFetch(() => json(body), clock);
  const out = await lookupPypi("pypdf", { ...deps, fetch });
  assert.equal(out.license, "MIT");
  assert.equal(out.url, "https://github.com/py-pdf/pypdf");
});

test("404 from the registry: does not exist (crates and npm)", async () => {
  const { clock, deps } = fakeTime();
  const { fetch } = fakeFetch(() => json({ errors: [{ detail: "not found" }] }, 404), clock);
  const crates = await verifyRegistryCandidate(
    { source: "crates", name: "nope-x", url: "https://crates.io/crates/nope-x", verified: false },
    { ...deps, fetch },
  );
  assert.deepEqual(
    { verified: crates.verified, dropReason: crates.dropReason, license: crates.license },
    { verified: false, dropReason: "does not exist", license: undefined },
  );
  const npm = await verifyRegistryCandidate(
    { source: "npm", name: "nope-x", url: "https://www.npmjs.com/package/nope-x", verified: false },
    { ...deps, fetch },
  );
  assert.equal(npm.verified, false);
  assert.equal(npm.dropReason, "does not exist");
});

test("500 from the registry: lookup failed (500); a network error names its error", async () => {
  const { clock, deps } = fakeTime();
  const { fetch } = fakeFetch(() => json({}, 500), clock);
  const c: Candidate = { source: "npm", name: "fuse.js", url: "https://www.npmjs.com/package/fuse.js", verified: false };
  const out = await verifyRegistryCandidate(c, { ...deps, fetch });
  assert.equal(out.verified, false);
  assert.equal(out.dropReason, "lookup failed (500)");

  const broken = (async () => {
    const e = new TypeError("fetch failed");
    throw e;
  }) as unknown as Fetch;
  const net = await verifyRegistryCandidate(c, { ...deps, fetch: broken });
  assert.equal(net.verified, false);
  assert.equal(net.dropReason, "lookup failed (TypeError)");
});

test("crates throttle: every request waits at least 1s after the previous one, each with the User-Agent", async () => {
  const { clock, sleepCalls, deps } = fakeTime();
  const { fetch, calls } = fakeFetch((url) => {
    if (url.pathname === "/api/v1/crates") return json(fixture("crates-search.json"));
    const name = decodeURIComponent(url.pathname.split("/").pop() ?? "");
    return json(cratesDetail(name));
  }, clock);

  const out = await registryCandidates("rust", "pdf text extraction", { ...deps, fetch }, 5);

  // one search, then one lookup per search hit (3 in the fixture): 4 crates requests, 3 waits
  assert.equal(calls.length, 4);
  assert.equal(sleepCalls.length, 3);
  assert.ok(sleepCalls.every((ms) => ms > 0 && ms <= 1000), `waits ${sleepCalls}`);
  for (let i = 1; i < calls.length; i++) {
    assert.ok(calls[i].at - calls[i - 1].at >= 1000, `request ${i} came ${calls[i].at - calls[i - 1].at}ms after the previous one`);
  }
  for (const call of calls) assert.equal(call.headers["User-Agent"], UA);

  assert.equal(out.length, 3);
  assert.ok(out.every((c) => c.verified && c.license === "MIT"));
});

test("registryCandidates: python is not handled and makes no request", async () => {
  const { clock, deps } = fakeTime();
  const { fetch, calls } = fakeFetch(() => json({}, 500), clock);
  const out = await registryCandidates("python", "pdf text extraction", { ...deps, fetch });
  assert.deepEqual(out, []);
  assert.equal(calls.length, 0);
});

test("registryCandidates: node searches npm, verifies each hit, and dedupes by name", async () => {
  const base = fixture("npm-search.json") as { objects: Array<{ package: Record<string, unknown> }> };
  const search = { ...base, objects: [base.objects[1], base.objects[1]] }; // same package twice
  const { clock, deps } = fakeTime();
  const { fetch, calls } = fakeFetch((url) => {
    if (url.pathname === "/-/v1/search") return json(search);
    return json(fixture("npm-fuse.json"));
  }, clock);
  const out = await registryCandidates("node", "fuzzy search", { ...deps, fetch }, 5);
  assert.equal(calls.filter((c) => c.url.includes("/-/v1/search")).length, 1);
  assert.equal(calls.length, 2); // one search, one verify (deduped)
  assert.equal(out.length, 1);
  assert.equal(out[0].verified, true);
  assert.equal(out[0].license, "Apache-2.0");
});

test("githubRepo: owner/repo for GitHub URLs, undefined otherwise", () => {
  assert.equal(githubRepo("git+https://github.com/krisk/Fuse.git"), "krisk/Fuse");
  assert.equal(githubRepo("https://github.com/J-F-Liu/lopdf.git"), "J-F-Liu/lopdf");
  assert.equal(githubRepo("https://github.com/yosephbernandus/pdf-parser"), "yosephbernandus/pdf-parser");
  assert.equal(githubRepo("https://gitlab.com/a/b"), undefined);
  assert.equal(githubRepo(null), undefined);
});
