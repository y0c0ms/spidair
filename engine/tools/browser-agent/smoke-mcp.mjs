// Smoke test for the Browser MCP server (one `browser` tool) driven over stdio.
// Usage: node smoke-mcp.mjs <path-to-browsermcp-fork> [--port <daemon port>]
// Serves fixture/index.html on 127.0.0.1, then: goto, snapshot, click, type, get text, screenshot.
// Prints each step's result (no secrets, no file contents) and exits 1 on any failure.
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const forkArg = process.argv[2];
if (!forkArg) {
  console.error("usage: node smoke-mcp.mjs <path-to-browsermcp-fork>");
  process.exit(2);
}
const fork = path.resolve(forkArg);
const mcpDir = path.join(fork, "packages", "mcp");
const require = createRequire(path.join(mcpDir, "package.json"));
const { Client } = await import(pathToFileURL(require.resolve("@modelcontextprotocol/sdk/client/index.js")).href);
const { StdioClientTransport } = await import(
  pathToFileURL(require.resolve("@modelcontextprotocol/sdk/client/stdio.js")).href
);

const html = await readFile(path.join(here, "fixture", "index.html"));
const site = createServer((req, res) => {
  if (req.url !== "/index.html") {
    res.writeHead(404).end();
    return;
  }
  res.writeHead(200, { "content-type": "text/html; charset=utf-8" }).end(html);
});
await new Promise((resolve) => site.listen(0, "127.0.0.1", resolve));
const url = `http://127.0.0.1:${site.address().port}/index.html`;

const serverArgs = [path.join(mcpDir, "dist", "index.js")];
const portIndex = process.argv.indexOf("--port");
if (portIndex > 0) serverArgs.push("--port", process.argv[portIndex + 1]);
const transport = new StdioClientTransport({
  command: process.execPath,
  args: serverArgs,
  stderr: "pipe",
});
const client = new Client({ name: "spidair-browser-agent-smoke", version: "0.1.0" });

let failures = 0;
function check(name, ok, detail) {
  if (!ok) failures++;
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail ? ` — ${detail}` : ""}`);
}
const textOf = (result) =>
  (result.content ?? []).filter((part) => part.type === "text").map((part) => part.text).join("\n");

async function run(commands) {
  return client.callTool({ name: "browser", arguments: { commands: commands.join("\n") } });
}

try {
  await client.connect(transport);
  const { tools } = await client.listTools();
  check("tools/list exposes one tool named browser", tools.length === 1 && tools[0].name === "browser", tools.map((t) => t.name).join(","));

  const nav = await run([`goto ${url}`, "get title"]);
  check("goto fixture page", !nav.isError && textOf(nav).includes("Browser agent smoke fixture"), textOf(nav).split("\n").slice(0, 2).join(" | "));

  const snap = await run(["snapshot -i"]);
  check("snapshot lists the Go button", !snap.isError && /button.*Go|Go.*button/s.test(textOf(snap)), `${textOf(snap).length} chars`);

  const typed = await run(['click getByLabel("Name")', 'type "smoke"', 'click getByRole("button", { name: "Go" })', "get text #out"]);
  const typedText = textOf(typed);
  check("click, type, click Go", !typed.isError && typedText.includes("clicked:smoke"), typedText.split("\n").pop());

  const shot = await run(["screenshot"]);
  const image = (shot.content ?? []).find((part) => part.type === "image");
  check("screenshot returns a JPEG", !shot.isError && image?.mimeType === "image/jpeg" && image.data?.length > 1000, image ? `${image.mimeType}, ${image.data.length} base64 chars` : textOf(shot));

  const tabs = await run(["tab list"]);
  check("tab list answers", !tabs.isError, `${textOf(tabs).split("\n").length} lines`);
} catch (error) {
  failures++;
  console.log(`FAIL exception — ${error instanceof Error ? error.message : String(error)}`);
} finally {
  await client.close().catch(() => {});
  site.close();
}
console.log(failures === 0 ? "SMOKE OK" : `SMOKE FAILED (${failures})`);
process.exit(failures === 0 ? 0 : 1);
