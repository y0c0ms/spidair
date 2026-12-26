import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer, type Server } from "node:http";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { getPageJson, pageUrl, parsePage, RegistryError, searchRegistry } from "./registry.ts";

const fixture = (name: string): string => readFileSync(new URL(`./fixtures/${name}`, import.meta.url), "utf8");
const PAGE1_CURSOR = "ai.afmr/discovery:1.0.1";

interface Reply {
  status?: number;
  body?: string;
  headers?: Record<string, string>;
  // Integration only: AbortSignal.timeout runs on the platform clock, so the reply delay is real time.
  delayMs?: number;
}

interface Fake {
  url: string;
  requests: string[];
  close: () => Promise<void>;
}

// Loopback registry. The handler sees the request URL (with query) and the number of the request.
function serve(handler: (url: URL, n: number) => Reply): Promise<Fake> {
  const requests: string[] = [];
  const server: Server = createServer((req, res) => {
    const url = new URL(req.url ?? "/", "http://fake");
    requests.push(req.url ?? "");
    const r = handler(url, requests.length);
    setTimeout(() => {
      res.statusCode = r.status ?? 200;
      for (const [k, v] of Object.entries(r.headers ?? {})) res.setHeader(k, v);
      res.end(r.body ?? "{}");
    }, r.delayMs ?? 0);
  });
  const { promise, resolve } = Promise.withResolvers<Fake>();
  server.listen(0, "127.0.0.1", () => {
    const port = (server.address() as { port: number }).port;
    resolve({
      url: `http://127.0.0.1:${port}`,
      requests,
      close: () =>
        new Promise<void>((done) => {
          server.closeAllConnections();
          server.close(() => done());
        }),
    });
  });
  return promise;
}

// Serves the two recorded latest-version pages by cursor. Any other cursor gets 404.
function recordedRegistry(extra?: (url: URL, n: number) => Reply | undefined): Promise<Fake> {
  return serve((url, n) => {
    const override = extra?.(url, n);
    if (override) return override;
    const cursor = url.searchParams.get("cursor");
    if (cursor === null) return { body: fixture("registry-latest-page1.json") };
    if (cursor === PAGE1_CURSOR) return { body: fixture("registry-latest-page2.json") };
    return { status: 404, body: "{}" };
  });
}

test("parsePage reads a recorded page: 100 entries and the next cursor", () => {
  const page = parsePage(JSON.parse(fixture("registry-latest-page1.json")));
  assert.equal(page.entries.length, 100);
  assert.equal(page.skipped, 0);
  assert.equal(page.nextCursor, PAGE1_CURSOR);
  assert.equal(page.entries[0].server.name, "ac.inference.sh/mcp");
});

test("parsePage drops entries without a name or version and keeps a missing description as empty", () => {
  const page = parsePage({
    servers: [
      { server: { name: "a/b", version: "1.0.0", description: "ok" } },
      { server: { version: "1.0.0" } },
      { server: { name: "c/d" } },
      { server: { name: "e/f", version: "2.0.0" } },
    ],
    metadata: {},
  });
  assert.equal(page.entries.length, 2);
  assert.equal(page.skipped, 2);
  assert.equal(page.entries[1].server.description, "");
  assert.equal(page.nextCursor, undefined);
});

test("parsePage throws when the servers array is missing", () => {
  assert.throws(() => parsePage({ metadata: {} }), /no servers array/);
});

test("pageUrl sends limit, version=latest, search and cursor", () => {
  const url = new URL(pageUrl({ baseUrl: "https://reg.example/", search: "file system", pageSize: 50, cursor: "a/b:1" }));
  assert.equal(url.pathname, "/v0/servers");
  assert.equal(url.searchParams.get("limit"), "50");
  assert.equal(url.searchParams.get("version"), "latest");
  assert.equal(url.searchParams.get("search"), "file system");
  assert.equal(url.searchParams.get("cursor"), "a/b:1");
});

test("searchRegistry follows cursors and stops at the request budget", async () => {
  const fake = await recordedRegistry();
  try {
    const out = await searchRegistry({ baseUrl: fake.url, maxRequests: 2 });
    assert.equal(out.entries.length, 200);
    assert.equal(out.requests, 2);
    assert.equal(out.truncated, true);
    assert.equal(out.error, undefined);
    assert.ok(fake.requests.every((r) => r.includes("version=latest")));
    assert.ok(fake.requests[1].includes("cursor=" + encodeURIComponent(PAGE1_CURSOR)));
  } finally {
    await fake.close();
  }
});

