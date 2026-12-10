// secret-guard registry: the known secret values, held in memory only. Values are never logged or printed.
// Sources, in priority order when one value appears twice: environment variables, dotenv-style and JSON files,
// bare-secret files, then the secrets chain in lib/secrets/ (for the names in secrets.names).
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { basename, dirname, isAbsolute, join, resolve } from "node:path";
import { globToRegExp, MIN_VALUE_LENGTH, redactPatterns, SECRET_NAME_RE } from "./detect.ts";

export const BARE_FILE_MAX = 4096;
export const DOTENV_FILE_MAX = 1024 * 1024;
// Files and environment are cheap and re-read at this interval. The chain is slower and refreshed less often.
export const LOCAL_REFRESH_MS = 30_000;
export const CHAIN_REFRESH_MS = 300_000;

export interface SecretEntry {
  name: string;
  value: string;
}

export interface RegistrySources {
  files: string[];
  bareFiles: string[];
  extraNames: string[];
}

export interface RegistryDeps {
  env: Record<string, string | undefined>;
  home: string;
  now: () => number;
  readChain: () => Promise<SecretEntry[]>;
}

const ENV_NAME_RE = /^[A-Za-z_][A-Za-z0-9_]*$/;
// Pi's auth.json and models.json allow env-var name indirections (ALL_CAPS_WITH_UNDERSCORES) and
// "!command" secret resolvers; those references are not secret values themselves.
const ENV_REF_RE = /^[A-Z][A-Z0-9_]*_(?:KEY|TOKEN|SECRET)$/;
const LINE_RE = /^\s*(?:export\s+)?([^=#;\s][^=]*?)\s*=\s*(.*?)\s*$/;

// ~ and relative paths become absolute. Relative paths are relative to cwd.
export function expandPath(p: string, home: string, cwd: string): string {
  const e = p === "~" ? home : /^~[\\/]/.test(p) ? join(home, p.slice(2)) : p;
  return isAbsolute(e) ? resolve(e) : resolve(cwd, e);
}

// Existing files that match an absolute path. Wildcards are allowed in the last segment only.
export function expandGlob(abs: string): string[] {
  const dir = dirname(abs);
  const base = basename(abs);
  if (/[*?]/.test(dir)) return [];
  if (!/[*?]/.test(base)) return existsSync(abs) ? [abs] : [];
  let names: string[];
  try {
    names = readdirSync(dir);
  } catch {
    return [];
  }
  const re = globToRegExp(base);
  return names
    .filter((n) => re.test(n))
    .sort()
    .map((n) => join(dir, n));
}

// KEY=value lines, with optional export and matching quotes. Keys may contain ":" and "/" (.npmrc).
export function parseLines(text: string): [string, string][] {
  const out: [string, string][] = [];
  for (const line of text.split(/\r?\n/)) {
    const m = LINE_RE.exec(line);
    if (!m) continue;
    let value = m[2];
    if (value.length >= 2 && /^(["']).*\1$/.test(value)) value = value.slice(1, -1);
    out.push([m[1], value]);
  }
  return out;
}

// A string leaf counts as a secret when any key on its path is secret-named or listed in extraNames.
// Env-var name indirections (ALL_CAPS_WITH_UNDERSCORES) and "!command" resolvers are skipped.
function jsonEntries(file: string, value: unknown, extra: ReadonlySet<string>, path: string[], out: SecretEntry[]): void {
  if (typeof value === "string") {
    if (ENV_REF_RE.test(value) || value.startsWith("!")) return;
    if (value.length >= MIN_VALUE_LENGTH && path.some((k) => SECRET_NAME_RE.test(k) || extra.has(k))) {
      out.push({ name: `${basename(file)}:${path.join(".")}`, value });
    }
    return;
  }
  if (Array.isArray(value)) {
    value.forEach((v, i) => jsonEntries(file, v, extra, [...path, String(i)], out));
  } else if (value && typeof value === "object") {
    for (const [k, v] of Object.entries(value)) jsonEntries(file, v, extra, [...path, k], out);
  }
}

// One dotenv-style or JSON file. Dotenv: only lines whose key is secret-named (or in extraNames).
export function fileEntries(file: string, extra: ReadonlySet<string>): SecretEntry[] {
  let st;
  try {
    st = statSync(file);
  } catch {
    return [];
  }
  if (!st.isFile() || st.size > DOTENV_FILE_MAX) return [];
  let text: string;
  try {
    text = readFileSync(file, "utf8");
  } catch {
    return [];
  }
  const out: SecretEntry[] = [];
  if (text.trimStart().startsWith("{")) {
    try {
      jsonEntries(file, JSON.parse(text), extra, [], out);
      return out;
    } catch {
      // Not JSON after all. Read it as lines.
    }
  }
  for (const [key, value] of parseLines(text)) {
    if ((SECRET_NAME_RE.test(key) || extra.has(key)) && value.length >= MIN_VALUE_LENGTH) out.push({ name: key, value });
  }
  return out;
}

// Whole-file secrets. Files over BARE_FILE_MAX bytes are ignored.
export function bareEntries(patterns: string[], home: string, cwd: string): SecretEntry[] {
  const out: SecretEntry[] = [];
  for (const pattern of patterns) {
    for (const file of expandGlob(expandPath(pattern, home, cwd))) {
      let st;
      try {
        st = statSync(file);
      } catch {
        continue;
      }
      if (!st.isFile() || st.size > BARE_FILE_MAX) continue;
      const value = readFileSync(file, "utf8").trim();
      if (value.length >= MIN_VALUE_LENGTH) out.push({ name: basename(file), value });
    }
  }
  return out;
}

export function envEntries(env: Record<string, string | undefined>, extra: ReadonlySet<string>): SecretEntry[] {
  const out: SecretEntry[] = [];
  for (const [name, value] of Object.entries(env)) {
    if (value === undefined || value.length < MIN_VALUE_LENGTH) continue;
    if (SECRET_NAME_RE.test(name) || extra.has(name)) out.push({ name, value });
  }
  return out;
}

// Keeps the first name for each value.
export function dedupe(entries: SecretEntry[]): SecretEntry[] {
  const seen = new Map<string, SecretEntry>();
  for (const e of entries) if (!seen.has(e.value)) seen.set(e.value, e);
  return [...seen.values()];
}

function escapeRe(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

// Matches every known value in one pass: a single alternation, longest values first, so a value that contains
// another one wins. Redaction never runs one pass per value.
export class KnownScanner {
  readonly #names: Map<string, string>;
  readonly #test: RegExp | null;
  readonly #global: RegExp | null;

  constructor(entries: readonly SecretEntry[]) {
    const byValue = new Map<string, string>();
    for (const e of entries) if (!byValue.has(e.value)) byValue.set(e.value, e.name);
    const values = [...byValue.keys()].sort((a, b) => b.length - a.length);
    const source = values.map(escapeRe).join("|");
    this.#names = byValue;
    this.#test = source ? new RegExp(source) : null;
    this.#global = source ? new RegExp(source, "g") : null;
  }

  // Name of the first known value found in text, or undefined.
  find(text: string): string | undefined {
    if (!this.#test) return undefined;
    const m = this.#test.exec(text);
    return m ? this.#names.get(m[0]) : undefined;
  }

  // Replaces each known value with [REDACTED:<name>]. onHit receives the name only.
  redact(text: string, onHit: (name: string) => void): string {
    if (!this.#global) return text;
    return text.replace(this.#global, (m) => {
      const name = this.#names.get(m) ?? "secret";
      onHit(name);
      return `[REDACTED:${name}]`;
    });
  }
}

// Known values first, then token shapes. hits counts redactions per name (names only).
export function redactText(text: string, known: KnownScanner, hits: Map<string, number>): string {
  const bump = (name: string) => hits.set(name, (hits.get(name) ?? 0) + 1);
  return redactPatterns(known.redact(text, bump), bump);
}

// Applies scrub to every string leaf. Objects and arrays on a changed path are copied, so the input is never
// mutated. A subtree with no change is returned as the same object.
export function scrubDeep<T>(value: T, scrub: (s: string) => string, depth = 0): T {
  if (depth > 200) return value;
  if (typeof value === "string") return scrub(value) as T;
  if (Array.isArray(value)) {
    let changed = false;
    const out = value.map((v) => {
      const n = scrubDeep(v, scrub, depth + 1);
      if (n !== v) changed = true;
      return n;
    });
    return changed ? (out as T) : value;
  }
  if (value && typeof value === "object") {
    let changed = false;
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(value)) {
      const n = scrubDeep(v, scrub, depth + 1);
      if (n !== v) changed = true;
      out[k] = n;
    }
    return changed ? (out as T) : value;
  }
  return value;
}

// Absolute glob regexps for the configured files and bareFiles. Used to recognise secret paths in calls.
export function sensitivePatterns(sources: RegistrySources, home: string, cwd: string): RegExp[] {
  return [...sources.files, ...sources.bareFiles].map((p) => globToRegExp(expandPath(p, home, cwd)));
}

// Holds the values. Refresh is lazy: ensureFresh is called before a check. It is async only on the first chain load.
export class SecretRegistry {
  readonly #deps: RegistryDeps;
  #sources: RegistrySources = { files: [], bareFiles: [], extraNames: [] };
  #local: SecretEntry[] = [];
  #chain: SecretEntry[] = [];
  #scanner = new KnownScanner([]);
  #names: string[] = [];
  #variables = new Set<string>();
  #localStamp = Number.NEGATIVE_INFINITY;
  #localCwd = "";
  #chainStamp = Number.NEGATIVE_INFINITY;
  #chainLoaded = false;
  #chainPending: Promise<void> | undefined;

  constructor(deps: RegistryDeps) {
    this.#deps = deps;
  }

  configure(sources: RegistrySources): void {
    this.#sources = sources;
    this.#localStamp = Number.NEGATIVE_INFINITY;
    this.#chainStamp = Number.NEGATIVE_INFINITY;
    this.#chainLoaded = false;
    this.#chainPending = undefined;
  }

  get extraNames(): ReadonlySet<string> {
    return new Set(this.#sources.extraNames);
  }

  // Refreshes the local sources when stale. Waits for the chain only the first time. Later chain refreshes run in the background.
  async ensureFresh(cwd: string): Promise<void> {
    const now = this.#deps.now();
    if (cwd !== this.#localCwd || now - this.#localStamp >= LOCAL_REFRESH_MS) {
      this.#localCwd = cwd;
      this.#localStamp = now;
      this.#local = this.#readLocal(cwd);
      this.#rebuild();
    }
    if (!this.#chainLoaded) {
      await this.#loadChain();
    } else if (now - this.#chainStamp >= CHAIN_REFRESH_MS && !this.#chainPending) {
      void this.#loadChain();
    }
  }

  #readLocal(cwd: string): SecretEntry[] {
    const { env, home } = this.#deps;
    const extra = this.extraNames;
    const out = envEntries(env, extra);
    for (const pattern of this.#sources.files) {
      for (const file of expandGlob(expandPath(pattern, home, cwd))) out.push(...fileEntries(file, extra));
    }
    out.push(...bareEntries(this.#sources.bareFiles, home, cwd));
    return out;
  }

  #loadChain(): Promise<void> {
    if (!this.#chainPending) {
      this.#chainPending = this.#deps
        .readChain()
        .catch(() => [])
        .then((values) => {
          this.#chain = values.filter((v) => v.value.length >= MIN_VALUE_LENGTH);
          this.#chainLoaded = true;
          this.#chainStamp = this.#deps.now();
          this.#chainPending = undefined;
          this.#rebuild();
        });
    }
    return this.#chainPending;
  }

  #rebuild(): void {
    const entries = dedupe([...this.#local, ...this.#chain]);
    this.#scanner = new KnownScanner(entries);
    const names = new Set(entries.map((e) => e.name));
    this.#names = [...names].sort();
    this.#variables = new Set([...names].filter((n) => ENV_NAME_RE.test(n)));
  }

  scanner(): KnownScanner {
    return this.#scanner;
  }

  // Secret names only. Never values.
  names(): string[] {
    return this.#names;
  }

  variableNames(): ReadonlySet<string> {
    return this.#variables;
  }

  // Drops every value from memory. Called on session shutdown.
  clear(): void {
    this.#local = [];
    this.#chain = [];
    this.#rebuild();
    this.#localStamp = Number.NEGATIVE_INFINITY;
    this.#chainStamp = Number.NEGATIVE_INFINITY;
    this.#chainLoaded = false;
  }
}
