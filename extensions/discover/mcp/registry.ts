// Client for the official MCP registry: GET /v0/servers with search, latest-version filter and cursor pages.
// Pages are cached as JSON files in a caller-owned directory. A failed fetch falls back to a stale cache page.
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { loadConfig } from "../../_shared/config.ts";
import type { McpConfig, RegistryServerEntry } from "./types.ts";

export const DEFAULT_MCP_CONFIG: McpConfig = {
  registryUrl: "https://registry.modelcontextprotocol.io",
  pageSize: 100,
  maxRequests: 5,
  maxEntries: 500,
  cacheTtlHours: 6,
  timeoutMs: 10_000,
  topN: 10,
  requireRepository: true,
  starLookups: 5,
};

// Reads `discover.mcp` from the shared config file. Missing keys keep their defaults.
export function loadMcpConfig(): McpConfig {
  const cfg = loadConfig("discover", { mcp: DEFAULT_MCP_CONFIG });
  return { ...DEFAULT_MCP_CONFIG, ...cfg.mcp };
}

export class RegistryError extends Error {
  // HTTP status when the registry answered. Undefined for network, timeout and parse errors.
  status?: number;
  // Seconds from a numeric Retry-After header on 429 or 503.
  retryAfterSec?: number;

  constructor(message: string, status?: number, retryAfterSec?: number) {
    super(message);
    this.name = "RegistryError";
    this.status = status;
    this.retryAfterSec = retryAfterSec;
  }
}

// Reads one property of an untyped JSON value. Returns undefined when the value is not an object.
function field(value: unknown, key: string): unknown {
  return typeof value === "object" && value !== null ? Reflect.get(value, key) : undefined;
}

export interface ParsedPage {
  entries: RegistryServerEntry[];
  // Entries without a string `server.name` or `server.version`. They are dropped, not fatal.
  skipped: number;
  nextCursor?: string;
}

// Throws when `servers` is missing. Entries with a missing description get "" so filters can see it.
export function parsePage(json: unknown): ParsedPage {
  const servers = field(json, "servers");
  if (!Array.isArray(servers)) throw new RegistryError("registry: response has no servers array");
  const entries: RegistryServerEntry[] = [];
  let skipped = 0;
  for (const item of servers) {
    const server = field(item, "server");
    if (typeof field(server, "name") !== "string" || typeof field(server, "version") !== "string") {
      skipped++;
      continue;
    }
    const description = field(server, "description");
    const meta = field(item, "_meta");
    // Checked above: name and version are strings. Other fields are read as the registry schema declares them.
    entries.push({
      ...(item as RegistryServerEntry),
      server: { ...(server as RegistryServerEntry["server"]), description: typeof description === "string" ? description : "" },
      ...(meta === undefined ? {} : { _meta: meta as RegistryServerEntry["_meta"] }),
    });
  }
  const cursor = field(field(json, "metadata"), "nextCursor");
  return { entries, skipped, nextCursor: typeof cursor === "string" && cursor !== "" ? cursor : undefined };
}

export interface PageQuery {
  baseUrl?: string;
  search?: string;
  pageSize?: number;
  cursor?: string;
}

// Builds one page URL. `version=latest` keeps one entry per server name.
export function pageUrl(q: PageQuery = {}): string {
  const base = (q.baseUrl ?? DEFAULT_MCP_CONFIG.registryUrl).replace(/\/+$/, "");
  const params = new URLSearchParams({ limit: String(q.pageSize ?? DEFAULT_MCP_CONFIG.pageSize), version: "latest" });
  if (q.search) params.set("search", q.search);
  if (q.cursor) params.set("cursor", q.cursor);
  return `${base}/v0/servers?${params}`;
}

export interface FetchOptions {
  timeoutMs?: number;
  fetchFn?: typeof fetch;
}

// One GET. Errors become RegistryError: timeout, network, HTTP status (with Retry-After), or invalid JSON.
export async function getPageJson(url: string, opts: FetchOptions = {}): Promise<unknown> {
  const timeoutMs = opts.timeoutMs ?? DEFAULT_MCP_CONFIG.timeoutMs;
  const fetchFn = opts.fetchFn ?? fetch;
  let res: Response;
  try {
    res = await fetchFn(url, {
      headers: { accept: "application/json", "user-agent": "spidair-discover" },
      signal: AbortSignal.timeout(timeoutMs),
    });
  } catch (err) {
    const aborted = err instanceof Error && (err.name === "TimeoutError" || err.name === "AbortError");
    if (aborted) throw new RegistryError(`registry: timeout after ${timeoutMs} ms`);
    throw new RegistryError(`registry: network error: ${err instanceof Error ? err.message : String(err)}`);
  }
  if (!res.ok) {
    const after = Number(res.headers.get("retry-after"));
    throw new RegistryError(`registry: HTTP ${res.status}`, res.status, Number.isFinite(after) && after > 0 ? after : undefined);
  }
  try {
    return await res.json();
  } catch (err) {
    const aborted = err instanceof Error && (err.name === "TimeoutError" || err.name === "AbortError");
    if (aborted) throw new RegistryError(`registry: timeout after ${timeoutMs} ms`);
    throw new RegistryError("registry: body is not JSON");
  }
}

