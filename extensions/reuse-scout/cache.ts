// The 24 h reply cache of reuse_scout: one JSON file per key under <agentDir>/reuse-scout/cache. Reads treat a missing,
// corrupt or expired file as a miss; writes go to a temp file and are renamed in place. Errors are swallowed.
import { createHash, randomBytes } from "node:crypto";
import { mkdir, readFile, rename, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import type { Clock, PartSpec } from "../types.ts";

export const CACHE_TTL_MS = 24 * 60 * 60 * 1000;

export interface CacheDeps {
  agentDir: string;
  now?: Clock;
}

interface Entry {
  savedAt: number;
  value: unknown;
}

/** sha256 hex of the fixed request shape (version 1). The license allow-list is sorted, so its order does not matter. */
export function cacheKey(input: { stack: string; part: PartSpec; allow: readonly string[] }): string {
  const shape = {
    version: 1,
    stack: input.stack,
    part: { name: input.part.name, role: input.part.role },
    allow: [...input.allow].sort(),
  };
  return createHash("sha256").update(JSON.stringify(shape)).digest("hex");
}

function cacheDir(agentDir: string): string {
  return join(agentDir, "reuse-scout", "cache");
}

/** Keys are hex digests from cacheKey; anything else is refused, so a key can never name a path outside the cache. */
function fileFor(agentDir: string, key: string): string | undefined {
  return /^[A-Za-z0-9_-]{1,128}$/.test(key) ? join(cacheDir(agentDir), `${key}.json`) : undefined;
}

function isEntry(v: unknown): v is Entry {
  return typeof v === "object" && v !== null && typeof (v as Entry).savedAt === "number" && Number.isFinite((v as Entry).savedAt) && "value" in v;
}

/** The cached value, or undefined when missing, corrupt, expired (older than 24 h) or on any error. */
export async function cacheGet<T>(key: string, deps: CacheDeps): Promise<T | undefined> {
  const file = fileFor(deps.agentDir, key);
  if (!file) return undefined;
  let raw: string;
  try {
    raw = await readFile(file, "utf8");
  } catch {
    return undefined;
  }
  let entry: unknown;
  try {
    entry = JSON.parse(raw);
  } catch {
    entry = undefined;
  }
  const now = (deps.now ?? Date.now)();
  if (!isEntry(entry)) {
    await rm(file, { force: true }).catch(() => {});
    return undefined;
  }
  const age = now - entry.savedAt;
  if (age < 0 || age > CACHE_TTL_MS) {
    await rm(file, { force: true }).catch(() => {});
    return undefined;
  }
  return entry.value as T;
}

/** Stores the value with the current time. Directory mode 0700, file mode 0600; written to a temp file, then renamed. */
export async function cachePut<T>(key: string, value: T, deps: CacheDeps): Promise<void> {
  const file = fileFor(deps.agentDir, key);
  if (!file) return;
  const dir = cacheDir(deps.agentDir);
  const tmp = join(dir, `.${key}.${process.pid}.${randomBytes(6).toString("hex")}.tmp`);
  try {
    const body = JSON.stringify({ savedAt: (deps.now ?? Date.now)(), value } satisfies { savedAt: number; value: T });
    await mkdir(dir, { recursive: true, mode: 0o700 });
    await writeFile(tmp, body, { mode: 0o600 });
    await rename(tmp, file);
  } catch {
    await rm(tmp, { force: true }).catch(() => {});
  }
}
