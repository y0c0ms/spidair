// Builds the <workspace> block that is appended to the first user message of a session.
// Reads only under the cwd. Caps and rules are exported so the tests can pin them.
import { closeSync, openSync, readdirSync, readFileSync, readSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { basename, join, parse, relative, resolve, sep } from "node:path";
import { isSensitivePath } from "../secret-guard/detect.ts";

export const INTRO = "Files below are already read. Do not read them again unless you change them.";
export const MARKER = "<workspace>";
export const SMALL_MAX_FILES = 12;
export const FILE_MAX_BYTES = 4 * 1024;
export const FILES_TOTAL_BYTES = 12 * 1024;
export const LARGE_TREE_MAX_CHARS = 1536;
export const LARGE_TREE_DEPTH = 2;
export const CONTENT_SCAN_BYTES = 64 * 1024;
export const SECRET_LABEL = "not included (looks like a secret)";
export const NAME_LIST_MAX = 20;

export const IGNORED_DIRS: Record<string, true> = {
  ".git": true,
  node_modules: true,
  ".cache": true,
  ".venv": true,
  __pycache__: true,
  ".pytest_cache": true,
  dist: true,
};

const BINARY_EXT = /\.(png|jpe?g|gif|webp|bmp|ico|pdf|zip|gz|tgz|tar|7z|rar|wasm|so|dylib|dll|exe|bin|o|a|class|jar|mp3|mp4|mov|wav|ogg|woff2?|ttf|otf|sqlite|db)$/i;
const SAMPLE_BYTES = 512;

// Secret-looking paths: secret-guard's rules, plus key files and auth.json that its list lacks.
const EXTRA_SECRET_BASENAMES = [/\.key$/i, /^auth\.json$/i];

// Secret-looking content. Matches are never printed.
export const CONTENT_SECRET_PATTERNS: RegExp[] = [
  /-----BEGIN [A-Z ]*PRIVATE KEY-----/,
  /AKIA[0-9A-Z]{16}/,
  /sk-[A-Za-z0-9_-]{20,}/,
  /ghp_[A-Za-z0-9]{36}/,
  /xox[baprs]-/,
  /(api[_-]?key|secret|token|password)\s*[:=]\s*\S{8,}/i,
];

// Lower rank comes first. Named files are rank 0 and come in prompt order.
export const RANK = {
  named: 0,
  task: 1,
  readme: 2,
  docs: 3,
  instructions: 4,
  source: 5,
  test: 6,
} as const;

export interface FileEntry {
  rel: string;
  abs: string;
  size: number;
}

function isBinary(abs: string): boolean {
  if (BINARY_EXT.test(abs)) return true;
  let fd: number | undefined;
  try {
    fd = openSync(abs, "r");
    const buf = Buffer.alloc(SAMPLE_BYTES);
    const n = readSync(fd, buf, 0, SAMPLE_BYTES, 0);
    return buf.subarray(0, n).includes(0);
  } catch {
    return true;
  } finally {
    if (fd !== undefined) closeSync(fd);
  }
}

function isSecret(abs: string): boolean {
  if (EXTRA_SECRET_BASENAMES.some((r) => r.test(basename(abs)))) return true;
  return isSensitivePath(abs, { cwd: abs, home: homedir(), sensitiveGlobs: [] });
}

// True when the first CONTENT_SCAN_BYTES of the file match a secret-looking pattern.
export function looksLikeSecret(abs: string): boolean {
  let fd: number | undefined;
  try {
    fd = openSync(abs, "r");
    const buf = Buffer.alloc(CONTENT_SCAN_BYTES);
    const n = readSync(fd, buf, 0, CONTENT_SCAN_BYTES, 0);
    const text = buf.subarray(0, n).toString("utf8");
    return CONTENT_SECRET_PATTERNS.some((re) => re.test(text));
  } catch {
    return true;
  } finally {
    if (fd !== undefined) closeSync(fd);
  }
}

// Lists usable files under cwd. Ignored dirs, binaries and secret-looking paths are left out.
// With a limit, the walk stops once that many files are found. The walk also stops after `maxEntries` directory
// entries, so a tree full of folders and ignored files cannot stall the prompt: the input hook runs synchronously.
export const MAX_SCAN_ENTRIES = 20_000;

export function listFiles(cwd: string, limit = Infinity, maxEntries = MAX_SCAN_ENTRIES): FileEntry[] {
  const out: FileEntry[] = [];
  let visited = 0;
  const walk = (dir: string): void => {
    let names: string[];
    try {
      names = readdirSync(dir).sort();
    } catch {
      return;
    }
    for (const name of names) {
      if (out.length >= limit || visited >= maxEntries) return;
      visited += 1;
      const abs = join(dir, name);
      let st;
      try {
        st = statSync(abs);
      } catch {
        continue;
      }
      if (st.isDirectory()) {
        if (IGNORED_DIRS[name] !== true && !name.startsWith(".venv")) walk(abs);
        continue;
      }
      if (!st.isFile() || isSecret(abs) || isBinary(abs)) continue;
      out.push({ rel: relative(cwd, abs).split(sep).join("/"), abs, size: st.size });
    }
  };
  walk(cwd);
  return out;
}

// Path-like tokens in the prompt that name a known file under cwd. No globs, no paths outside cwd.
export function namedFiles(prompt: string, cwd: string, files: FileEntry[]): FileEntry[] {
  const byRel = new Map(files.map((f) => [f.rel, f]));
  const out: FileEntry[] = [];
  const seen = new Set<string>();
  for (const raw of prompt.match(/[A-Za-z0-9_.\-/]+/g) ?? []) {
    const token = raw.replace(/^(\.\/)+/, "").replace(/\.+$/, "");
    if (!token.includes("/") && !/\.[A-Za-z0-9]+$/.test(token)) continue;
    const rel = relative(cwd, resolve(cwd, token)).split(sep).join("/");
    const entry = byRel.get(rel);
    if (!entry || seen.has(rel)) continue;
    seen.add(rel);
    out.push(entry);
  }
  return out;
}

export function rankOf(rel: string): number {
  const lower = rel.toLowerCase();
  const name = basename(lower);
  if (name.startsWith("task")) return RANK.task;
  if (name.startsWith("readme")) return RANK.readme;
  if (lower.startsWith(".docs/")) return RANK.docs;
  if (name.startsWith("instructions")) return RANK.instructions;
  const isTest = /(^|\/)(tests?|__tests__)\//.test(lower) || /\.(test|spec)\.[^/]+$/.test(lower) || /^test[_-]|_test\.[^/]+$/.test(name);
  return isTest ? RANK.test : RANK.source;
}

// The shallow tree for large workspaces: top levels only, capped at LARGE_TREE_MAX_CHARS.
export function shallowTree(files: FileEntry[]): string {
  const lines = new Map<string, string>();
  for (const f of files) {
    const parts = f.rel.split("/");
    if (parts.length <= LARGE_TREE_DEPTH) {
      // No sizes in the large-workspace tree: the model cannot use a byte count, and the Rust engine's port drops
      // them too (operator 2026-12-01). Sizes stay in the SMALL-workspace file list, where the contents are sent.
      lines.set(f.rel, `  ${f.rel}`);
    } else {
      const dir = `${parts.slice(0, LARGE_TREE_DEPTH).join("/")}/`;
      lines.set(dir, `  ${dir}`);
    }
  }
  const all = [...lines.keys()].sort().map((k) => lines.get(k) ?? "");
  const kept: string[] = [];
  let size = 0;
  for (const line of all) {
    if (size + line.length + 1 > LARGE_TREE_MAX_CHARS) break;
    kept.push(line);
    size += line.length + 1;
  }
  // A bare marker: the count is noise for the model, and the Rust port matches this.
  if (kept.length < all.length) kept.push("  ...");
  return kept.join("\n");
}

// A home directory or drive root is not a project: walking it would read the whole disk, so no brief is built there.
export function isBroadWorkspace(cwd: string): boolean {
  const dir = resolve(cwd);
  return dir === resolve(homedir()) || dir === parse(dir).root;
}

// The block without the prompt. Empty when the workspace has no usable files, or is a home directory or drive root.
export function buildBlock(prompt: string, cwd: string): string {
  if (isBroadWorkspace(cwd)) return "";
  const probe = listFiles(cwd, SMALL_MAX_FILES + 1);
  const small = probe.length <= SMALL_MAX_FILES;
  const files = small ? probe : listFiles(cwd);
  if (files.length === 0) return "";

  const named = namedFiles(prompt, cwd, files);
  const namedSet = new Set(named.map((f) => f.rel));
  const rest = files
    .filter((f) => !namedSet.has(f.rel))
    .map((f) => ({ f, rank: rankOf(f.rel) }))
    .sort((a, b) => a.rank - b.rank || a.f.rel.localeCompare(b.f.rel));

  // Large workspaces get the named files and the doc files. Source and tests are listed in the tree only.
  const candidates: FileEntry[] = [...named, ...rest.filter((r) => small || r.rank <= RANK.instructions).map((r) => r.f)];
  const included: string[] = [];
  const notIncluded: string[] = [];
  const secretHits: string[] = [];
  let total = 0;
  for (const f of candidates) {
    if (f.size > FILE_MAX_BYTES || total + f.size > FILES_TOTAL_BYTES) {
      notIncluded.push(f.rel);
      continue;
    }
    if (looksLikeSecret(f.abs)) {
      secretHits.push(f.rel);
      continue;
    }
    total += f.size;
    const body = readFileSync(f.abs, "utf8");
    included.push(`--- ${f.rel}\n${body}${body.endsWith("\n") ? "" : "\n"}`);
  }
  if (!small) {
    for (const r of rest) if (r.rank > RANK.instructions) notIncluded.push(r.f.rel);
  }

  const head = small
    ? `Tree:\n${files.map((f) => `  ${f.rel} (${f.size} B)`).join("\n")}`
    : `Tree (top ${LARGE_TREE_DEPTH} levels):\n${shallowTree(files)}`;
  // "Files below are already read" only when the Files section really is below: a tree of names is not a read, and
  // claiming otherwise makes the model skip reading a file it never saw. Matches the Rust port.
  const parts = included.length > 0 ? [MARKER, INTRO, head] : [MARKER, head];
  if (included.length > 0) parts.push(`Files:\n${included.join("")}`);
  if (notIncluded.length > 0) parts.push(`Not included: ${listNames(notIncluded)}`);
  if (secretHits.length > 0) parts.push(`${SECRET_LABEL.charAt(0).toUpperCase()}${SECRET_LABEL.slice(1)}: ${listNames(secretHits)}`);
  parts.push("</workspace>");
  return parts.join("\n");
}

// At most NAME_LIST_MAX names, then a count of the rest. Keeps the block small for huge workspaces.
export function listNames(names: string[]): string {
  const shown = names.slice(0, NAME_LIST_MAX).join(", ");
  return names.length > NAME_LIST_MAX ? `${shown}, ... ${names.length - NAME_LIST_MAX} more` : shown;
}

// Appends the block to the prompt. A prompt that already holds a block comes back unchanged.
export function addBrief(prompt: string, cwd: string): string {
  if (prompt.includes(MARKER)) return prompt;
  const block = buildBlock(prompt, cwd);
  if (block === "") return prompt;
  return `${prompt}\n\n${block}`;
}
