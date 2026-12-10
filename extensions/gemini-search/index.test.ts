// gemini_answer with a fake browser-search server (node:http on 127.0.0.1, temp agent dir): the answer returned with the
// mode passed through, a server {error}, the timeout, a cancel, and start-on-need when the port file is missing.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer, type Server } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { writePortFile } from "../../lib/browser-search/lifecycle.mjs";
import geminiSearch, { GEMINI_TOOL, geminiAnswer, resolveAgentDir } from "./index.ts";

interface Fake {
  server: Server;
  port: number;
  requests: URL[];
  close(): Promise<void>;
}

// Answers /health with ok, and /gemini with `reply(url)`. `delayMs` holds the /gemini reply back.
async function fakeServer(reply: (url: URL) => unknown, delayMs = 0): Promise<Fake> {
  const requests: URL[] = [];
  const server = createServer((req, res) => {
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    if (url.pathname === "/health") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ ok: true }));
      return;
    }
    requests.push(url);
    setTimeout(() => {
      if (res.destroyed) return;
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify(reply(url)));
    }, delayMs);
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = (server.address() as { port: number }).port;
  return {
    server,
    port,
    requests,
    close: () =>
      new Promise<void>((resolve) => {
        server.closeAllConnections?.();
        server.close(() => resolve());
      }),
  };
}

function agentDirWith(port?: number): string {
  const dir = mkdtempSync(join(tmpdir(), "spidair-gemini-"));
  if (port !== undefined) writePortFile(dir, { port, pid: process.pid });
  return dir;
}

const noEnsure = async () => {
  throw new Error("ensure must not run when the server is healthy");
};