test("searchRegistry stops at maxEntries and reports truncation", async () => {
  const fake = await recordedRegistry();
  try {
    const out = await searchRegistry({ baseUrl: fake.url, maxRequests: 5, maxEntries: 150 });
    assert.equal(out.entries.length, 150);
    assert.equal(out.truncated, true);
    assert.equal(out.requests, 2);
  } finally {
    await fake.close();
  }
});

test("searchRegistry sends the search keyword", async () => {
  const fake = await serve(() => ({ body: fixture("registry-search-docker.json") }));
  try {
    const out = await searchRegistry({ baseUrl: fake.url, search: "docker", maxRequests: 3 });
    assert.equal(out.entries.length, 32);
    assert.equal(out.truncated, false);
    assert.ok(fake.requests[0].includes("search=docker"));
  } finally {
    await fake.close();
  }
});

test("a first-page HTTP error throws RegistryError with the status", async () => {
  const fake = await serve(() => ({ status: 500, body: "boom" }));
  try {
    await assert.rejects(searchRegistry({ baseUrl: fake.url }), (err: unknown) => {
      assert.ok(err instanceof RegistryError);
      assert.equal(err.status, 500);
      return true;
    });
  } finally {
    await fake.close();
  }
});

test("a later-page error returns the partial result with the error and Retry-After", async () => {
  const fake = await recordedRegistry((url) =>
    url.searchParams.get("cursor") === PAGE1_CURSOR ? { status: 503, headers: { "retry-after": "30" } } : undefined,
  );
  try {
    const out = await searchRegistry({ baseUrl: fake.url, maxRequests: 5 });
    assert.equal(out.entries.length, 100);
    assert.equal(out.truncated, true);
    assert.match(out.error ?? "", /HTTP 503/);
    assert.equal(out.retryAfterSec, 30);
  } finally {
    await fake.close();
  }
});

test("a slow registry hits the timeout", async () => {
  const fake = await serve(() => ({ body: "{}", delayMs: 400 }));
  try {
    await assert.rejects(getPageJson(fake.url + "/v0/servers", { timeoutMs: 50 }), /timeout after 50 ms/);
  } finally {
    await fake.close();
  }
});

test("a body that is not JSON is an error", async () => {
  const fake = await serve(() => ({ body: "<html>" }));
  try {
    await assert.rejects(getPageJson(fake.url + "/v0/servers"), /not JSON/);
  } finally {
    await fake.close();
  }
});

test("a network failure becomes RegistryError", async () => {
  const fetchFn = (() => Promise.reject(new TypeError("fetch failed"))) as unknown as typeof fetch;
  await assert.rejects(searchRegistry({ baseUrl: "http://unused", fetchFn }), (err: unknown) => {
    assert.ok(err instanceof RegistryError);
    assert.match(err.message, /network error: fetch failed/);
    return true;
  });
});

test("cached pages are served without a request while fresh", async () => {
  const dir = mkdtempSync(join(tmpdir(), "spidair-registry-"));
  const fake = await recordedRegistry();
  try {
    const now = () => 1_000_000;
    const first = await searchRegistry({ baseUrl: fake.url, maxRequests: 2, maxEntries: 150, cacheDir: dir, now });
    assert.equal(first.requests, 2);
    assert.equal(first.entries.length, 150);
    const second = await searchRegistry({ baseUrl: fake.url, maxRequests: 2, maxEntries: 150, cacheDir: dir, now });
    assert.equal(second.requests, 0);
    assert.equal(second.cacheHits, 2);
    assert.equal(second.entries.length, 150);
    assert.equal(fake.requests.length, 2);
  } finally {
    await fake.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("an expired cache page is used when the registry fails, and marked stale", async () => {
  const dir = mkdtempSync(join(tmpdir(), "spidair-registry-"));
  let up = true;
  const fake = await serve(() => (up ? { body: fixture("registry-latest-page1.json") } : { status: 500 }));
  try {
    await searchRegistry({ baseUrl: fake.url, maxRequests: 1, cacheDir: dir, cacheTtlMs: 1000, now: () => 1_000 });
    up = false;
    const out = await searchRegistry({ baseUrl: fake.url, maxRequests: 1, cacheDir: dir, cacheTtlMs: 1000, now: () => 10_000 });
    assert.equal(out.stale, true);
    assert.equal(out.entries.length, 100);
    assert.match(out.error ?? "", /HTTP 500/);
    assert.equal(out.requests, 1);
  } finally {
    await fake.close();
    rmSync(dir, { recursive: true, force: true });
  }
});