interface CacheFile {
  fetchedAt: number;
  url: string;
  json: unknown;
}

function cacheFile(dir: string, url: string): string {
  return join(dir, `registry-${createHash("sha256").update(url).digest("hex").slice(0, 16)}.json`);
}

// A missing or corrupt cache file is a miss. Write errors are thrown: a bad cache directory is a caller error.
function readCache(dir: string, url: string): CacheFile | undefined {
  try {
    // Our own cache file. A file that does not parse counts as a miss.
    const file = JSON.parse(readFileSync(cacheFile(dir, url), "utf8")) as CacheFile;
    return typeof file.fetchedAt === "number" && file.url === url ? file : undefined;
  } catch {
    return undefined;
  }
}

function writeCache(dir: string, url: string, json: unknown, now: number): void {
  mkdirSync(dir, { recursive: true });
  const file: CacheFile = { fetchedAt: now, url, json };
  writeFileSync(cacheFile(dir, url), JSON.stringify(file));
}

export interface SearchOptions extends FetchOptions {
  baseUrl?: string;
  search?: string;
  pageSize?: number;
  // Network requests allowed for this call. Cache hits are free.
  maxRequests?: number;
  // Stop after this many entries.
  maxEntries?: number;
  cacheDir?: string;
  cacheTtlMs?: number;
  now?: () => number;
}

export interface SearchResult {
  entries: RegistryServerEntry[];
  requests: number;
  cacheHits: number;
  skipped: number;
  // True when a limit stopped the walk before the last page.
  truncated: boolean;
  // True when at least one page came from an expired cache entry after a failed fetch.
  stale: boolean;
  // Set when a later page failed and the result is partial.
  error?: string;
  retryAfterSec?: number;
}

// Walks the cursor pages. A failure on the first page with no cache throws. A failure on a later page
// returns the entries so far with `error` set and `truncated: true`.
export async function searchRegistry(opts: SearchOptions = {}): Promise<SearchResult> {
  const cfg = DEFAULT_MCP_CONFIG;
  const maxRequests = opts.maxRequests ?? cfg.maxRequests;
  const maxEntries = opts.maxEntries ?? cfg.maxEntries;
  const ttlMs = opts.cacheTtlMs ?? cfg.cacheTtlHours * 3_600_000;
  const now = opts.now ?? Date.now;
  const result: SearchResult = { entries: [], requests: 0, cacheHits: 0, skipped: 0, truncated: false, stale: false };
  let cursor: string | undefined;

  for (;;) {
    const url = pageUrl({ baseUrl: opts.baseUrl, search: opts.search, pageSize: opts.pageSize, cursor });
    const cached = opts.cacheDir ? readCache(opts.cacheDir, url) : undefined;
    let json: unknown;

    if (cached && now() - cached.fetchedAt < ttlMs) {
      json = cached.json;
      result.cacheHits++;
    } else if (result.requests >= maxRequests) {
      result.truncated = true;
      break;
    } else {
      result.requests++;
      try {
        json = await getPageJson(url, opts);
        if (opts.cacheDir) writeCache(opts.cacheDir, url, json, now());
      } catch (err) {
        const re = err instanceof RegistryError ? err : new RegistryError(String(err));
        if (cached) {
          json = cached.json;
          result.stale = true;
          result.error = re.message;
        } else if (result.entries.length === 0 && cursor === undefined) {
          throw re;
        } else {
          result.error = re.message;
          result.retryAfterSec = re.retryAfterSec;
          result.truncated = true;
          break;
        }
      }
    }

    const page = parsePage(json);
    result.skipped += page.skipped;
    result.entries.push(...page.entries);
    if (!page.nextCursor) break;
    if (result.entries.length >= maxEntries) {
      result.truncated = true;
      break;
    }
    cursor = page.nextCursor;
  }
  if (result.entries.length > maxEntries) result.entries.length = maxEntries;
  return result;
}
