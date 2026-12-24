import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer, type Server } from "node:http";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { parseGithubRepo, repoStats, StarsError } from "./stars.ts";

interface Fake {
  url: string;
  hits: number;
  close: () => Promise<void>;
}

function serve(status: number, body: string): Promise<Fake> {
  const fake: Fake = { url: "", hits: 0, close: async () => {} };
  const server: Server = createServer((_req, res) => {
    fake.hits++;
    res.statusCode = status;
    res.setHeader("content-type", "application/json");
    res.end(body);
  });
  const { promise, resolve } = Promise.withResolvers<Fake>();
  server.listen(0, "127.0.0.1", () => {
    const port = (server.address() as { port: number }).port;
    fake.url = `http://127.0.0.1:${port}`;
    fake.close = () =>
      new Promise<void>((done) => {
        server.closeAllConnections();
        server.close(() => done());
      });
    resolve(fake);
  });
  return promise;
}

test("parseGithubRepo reads owner and repo from GitHub URLs only", () => {
  assert.deepEqual(parseGithubRepo("https://github.com/frumu-ai/tandem"), { owner: "frumu-ai", repo: "tandem" });
  assert.deepEqual(parseGithubRepo("https://github.com/a/b.git"), { owner: "a", repo: "b" });
  assert.deepEqual(parseGithubRepo("https://github.com/a/b/tree/main/packages/x"), { owner: "a", repo: "b" });
  assert.equal(parseGithubRepo("https://gitlab.com/a/b"), undefined);
  assert.equal(parseGithubRepo("https://github.com/a"), undefined);
  assert.equal(parseGithubRepo("not a url"), undefined);
  assert.equal(parseGithubRepo("https://github.com/a/b%2F..%2Fc"), undefined);
});

test("repoStats reads stars, archived and pushed_at from a recorded GitHub body, then serves the cache", async () => {
  const body = readFileSync(new URL("./fixtures/gh-repo-tandem.json", import.meta.url), "utf8");
  const fake = await serve(200, body);
  const dir = mkdtempSync(join(tmpdir(), "spidair-stars-"));
  try {
    const opts = { cacheDir: dir, baseUrl: fake.url, now: () => 1_000 };
    const first = await repoStats("frumu-ai", "tandem", opts);
    assert.deepEqual(first, { stars: 125, archived: false, pushedAt: "2026-10-06T06:26:14Z" });
    const second = await repoStats("frumu-ai", "tandem", opts);
    assert.deepEqual(second, first);
    assert.equal(fake.hits, 1);
  } finally {
    await fake.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a 404 is cached as null", async () => {
  const fake = await serve(404, "{}");
  const dir = mkdtempSync(join(tmpdir(), "spidair-stars-"));
  try {
    const opts = { cacheDir: dir, baseUrl: fake.url, now: () => 1_000 };
    assert.equal(await repoStats("a", "gone", opts), null);
    assert.equal(await repoStats("a", "gone", opts), null);
    assert.equal(fake.hits, 1);
  } finally {
    await fake.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("403 is a rate limit, 500 is not", async () => {
  const dir = mkdtempSync(join(tmpdir(), "spidair-stars-"));
  const limited = await serve(403, "{}");
  const broken = await serve(500, "{}");
  try {
    await assert.rejects(repoStats("a", "b", { cacheDir: dir, baseUrl: limited.url }), (err: unknown) => {
      assert.ok(err instanceof StarsError);
      assert.equal(err.rateLimited, true);
      return true;
    });
    await assert.rejects(repoStats("a", "c", { cacheDir: dir, baseUrl: broken.url }), (err: unknown) => {
      assert.ok(err instanceof StarsError);
      assert.equal(err.rateLimited, false);
      return true;
    });
  } finally {
    await limited.close();
    await broken.close();
    rmSync(dir, { recursive: true, force: true });
  }
});
