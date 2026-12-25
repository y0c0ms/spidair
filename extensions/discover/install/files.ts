// Shared types and pure helpers for the install flow. No network and no filesystem writes here.
import { createHash } from "node:crypto";

export interface SkillFile {
  // Relative to the skill folder, forward slashes, for example "SKILL.md" or "scripts/run.py".
  path: string;
  text: string;
}

export interface Limits {
  maxFiles: number;
  maxTotalBytes: number;
}

export const LIMITS: Limits = { maxFiles: 40, maxTotalBytes: 500 * 1024 };

const SCRIPT_EXT = /\.(sh|bash|zsh|py|js|mjs|cjs|ts|rb|pl|ps1|bat|cmd)$/i;
const LICENSE_NAME = /^(LICENSE|LICENCE|COPYING)(\.[A-Za-z0-9]+)?$/i;

export function isScriptPath(path: string): boolean {
  return SCRIPT_EXT.test(path);
}

export function isLicenseFile(path: string): boolean {
  return LICENSE_NAME.test(path.split("/").pop() ?? "");
}

// Returns an error message, or undefined when the path is a plain relative path inside one folder.
export function checkRelativePath(path: string): string | undefined {
  if (path.length === 0 || path.length > 255) return "empty or too long path";
  if (path.startsWith("/") || /^[A-Za-z]:/.test(path)) return "absolute path";
  if (path.includes("\\")) return "backslash in path";
  if (/[\u0000-\u001f\u007f]/.test(path)) return "control character in path";
  if (/\p{Cf}/u.test(path)) return "invisible character in path";
  if (path.split("/").some((s) => s === "" || s === "." || s === "..")) return "empty, dot or parent segment";
  return undefined;
}

// Binary files have a NUL byte in the first 8000 bytes or are not valid UTF-8.
// Returns the decoded text, or undefined for binary content.
export function decodeText(bytes: Uint8Array): string | undefined {
  const head = bytes.subarray(0, 8000);
  if (head.includes(0)) return undefined;
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return undefined;
  }
}

export function byteLength(text: string): number {
  return Buffer.byteLength(text, "utf8");
}

// Hash over the sorted files. Paths and lengths are part of the input, so no two sets collide by joining.
export function contentHash(files: readonly SkillFile[]): string {
  const h = createHash("sha256");
  const sorted = [...files].sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0));
  for (const f of sorted) {
    h.update(`${f.path}\n${byteLength(f.text)}\n`);
    h.update(f.text);
    h.update("\n");
  }
  return `sha256:${h.digest("hex")}`;
}

export function totalBytes(files: readonly SkillFile[]): number {
  return files.reduce((sum, f) => sum + byteLength(f.text), 0);
}

export type Frontmatter =
  | { ok: true; fields: Record<string, { value: string; quoted: boolean }>; body: string }
  | { ok: false; error: string };

type Unquoted = { ok: true; value: string; quoted: boolean } | { ok: false };

function unquote(raw: string): Unquoted {
  if (raw.startsWith('"')) {
    try {
      const v: unknown = JSON.parse(raw);
      return typeof v === "string" ? { ok: true, value: v, quoted: true } : { ok: false };
    } catch {
      return { ok: false };
    }
  }
  if (raw.startsWith("'")) {
    if (raw.length >= 2 && raw.endsWith("'")) {
      return { ok: true, value: raw.slice(1, -1).replace(/''/g, "'"), quoted: true };
    }
    return { ok: false };
  }
  return { ok: true, value: raw, quoted: false };
}

// Reads the `---` block of a SKILL.md. Only top-level `key: value` lines are accepted, so block
// scalars and nested maps are rejected. A value that starts with a quote must be a valid quoted string.
export function parseFrontmatter(text: string): Frontmatter {
  const lines = text.replace(/^\uFEFF/, "").split(/\r?\n/);
  if (lines[0] !== "---") return { ok: false, error: "SKILL.md must start with a --- line" };
  const end = lines.indexOf("---", 1);
  if (end < 0) return { ok: false, error: "frontmatter is not closed by a --- line" };
  const fields: Record<string, { value: string; quoted: boolean }> = {};
  for (let i = 1; i < end; i++) {
    const line = lines[i];
    if (line.trim() === "" || line.trimStart().startsWith("#")) continue;
    const m = /^([A-Za-z][A-Za-z0-9_-]*):(?:\s+(.*)|\s*)$/.exec(line);
    if (!m) return { ok: false, error: `frontmatter line ${i + 1} is not a simple key: value pair` };
    const key = m[1];
    if (key in fields) return { ok: false, error: `frontmatter key ${key} appears twice` };
    const v = unquote((m[2] ?? "").trim());
    if (!v.ok) return { ok: false, error: `frontmatter value of ${key} is not a valid quoted string` };
    fields[key] = { value: v.value, quoted: v.quoted };
  }
  return { ok: true, fields, body: lines.slice(end + 1).join("\n") };
}
