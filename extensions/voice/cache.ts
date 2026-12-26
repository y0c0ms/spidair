// Cache of generated wavs under the agent dir. Keyed by text, voice and final parameters. A hit refreshes the file's
// mtime. After every put, the oldest files go until the byte and file-count caps hold again. Sync fs calls: files are small.
import { createHash } from "node:crypto";
import { mkdirSync, readdirSync, renameSync, statSync, unlinkSync, utimesSync, existsSync } from "node:fs";
import { join } from "node:path";
import type { Params } from "./table.ts";

export const CACHE_VERSION = 3; // 3: the end rise was removed, so the rendered audio changed again

export interface CacheLimits {
  maxBytes: number;
  maxFiles: number;
}

export function cacheKey(text: string, voice: string, params: Params): string {
  const sorted = Object.entries(params).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  const blob = JSON.stringify({ v: CACHE_VERSION, text, voice, params: sorted });
  return createHash("sha256").update(blob, "utf8").digest("hex").slice(0, 32);
}

export class WavCache {
  readonly dir: string;
  private readonly limits: CacheLimits;

  constructor(dir: string, limits: CacheLimits) {
    this.dir = dir;
    this.limits = limits;
    mkdirSync(dir, { recursive: true });
  }

  pathFor(key: string): string {
    return join(this.dir, `${key}.wav`);
  }

  // The path of a cached wav, or null. Touches the file so it counts as recently used.
  get(key: string): string | null {
    const path = this.pathFor(key);
    if (!existsSync(path)) return null;
    const now = new Date();
    utimesSync(path, now, now);
    return path;
  }

  // Moves a finished wav into the cache under key and evicts old entries. Returns the cached path.
  put(key: string, source: string): string {
    const path = this.pathFor(key);
    renameSync(source, path);
    this.evict(path);
    return path;
  }

  // Removes the least recently used wavs until both caps hold. The file just stored is never removed.
  evict(keep: string): string[] {
    const entries = readdirSync(this.dir)
      .filter((name) => name.endsWith(".wav") && !name.startsWith("."))
      .map((name) => {
        const path = join(this.dir, name);
        const stat = statSync(path);
        return { path, size: stat.size, mtime: stat.mtimeMs };
      })
      .sort((a, b) => a.mtime - b.mtime);
    let bytes = entries.reduce((sum, e) => sum + e.size, 0);
    let count = entries.length;
    const removed: string[] = [];
    for (const entry of entries) {
      if (bytes <= this.limits.maxBytes && count <= this.limits.maxFiles) break;
      if (entry.path === keep) continue;
      unlinkSync(entry.path);
      bytes -= entry.size;
      count -= 1;
      removed.push(entry.path);
    }
    return removed;
  }
}
