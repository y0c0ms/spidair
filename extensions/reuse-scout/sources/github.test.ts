// GitHub source with a fake gh runner (no network): search mapping, verify success/404/failure,
// URL normalization, garbage refs that never reach gh, and the dedupe key.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dedupeKey, parseRepoRef, searchGithub, verifyGithub } from "./github.ts";

const fixture = (name: string) =>
  readFileSync(new URL(`../fixtures/github/${name}`, import.meta.url), "utf8");

// A gh stand-in: answers with `reply(args)` and records every call's args.
function fakeGh(reply: (args: string[]) => string | Promise<string>) {
  const calls: string[][] = [];
  const gh = async (args: string[]) => {
    calls.push(args);
    return reply(args);
  };
  return { gh, calls };
}

test("searchGithub maps gh search results to candidates", async () => {
  const { gh, calls } = fakeGh(() => fixture("search-pdf-text-extraction.json"));
  const out = await searchGithub("pdf text extraction", { gh }, 8);
  assert.deepEqual(calls[0]?.slice(0, 5), ["search", "repos", "pdf text extraction", "--limit", "8"]);
  assert.equal(out.length, 8);
  const zpdf = out.find((c) => c.name === "Lulzx/zpdf");
  assert.deepEqual(zpdf, {
    source: "github",
    name: "Lulzx/zpdf",
    url: "https://github.com/Lulzx/zpdf",
    repo: "Lulzx/zpdf",
    description: zpdf?.description,
    stars: 926,
    lastRelease: "2026-08-13T15:28:24Z",
    archived: false,
    fork: false,
    license: "CC0-1.0",
    verified: false,
  });
  assert.ok(zpdf?.description?.startsWith("Zero-copy"));
  // empty license key -> unknown, not a fake id
  const stavrakis = out.find((c) => c.name === "g-stavrakis/PDF_Text_Extraction");
  assert.equal(stavrakis?.license, undefined);
  assert.equal(stavrakis?.description, undefined);
});

test("searchGithub: NOASSERTION license is unknown and archived is kept", async () => {
  const rows = [
    {
      fullName: "a/one",
      description: "d",
      stargazersCount: 3,
      pushedAt: "2020-01-01T00:00:00Z",
      isArchived: true,
      isFork: true,
      license: { key: "other", name: "Other", url: "" },
      url: "https://github.com/a/one",
    },
    {
      fullName: "a/two",
      description: "",
      stargazersCount: 1,
      pushedAt: "2020-01-01T00:00:00Z",
      isArchived: false,
      isFork: false,
      license: { spdxId: "NOASSERTION" },
      url: "https://github.com/a/two",
    },
  ];
  const { gh } = fakeGh(() => JSON.stringify(rows));
  const [one, two] = await searchGithub("x", { gh });
  assert.equal(one?.license, undefined);
  assert.equal(one?.archived, true);
  assert.equal(one?.fork, true);
  assert.equal(two?.license, undefined);
  assert.equal(two?.description, undefined);
});

test("searchGithub propagates gh errors", async () => {
  const { gh } = fakeGh(() => Promise.reject(new Error("gh failed: 4")));
  await assert.rejects(searchGithub("q", { gh }), /gh failed: 4/);
});

test("verifyGithub success maps the repo and marks it verified", async () => {
  const { gh, calls } = fakeGh(() => fixture("repo-active.json"));
  const c = await verifyGithub("Lulzx/zpdf", { gh });
  assert.deepEqual(calls, [["api", "repos/Lulzx/zpdf"]]);
  assert.equal(c.source, "github");
  assert.equal(c.name, "Lulzx/zpdf");
  assert.equal(c.url, "https://github.com/Lulzx/zpdf");
  assert.equal(c.repo, "Lulzx/zpdf");
  assert.equal(c.stars, 926);
  assert.equal(c.lastRelease, "2026-08-13T15:28:24Z");
  assert.equal(c.archived, false);
  assert.equal(c.fork, false);
  assert.equal(c.license, "CC0-1.0");
  assert.equal(c.verified, true);
  assert.equal(c.dropReason, undefined);
});

