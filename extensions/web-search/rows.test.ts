import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { PARALLEL_WARNING } from "../../lib/packages/config.mjs";
import { WEB_SEARCH_GROUP, enabledProviders, usedProviders, webSearchRows, withWarning } from "./rows.ts";

function agentDir(webSearch?: unknown): string {
  const dir = mkdtempSync(join(tmpdir(), "web-search-rows-"));
  if (webSearch !== undefined) {
    writeFileSync(join(dir, "web-search.json"), typeof webSearch === "string" ? webSearch : JSON.stringify(webSearch));
  }
  return dir;
}

function row(rows: ReturnType<typeof webSearchRows>, id: string) {
  const found = rows.find((candidate) => candidate.id === `web-search.${id}`);
  assert.ok(found, `no row web-search.${id}`);
  return found;
}

test("every provider is a toggle in one group, Parallel off until it is turned on", () => {
  const dir = agentDir();
  try {
    const rows = webSearchRows(dir);
    assert.deepEqual(rows.map((r) => r.id), ["web-search.searxng", "web-search.duckduckgo", "web-search.parallel-mcp"]);
    assert.deepEqual(rows.map((r) => r.group), [WEB_SEARCH_GROUP, WEB_SEARCH_GROUP, WEB_SEARCH_GROUP]);
    assert.deepEqual(rows.map((r) => r.kind), ["toggle", "toggle", "toggle"]);
    assert.deepEqual(rows.map((r) => r.value()), [true, true, false], "SearXNG and DuckDuckGo on, Parallel off");
    assert.equal(row(rows, "parallel-mcp").save, undefined, "the row is saved as it changes, not as a config default");
    assert.equal(row(rows, "searxng").warn?.(true), undefined);
    assert.equal(row(rows, "parallel-mcp").warn?.(false), undefined);
    assert.equal(row(rows, "parallel-mcp").warn?.(true), PARALLEL_WARNING, "the row carries the warning");
    assert.match(row(rows, "parallel-mcp").help, /not private/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the rows show what web-search.json says", () => {
  const dir = agentDir({ searchRouting: { providers: ["parallel-mcp", "searxng"] } });
  try {
    const rows = webSearchRows(dir);
    assert.deepEqual(rows.map((r) => r.value()), [true, false, true], "DuckDuckGo is off, Parallel is on");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a change is written to web-search.json for both engines, and the row reads it back", () => {
  const dir = agentDir({ toolActivation: "eager", searchRouting: { providers: ["searxng", "duckduckgo"] } });
  try {
    const rows = webSearchRows(dir);
    row(rows, "parallel-mcp").set(true);
    const written = JSON.parse(readFileSync(join(dir, "web-search.json"), "utf8"));
    assert.deepEqual(written.searchRouting.providers, ["searxng", "duckduckgo", "parallel-mcp"], "the Rust engine reads this list");
    assert.deepEqual(written.webSearch.allowedProviders, ["searxng", "duckduckgo", "parallel-mcp"], "pi-web-access refuses a chain its allowed list leaves out");
    assert.equal(written.toolActivation, "eager", "the other keys are kept");
    assert.deepEqual(rows.map((r) => r.value()), [true, true, true], "the values are read from the file, not held");

    row(rows, "searxng").set(false);
    assert.deepEqual(enabledProviders(dir), ["duckduckgo", "parallel-mcp"]);
    row(rows, "searxng").set(true);
    assert.deepEqual(enabledProviders(dir), ["searxng", "duckduckgo", "parallel-mcp"], "a provider back on takes its place");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the last provider cannot be turned off, and a file that is not an object is not overwritten", () => {
  const dir = agentDir({ searchRouting: { providers: ["duckduckgo"] } });
  try {
    const rows = webSearchRows(dir);
    assert.throws(() => row(rows, "duckduckgo").set(false), /at least one web search provider/);
    assert.deepEqual(enabledProviders(dir), ["duckduckgo"]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
  const broken = agentDir("[1, 2]");
  try {
    assert.throws(() => row(webSearchRows(broken), "parallel-mcp").set(true), /JSON object/);
    assert.equal(readFileSync(join(broken, "web-search.json"), "utf8"), "[1, 2]");
  } finally {
    rmSync(broken, { recursive: true, force: true });
  }
});

test("the providers of a result are read from its details", () => {
  assert.deepEqual(usedProviders({ queryProviders: [{ query: "q", providers: ["parallel-mcp"] }] }), ["parallel-mcp"]);
  assert.deepEqual(
    usedProviders({ queryProviders: [{ providers: ["searxng"] }, { providers: ["parallel-mcp", "parallel-mcp"] }] }),
    ["searxng", "parallel-mcp"],
  );
  assert.deepEqual(usedProviders({ provider: "parallel-mcp" }), ["parallel-mcp"]);
  assert.deepEqual(usedProviders({ queryProviders: [] }), [], "an error result names no provider");
  assert.deepEqual(usedProviders(undefined), []);
});

test("the warning is added as a last text block", () => {
  const content = [{ type: "text", text: "Results for ..." }];
  const withWarn = withWarning(content);
  assert.equal(withWarn.length, 2);
  assert.deepEqual(withWarn[1], { type: "text", text: PARALLEL_WARNING });
  assert.equal(content.length, 1, "the result it came from is left alone");
});