test("the answer text is returned and the mode is passed through to /gemini", async () => {
  const fake = await fakeServer((url) => ({ text: `answer for ${url.searchParams.get("q")}`, secs: 3, cached: false }));
  const agentDir = agentDirWith(fake.port);
  try {
    const out = await geminiAnswer({ query: "what is zig", mode: "repos" }, undefined, { agentDir, ensure: noEnsure });
    assert.equal(out.text, "answer for what is zig");
    assert.equal(out.secs, 3);
    assert.equal(out.cached, false);
    assert.equal(fake.requests.length, 1);
    assert.equal(fake.requests[0].pathname, "/gemini");
    assert.equal(fake.requests[0].searchParams.get("mode"), "repos");
  } finally {
    await fake.close();
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("the default mode is answer", async () => {
  const fake = await fakeServer(() => ({ text: "ok", secs: 1, cached: true }));
  const agentDir = agentDirWith(fake.port);
  try {
    await geminiAnswer({ query: "q" }, undefined, { agentDir, ensure: noEnsure });
    assert.equal(fake.requests[0].searchParams.get("mode"), "answer");
  } finally {
    await fake.close();
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("a server {error} becomes an error with the server's message", async () => {
  const fake = await fakeServer(() => ({ error: "gemini page needs sign-in" }));
  const agentDir = agentDirWith(fake.port);
  try {
    await assert.rejects(geminiAnswer({ query: "q" }, undefined, { agentDir, ensure: noEnsure }), /gemini page needs sign-in/);
  } finally {
    await fake.close();
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("the timeout aborts a slow answer with a timeout error", async () => {
  const fake = await fakeServer(() => ({ text: "late" }), 5000);
  const agentDir = agentDirWith(fake.port);
  try {
    const started = Date.now();
    await assert.rejects(geminiAnswer({ query: "q" }, undefined, { agentDir, ensure: noEnsure, timeoutMs: 150 }), /timed out/);
    assert.ok(Date.now() - started < 3000, "returns at the timeout, not when the server would answer");
  } finally {
    await fake.close();
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("the tool's cancel signal aborts the request", async () => {
  const fake = await fakeServer(() => ({ text: "late" }), 5000);
  const agentDir = agentDirWith(fake.port);
  const controller = new AbortController();
  try {
    const pending = geminiAnswer({ query: "q" }, controller.signal, { agentDir, ensure: noEnsure });
    setTimeout(() => controller.abort(), 100);
    const started = Date.now();
    await assert.rejects(pending, /cancelled/);
    assert.ok(Date.now() - started < 3000);
  } finally {
    await fake.close();
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("start-on-need: with no port file, ensure is called and its server answers", async () => {
  const fake = await fakeServer(() => ({ text: "started and answered" }));
  const agentDir = agentDirWith();
  const calls: Array<{ agentDir: string }> = [];
  try {
    const ensure = async (opts: { agentDir: string }) => {
      calls.push(opts);
      return { url: `http://127.0.0.1:${fake.port}`, port: fake.port, started: true };
    };
    const out = await geminiAnswer({ query: "q" }, undefined, { agentDir, ensure });
    assert.equal(out.text, "started and answered");
    assert.deepEqual(calls, [{ agentDir }]);
  } finally {
    await fake.close();
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("a server that cannot start makes the tool fail with the start error", async () => {
  const agentDir = agentDirWith();
  try {
    const ensure = async () => {
      throw new Error("browser search server did not start");
    };
    await assert.rejects(geminiAnswer({ query: "q" }, undefined, { agentDir, ensure }), /did not start/);
  } finally {
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("the extension registers gemini_answer with query and an optional mode", async () => {
  const tools: Array<{ name: string; parameters: any; execute: Function }> = [];
  const fakePi = { registerTool: (t: any) => tools.push(t) } as unknown as ExtensionAPI;
  geminiSearch(fakePi);
  assert.equal(tools.length, 1);
  assert.equal(tools[0].name, GEMINI_TOOL);
  assert.deepEqual(tools[0].parameters.required, ["query"]);
  assert.ok("mode" in tools[0].parameters.properties);
});

test("a cancel during server start-up is honoured quickly (ensure never resolves)", async () => {
  const agentDir = agentDirWith();
  const controller = new AbortController();
  try {
    const ensure = () => new Promise<never>(() => {});
    const pending = geminiAnswer({ query: "q" }, controller.signal, { agentDir, ensure });
    setTimeout(() => controller.abort(), 100);
    const started = Date.now();
    await assert.rejects(pending, /cancelled/);
    assert.ok(Date.now() - started < 3000, "rejects at the cancel, not when start-up would end");
  } finally {
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("a 429 reply appends the retry delay to the error, without the query", async () => {
  const server = createServer((req, res) => {
    if (req.url?.startsWith("/health")) {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ ok: true }));
      return;
    }
    res.writeHead(429, { "content-type": "application/json" });
    res.end(JSON.stringify({ error: "gemini is busy", retryAfterSecs: 30 }));
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = (server.address() as { port: number }).port;
  const agentDir = agentDirWith(port);
  try {
    await assert.rejects(
      geminiAnswer({ query: "secret query text" }, undefined, { agentDir, ensure: noEnsure }),
      (err: Error) => {
        assert.match(err.message, /gemini is busy, retry in 30 s/);
        assert.ok(!err.message.includes("secret query text"));
        return true;
      },
    );
  } finally {
    server.closeAllConnections?.();
    await new Promise<void>((resolve) => server.close(() => resolve()));
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("a failed fetch never echoes the query (undici messages can carry the URL)", async () => {
  const agentDir = agentDirWith();
  try {
    const ensure = async () => ({ url: "http://127.0.0.1:1", port: 1, started: true });
    const fetchFail = async (input: unknown) => {
      throw new TypeError(`fetch failed for ${String(input)}`);
    };
    await assert.rejects(
      geminiAnswer({ query: "leaky needle query" }, undefined, { agentDir, ensure, fetch: fetchFail as typeof fetch }),
      (err: Error) => {
        assert.match(err.message, /unreachable/);
        assert.ok(!err.message.includes("leaky needle query"));
        assert.ok(!err.message.includes("?q="));
        return true;
      },
    );
  } finally {
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("resolveAgentDir uses SPIDAIR_AGENT_DIR, else ~/.config/spidair/agent", () => {
  assert.equal(resolveAgentDir({ SPIDAIR_AGENT_DIR: "/x/agent" }, "/home/u"), "/x/agent");
  assert.equal(resolveAgentDir({}, "/home/u"), join("/home/u", ".config", "spidair", "agent"));
});