test("verifyGithub keeps archived repos and a null license as unknown", async () => {
  const { gh } = fakeGh(() => fixture("repo-archived.json"));
  const c = await verifyGithub("usaicop/pdf-text-extraction", { gh });
  assert.equal(c.archived, true);
  assert.equal(c.license, undefined);
  assert.equal(c.description, undefined);
  assert.equal(c.verified, true);
});

test("verifyGithub: NOASSERTION spdx id is unknown", async () => {
  const body = JSON.stringify({
    full_name: "a/b",
    html_url: "https://github.com/a/b",
    license: { key: "other", spdx_id: "NOASSERTION" },
  });
  const { gh } = fakeGh(() => body);
  assert.equal((await verifyGithub("a/b", { gh })).license, undefined);
});

test("verifyGithub 404 -> does not exist, without leaking stderr", async () => {
  const { gh } = fakeGh(() => {
    throw new Error("gh failed: Not Found");
  });
  const c = await verifyGithub("nobody/nothing", { gh });
  assert.deepEqual(c, {
    source: "github",
    name: "nobody/nothing",
    url: "https://github.com/nobody/nothing",
    verified: false,
    dropReason: "does not exist",
  });
});

test("verifyGithub other gh failure -> lookup failed, never throws", async () => {
  const { gh } = fakeGh(() => {
    throw new Error("gh failed: 1");
  });
  const c = await verifyGithub("a/b", { gh });
  assert.equal(c.dropReason, "lookup failed");
  assert.equal(c.verified, false);
  assert.equal(c.name, "a/b");
});

test("verifyGithub: invalid JSON from gh -> lookup failed", async () => {
  const { gh } = fakeGh(() => "<html>");
  assert.equal((await verifyGithub("a/b", { gh })).dropReason, "lookup failed");
});

test("verifyGithub normalizes github.com URLs (/tree/main, .git)", async () => {
  const { gh, calls } = fakeGh(() => fixture("repo-active.json"));
  const c = await verifyGithub("https://github.com/Lulzx/zpdf.git/tree/main", { gh });
  assert.deepEqual(calls, [["api", "repos/Lulzx/zpdf"]]);
  assert.equal(c.verified, true);
  await verifyGithub("https://github.com/Lulzx/zpdf/tree/main/src?x=1#y", { gh });
  assert.deepEqual(calls[1], ["api", "repos/Lulzx/zpdf"]);
  await verifyGithub("github.com/Lulzx/zpdf", { gh });
  assert.deepEqual(calls[2], ["api", "repos/Lulzx/zpdf"]);
});

test("parseRepoRef accepts owner/repo and rejects the rest", () => {
  assert.equal(parseRepoRef("Lulzx/zpdf"), "Lulzx/zpdf");
  assert.equal(parseRepoRef("https://github.com/a/b.git"), "a/b");
  assert.equal(parseRepoRef("a/b/c/d"), null);
  assert.equal(parseRepoRef("x"), null);
  assert.equal(parseRepoRef("a/.."), null);
  assert.equal(parseRepoRef("a b/c"), null);
  assert.equal(parseRepoRef("https://github.com/a"), null);
});

test("garbage refs -> not a repository, gh never called", async () => {
  for (const ref of ["a/b/c/d", "x", "https://example.com/a/b", "a b/c", "https://github.com/a"]) {
    const { gh, calls } = fakeGh(() => {
      throw new Error("must not be called");
    });
    const c = await verifyGithub(ref, { gh });
    assert.deepEqual(c, { source: "github", name: ref, url: ref, verified: false, dropReason: "not a repository" });
    assert.equal(calls.length, 0, ref);
  }
});

test("dedupeKey uses lowercased owner/repo, else source:name", () => {
  assert.equal(
    dedupeKey({ source: "github", name: "Lulzx/ZPDF", url: "u", repo: "Lulzx/ZPDF", verified: false }),
    "lulzx/zpdf",
  );
  assert.equal(
    dedupeKey({ source: "github", name: "Foo/Bar", url: "u", verified: false }),
    "github:foo/bar",
  );
  assert.equal(
    dedupeKey({ source: "npm", name: "Left-Pad", url: "u", verified: false }),
    "npm:left-pad",
  );
});
