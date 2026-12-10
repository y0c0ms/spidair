import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer, type Server } from "node:http";
import { parseRunning, running, unload } from "./llamaswap.ts";

interface Fake {
  url: string;
  close: () => Promise<void>;
}

// The fake server answers after `delayMs` with a real timer. Only the timeout test uses it, because
// AbortSignal.timeout runs on the platform clock and cannot be faked here.
function serve(handler: (url: string) => { status?: number; body: string; delayMs?: number }): Promise<Fake> {
  const server: Server = createServer((req, res) => {
    const r = handler(req.url ?? "");
    setTimeout(() => {
      res.statusCode = r.status ?? 200;
      res.end(r.body);
    }, r.delayMs ?? 0);
  });
  const { promise, resolve } = Promise.withResolvers<Fake>();
  server.listen(0, "127.0.0.1", () => {
    const port = (server.address() as { port: number }).port;
    resolve({
      url: `http://127.0.0.1:${port}/`,
      close: () =>
        new Promise<void>((done) => {
          server.closeAllConnections();
          server.close(() => done());
        }),
    });
  });
  return promise;
}

test("parseRunning reads model, state, ttl and cmd", () => {
  const out = parseRunning({
    running: [{ model: "qwen", state: "ready", ttl: 300, cmd: "llama-server" }, { model: "gemma", state: "starting" }],
  });
  assert.deepEqual(out, [
    { model: "qwen", state: "ready", ttl: 300, cmd: "llama-server" },
    { model: "gemma", state: "starting" },
  ]);
});

test("parseRunning accepts an empty list", () => {
  assert.deepEqual(parseRunning({ running: [] }), []);
});

test("parseRunning throws on a missing running array", () => {
  assert.throws(() => parseRunning({}), /no running array/);
  assert.throws(() => parseRunning(null), /no running array/);
});

test("parseRunning throws on an entry without model or state", () => {
  assert.throws(() => parseRunning({ running: [{ model: "qwen" }] }), /without model or state/);
  assert.throws(() => parseRunning({ running: [42] }), /without model or state/);
});

test("running() reads /running from a live HTTP server", async () => {
  const seen: string[] = [];
  const srv = await serve((url) => {
    seen.push(url);
    return { body: JSON.stringify({ running: [{ model: "qwen", state: "ready", ttl: 60 }] }) };
  });
  try {
    assert.deepEqual(await running(srv.url), [{ model: "qwen", state: "ready", ttl: 60 }]);
    assert.deepEqual(seen, ["/running"]);
  } finally {
    await srv.close();
  }
});

test("running() throws on HTTP errors", async () => {
  const srv = await serve(() => ({ status: 500, body: "boom" }));
  try {
    await assert.rejects(running(srv.url), /HTTP 500/);
  } finally {
    await srv.close();
  }
});

test("unload() calls /unload and accepts the OK answer", async () => {
  const seen: string[] = [];
  const srv = await serve((url) => {
    seen.push(url);
    return { body: "OK" };
  });
  try {
    await unload(srv.url);
    assert.deepEqual(seen, ["/unload"]);
  } finally {
    await srv.close();
  }
});

test("running() times out instead of hanging", async () => {
  const srv = await serve(() => ({ body: "{}", delayMs: 500 }));
  try {
    await assert.rejects(running(srv.url, { timeoutMs: 50 }));
  } finally {
    await srv.close();
  }
});
