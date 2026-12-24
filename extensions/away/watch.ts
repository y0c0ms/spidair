// The progress watchdog's reads of the disk and git: a repo's branch heads, the newest files under a directory, and the
// tail of a file. Each read is bounded (walk depth and entry count, git timeout) because it runs in the agent's process.
// The interface is what index.ts takes, so tests supply their own.
import { execFileSync } from "node:child_process";
import { closeSync, fstatSync, openSync, readdirSync, readSync, statSync } from "node:fs";
import { join } from "node:path";

export interface WatchFile {
  path: string;
  name: string;
  mtime: number;
}

export interface WatchIO {
  /** The sorted object ids of a repo's branch heads, or undefined when the path is not a readable repo. */
  gitHeads(repo: string): string | undefined;
  /** The files under a directory (up to WALK_MAX_DEPTH levels), filtered by name when keep is given. */
  files(root: string, keep?: (name: string) => boolean): WatchFile[];
  /** The last `bytes` of a file as text, or "" when it cannot be read. */
  tail(path: string, bytes: number): string;
}

export const WALK_MAX_DEPTH = 4;
export const WALK_MAX_ENTRIES = 5000;
const GIT_TIMEOUT_MS = 10_000;

export function realWatchIO(): WatchIO {
  return {
    gitHeads(repo) {
      try {
        const out = execFileSync("git", ["-C", repo, "for-each-ref", "--format=%(objectname)", "refs/heads"], {
          encoding: "utf8",
          timeout: GIT_TIMEOUT_MS,
          stdio: ["ignore", "pipe", "ignore"],
        });
        return out.split("\n").filter(Boolean).sort().join(",");
      } catch {
        return undefined;
      }
    },
    files(root, keep) {
      const out: WatchFile[] = [];
      let visited = 0;
      const walk = (dir: string, depth: number): void => {
        if (depth > WALK_MAX_DEPTH) return;
        let entries;
        try {
          entries = readdirSync(dir, { withFileTypes: true });
        } catch {
          return;
        }
        for (const e of entries) {
          if (++visited > WALK_MAX_ENTRIES) return;
          const path = join(dir, e.name);
          if (e.isDirectory()) walk(path, depth + 1);
          else if (e.isFile() && (!keep || keep(e.name))) {
            try {
              out.push({ path, name: e.name, mtime: statSync(path).mtimeMs });
            } catch {
              // A file that vanished during the walk is no signal.
            }
          }
        }
      };
      walk(root, 0);
      return out;
    },
    tail(path, bytes) {
      try {
        const fd = openSync(path, "r");
        try {
          const size = fstatSync(fd).size;
          const start = Math.max(0, size - bytes);
          const buf = Buffer.alloc(size - start);
          readSync(fd, buf, 0, buf.length, start);
          const text = buf.toString("utf8");
          // Read from the middle of a file, the first line is cut: drop it.
          return start > 0 ? text.slice(text.indexOf("\n") + 1) : text;
        } finally {
          closeSync(fd);
        }
      } catch {
        return "";
      }
    },
  };
}
