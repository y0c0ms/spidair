// Shared helpers for the browser-agent scripts (Node 24: global WebSocket and fetch).
// Nothing here prints secrets: daemon.json's token and viewToken are only passed on, never logged.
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

/** One MCP session (stdio) with the fork's server. `run(text)` sends the `browser` tool and returns its text */
export async function openBrowserSession(forkDir, name) {
  const { Client, StdioClientTransport } = await mcpSdk(forkDir);
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [path.join(path.resolve(forkDir), "packages", "mcp", "dist", "index.js")],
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
