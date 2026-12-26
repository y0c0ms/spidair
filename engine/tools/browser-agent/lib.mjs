// Shared helpers for the browser-agent scripts (Node 24: global WebSocket and fetch).
// Nothing here prints secrets: daemon.json's token and viewToken are only passed on, never logged.
import { rmSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { homedir } from "node:os";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

export const here = path.dirname(fileURLToPath(import.meta.url));
export const fixtureDir = path.join(here, "fixture");

/** Loads the MCP SDK from the fork's own node_modules and returns the client and stdio transport classes */
export async function mcpSdk(forkDir) {
  const require = createRequire(path.join(path.resolve(forkDir), "packages", "mcp", "package.json"));
  const client = await import(pathToFileURL(require.resolve("@modelcontextprotocol/sdk/client/index.js")).href);
  const stdio = await import(pathToFileURL(require.resolve("@modelcontextprotocol/sdk/client/stdio.js")).href);
  return { Client: client.Client, StdioClientTransport: stdio.StdioClientTransport };
}

/**
 * One MCP session (stdio) with the fork's server. `run(text)` sends the `browser` tool and returns its text. `daemonJson`
 * names the daemon to drive (its home is the file's folder); without it the machine's own one is used
 */
export async function openBrowserSession(forkDir, name, daemonJson) {
  const { Client, StdioClientTransport } = await mcpSdk(forkDir);
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [path.join(path.resolve(forkDir), "packages", "mcp", "dist", "index.js"), ...daemonPort(daemonJson)],
    // The SDK passes on six variables only: without this BROWSER_MCP_HOME is lost, and the default daemon is driven
    env: { ...process.env, ...(daemonJson ? { BROWSER_MCP_HOME: path.dirname(path.resolve(daemonJson)) } : {}) },
    stderr: "pipe",
  });
  const client = new Client({ name, version: "0.1.0" });
  await client.connect(transport);
  return {
    async run(command) {
      const result = await client.callTool({ name: "browser", arguments: { commands: command } });
      const text = (result.content ?? []).filter((p) => p.type === "text").map((p) => p.text).join("\n");
      return { isError: !!result.isError, text, images: (result.content ?? []).filter((p) => p.type === "image") };
    },
    async close() {
      await client.close().catch(() => {});
    },
  };
}

/** `--port` for a daemon on a port of its own, which writes daemon-<port>.json */
function daemonPort(daemonJson) {
  const port = /^daemon-(\d+)\.json$/.exec(path.basename(daemonJson ?? ""))?.[1];
  return port ? ["--port", port] : [];
}

/**
 * For a run that starts a browser on a copy of a profile: when it ends before its own cleanup (Ctrl+C, SIGTERM, a closed
 * terminal, an error nobody caught such as a browser that is not there), the process groups and the temp folder of `run`
 * go too. `run` is read at that moment: { groups: [pgid], tmp }
 */
export function cleanUpOnEarlyExit(run) {
  const end = (code, why) => {
    console.log(`FAIL the run ended early — ${why}`);
    const { groups, tmp } = run();
    for (const pgid of groups) {
      try {
        if (pgid > 1) process.kill(-pgid, "SIGKILL");
      } catch {}
    }
    // The killed browser's files may still be closing
    rmSync(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
    process.exit(code);
  };
  for (const [signal, number] of [["SIGHUP", 1], ["SIGINT", 2], ["SIGTERM", 15]]) process.on(signal, () => end(128 + number, signal));
  process.on("uncaughtException", (error) => end(1, error.message));
}

/** The first frame after `since` whose picture is not `before` (the element picker's highlight), else the newest one after it */
export function highlight(frames, since, before) {
  const after = frames.filter((f) => f.at >= since);
  const shown = after.find((f) => f.jpeg !== before);
  return { ok: !!shown, jpeg: (shown ?? after.at(-1))?.jpeg };
}

/**
 * The last frame that `matches`, some time after `action` brought up a page. Not the first one: a page's size can change a
 * moment after it opens. `samePage` is for a reload, where the address tells nothing: an animated page sends frames all the
 * time, and those before the reload is done are still the old page's. Null when no frame comes within 8 s
 */
export async function sizeAfter(frames, action, matches, { samePage = false, settleMs = 1500 } = {}) {
  let since = performance.now();
  await action();
  if (samePage) since = performance.now();
  const last = () => frames.findLast((f) => f.at >= since && matches(f)) ?? null;
  if (!(await waitFor(last, 8_000, 20))) return null;
  await sleep(settleMs);
  return last();
}

/** Reads the daemon's port and tokens from ~/.browsermcp/daemon.json (or the given path). Null while it doesn't exist */
export async function readDaemonInfo(file = path.join(homedir(), ".browsermcp", "daemon.json")) {
  try {
    const info = JSON.parse(await readFile(file, "utf8"));
    return { port: info.port, viewToken: info.viewToken };
  } catch {
    return null;
  }
}

export function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** Waits until `check()` returns a truthy value, or the timeout passes. Returns the value or null */
export async function waitFor(check, timeoutMs, stepMs = 100) {
  const end = Date.now() + timeoutMs;
  for (;;) {
    const value = await check();
    if (value) return value;
    if (Date.now() >= end) return null;
    await sleep(stepMs);
  }
}

/** Serves fixture/ on 127.0.0.1 (random port unless given). Returns { url(page), close() } */
export async function serveFixtures(port = 0) {
  const server = createServer(async (req, res) => {
    const name = (req.url ?? "/").replace(/^\//, "").split("?")[0];
    if (!/^[a-z]+\.html$/.test(name)) {
      res.writeHead(404).end();
      return;
    }
    try {
      const body = await readFile(path.join(fixtureDir, name));
      res.writeHead(200, { "content-type": "text/html; charset=utf-8" }).end(body);
    } catch {
      res.writeHead(404).end();
    }
  });
  await new Promise((resolve) => server.listen(port, "127.0.0.1", resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  return {
    url: (page) => `${base}/${page}`,
    close: () => server.close(),
  };
}
