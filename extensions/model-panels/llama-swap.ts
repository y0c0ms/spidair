// llama-swap on this machine: read-only detection, a connection test, the user's confirmation, and the saved URL.
// Nothing is used before the user picks it. The saved URL goes to the spidair config (SPIDAIR_CONFIG or
// ~/.config/spidair/config.json, namespace "llama-swap"), never to the repo. A key is never needed: llama-swap
// is local and Pi gets apiKey "none", as the launcher does for the bundled catalog.
import { readFileSync, readdirSync, renameSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { configPath } from "../_shared/config.ts";

export const NAMESPACE = "llama-swap";
// Probed on every detection. The profile URL from config/model-profiles.json is probed too.
export const DEFAULT_PROBES: readonly string[] = ["http://127.0.0.1:11435", "http://localhost:8080"];
const PROBE_TIMEOUT_MS = 1500;

export interface SavedLlamaSwap {
  // Server root without /v1, for example http://127.0.0.1:8080.
  baseUrl: string;
  models: string[];
}

// Server root from a typed value: adds http:// when missing, drops a trailing "/" and "/v1".
export function normalizeRoot(input: string): string | undefined {
  const trimmed = input.trim();
  if (trimmed === "") return undefined;
  const withScheme = /^https?:\/\//.test(trimmed) ? trimmed : `http://${trimmed}`;
  let url: URL;
  try {
    url = new URL(withScheme);
  } catch {
    return undefined;
  }
  const path = url.pathname.replace(/\/+$/, "").replace(/\/v1$/, "");
  return `${url.protocol}//${url.host}${path}`;
}

// Server root from a llama-swap listen value: ":8080" and "0.0.0.0:8080" mean this machine.
export function rootFromListen(value: string): string | undefined {
  const v = value.trim().replace(/^["']|["']$/g, "");
  if (v === "") return undefined;
  if (v.startsWith(":")) return `http://127.0.0.1${v}`;
  if (v.startsWith("0.0.0.0:")) return `http://127.0.0.1:${v.slice("0.0.0.0:".length)}`;
  return normalizeRoot(v);
}

// The -listen value from a llama-swap command line, as `-listen :8080`, `--listen=:8080` or `-listen=:8080`.
export function listenFromArgv(argv: readonly string[]): string | undefined {
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const match = /^--?listen(?:=(.*))?$/.exec(arg);
    if (!match) continue;
    if (match[1] !== undefined) return match[1];
    return argv[i + 1];
  }
  return undefined;
}

// The listen value in a llama-swap config.yaml (top-level "listen:" key).
export function listenFromYaml(text: string): string | undefined {
  const match = /^listen:\s*(\S.*?)\s*(?:#.*)?$/m.exec(text);
  return match?.[1];
}

export interface LocalScan {
  // Root URLs, each with where it was seen, for the confirmation dialog.
  candidates: { root: string; source: string }[];
}

export interface LocalScanDeps {
  // Command lines of running processes (argv arrays). Read-only.
  processArgvs(): string[][];
  // Text of a file, or undefined when it is missing or unreadable. Read-only.
  readText(path: string): string | undefined;
  home: string;
}

// Read-only look for a running llama-swap and its config file in the usual places.
export function scanLocal(deps: LocalScanDeps): LocalScan {
  const candidates: { root: string; source: string }[] = [];
  for (const argv of deps.processArgvs()) {
    const exeName = (argv[0] ?? "").split("/").pop() ?? "";
    if (!exeName.startsWith("llama-swap")) continue;
    const listen = listenFromArgv(argv.slice(1));
    const root = listen === undefined ? undefined : rootFromListen(listen);
    if (root) candidates.push({ root, source: "running process" });
  }
  for (const path of [join(deps.home, ".config", "llama-swap", "config.yaml"), "/etc/llama-swap/config.yaml"]) {
    const text = deps.readText(path);
    const listen = text === undefined ? undefined : listenFromYaml(text);
    const root = listen === undefined ? undefined : rootFromListen(listen);
    if (root) candidates.push({ root, source: path });
  }
  return { candidates };
}

// Real readers for scanLocal. Errors count as "not found".
export function realScanDeps(home = homedir()): LocalScanDeps {
  return {
    home,
    readText(path) {
      try {
        return readFileSync(path, "utf8");
      } catch {
        return undefined;
      }
    },
    processArgvs() {
      const out: string[][] = [];
      let pids: string[] = [];
      try {
        pids = readdirSync("/proc").filter((p) => /^\d+$/.test(p));
      } catch {
        return out;
      }
      for (const pid of pids) {
        try {
          const raw = readFileSync(`/proc/${pid}/cmdline`, "utf8");
          const argv = raw.split("\0").filter((a) => a !== "");
          if (argv.length > 0) out.push(argv);
        } catch {
          // The process exited or is not ours to read.
        }
      }
      return out;
    },
  };
}

export type Fetcher = (url: string, init: { signal: AbortSignal }) => Promise<Response>;

// One GET, JSON body, short timeout. Throws on HTTP errors and on bad JSON.
async function getJson(fetcher: Fetcher, url: string, timeoutMs: number): Promise<unknown> {
  const res = await fetcher(url, { signal: AbortSignal.timeout(timeoutMs) });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return res.json();
}

// The model ids of GET /v1/models: { data: [{ id }] }.
export function modelIds(body: unknown): string[] {
  if (typeof body !== "object" || body === null || !("data" in body) || !Array.isArray(body.data)) {
    throw new Error("not an OpenAI model list");
  }
  const ids: string[] = [];
  for (const item of body.data) {
    if (typeof item === "object" && item !== null && "id" in item && typeof item.id === "string") ids.push(item.id);
  }
  return ids;
}

// Model names of GET /running, best effort: an array of objects with a "model" string.
export function runningIds(body: unknown): string[] {
  if (!Array.isArray(body)) return [];
  const names: string[] = [];
  for (const item of body) {
    if (typeof item === "object" && item !== null && "model" in item && typeof item.model === "string") names.push(item.model);
  }
  return names;
}

export interface Found {
  root: string;
  models: string[];
  running: string[];
}

// Probes one root: GET /v1/models must answer. /running is optional.
export async function probeRoot(root: string, fetcher: Fetcher, timeoutMs = PROBE_TIMEOUT_MS): Promise<Found | undefined> {
  let models: string[];
  try {
    models = modelIds(await getJson(fetcher, `${root}/v1/models`, timeoutMs));
  } catch {
    return undefined;
  }
  const running = await getJson(fetcher, `${root}/running`, timeoutMs).then(runningIds, () => []);
  return { root, models, running };
}

// Probes every distinct root in parallel. Returns the ones that answered, in candidate order.
export async function detect(roots: readonly string[], fetcher: Fetcher, timeoutMs = PROBE_TIMEOUT_MS): Promise<Found[]> {
  const distinct = [...new Set(roots.map((r) => normalizeRoot(r)).filter((r): r is string => r !== undefined))];
  const results = await Promise.all(distinct.map((root) => probeRoot(root, fetcher, timeoutMs)));
  return results.filter((f): f is Found => f !== undefined);
}

export type ConnectionResult = { ok: true; models: string[] } | { ok: false; error: string };

// The connection test: one GET /v1/models.
export async function connectionTest(root: string, fetcher: Fetcher, timeoutMs = 5000): Promise<ConnectionResult> {
  try {
    return { ok: true, models: modelIds(await getJson(fetcher, `${root}/v1/models`, timeoutMs)) };
  } catch (err) {
    return { ok: false, error: err instanceof Error ? err.message : String(err) };
  }
}

// The spidair config file. A missing file is empty. An unreadable or invalid file throws, so it is never overwritten.
function readConfig(path: string): Record<string, unknown> {
  let text: string;
  try {
    text = readFileSync(path, "utf8");
  } catch {
    return {};
  }
  const parsed: unknown = JSON.parse(text);
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) throw new Error("spidair config is not an object");
  return Object.fromEntries(Object.entries(parsed));
}

// The saved llama-swap entry, or undefined. Throws on a broken config file (the caller decides what to do).
export function loadSavedLlamaSwap(path = configPath()): SavedLlamaSwap | undefined {
  const mine = readConfig(path)[NAMESPACE];
  if (typeof mine !== "object" || mine === null) return undefined;
  const baseUrl = "baseUrl" in mine && typeof mine.baseUrl === "string" ? mine.baseUrl : undefined;
  if (baseUrl === undefined) return undefined;
  const models = "models" in mine && Array.isArray(mine.models) ? mine.models.filter((m): m is string => typeof m === "string") : [];
  return { baseUrl, models };
}

// Writes only the llama-swap namespace: other namespaces stay as they were. Atomic: temp file, then rename.
export function saveLlamaSwap(value: SavedLlamaSwap, path = configPath()): void {
  const config = readConfig(path);
  config[NAMESPACE] = { baseUrl: value.baseUrl, models: value.models };
  const tmp = `${path}.${process.pid}.tmp`;
  writeFileSync(tmp, `${JSON.stringify(config, null, 2)}\n`, { mode: 0o600 });
  renameSync(tmp, path);
}

export interface SetupUi {
  select(title: string, options: string[]): Promise<string | undefined>;
  input(title: string, placeholder?: string): Promise<string | undefined>;
  notify(message: string, type: "info" | "error"): void;
}

export interface SetupDeps {
  // Roots to probe: the saved one, the profile one and the local scan. Probed with DEFAULT_PROBES too.
  candidates: readonly string[];
  // Fixed ports probed as well. Defaults to DEFAULT_PROBES. Tests pass [] so the machine's own servers do not count.
  probes?: readonly string[];
  fetcher: Fetcher;
  save(value: SavedLlamaSwap): void;
  register(value: SavedLlamaSwap): void;
  timeoutMs?: number;
}

const TYPE_ANOTHER = "Type another URL";
const CANCEL = "Cancel";
const MAX_ATTEMPTS = 3;

// Asks for a URL until it parses, or the user leaves it empty (undefined).
async function askRoot(ui: SetupUi, intro?: string): Promise<string | undefined> {
  const title = intro === undefined ? "llama-swap URL" : `${intro} Enter the llama-swap URL`;
  const typed = await ui.input(title, "http://127.0.0.1:8080");
  if (typed === undefined || typed.trim() === "") return undefined;
  const root = normalizeRoot(typed);
  if (root === undefined) ui.notify(`Not a valid URL: ${typed.trim()}`, "error");
  return root;
}

// The whole setup: detection, the user's choice, a connection test, then save and register.
// Returns the saved entry, or undefined when the user cancels or the test never passes.
export async function runSetup(ui: SetupUi, deps: SetupDeps): Promise<SavedLlamaSwap | undefined> {
  const timeoutMs = deps.timeoutMs ?? PROBE_TIMEOUT_MS;
  const found = await detect([...deps.candidates, ...(deps.probes ?? DEFAULT_PROBES)], deps.fetcher, timeoutMs);
  let root: string | undefined;
  if (found.length > 0) {
    const details = found.map((f) => `${f.root}  models: ${f.models.join(", ") || "none listed"}`).join("\n");
    const options = [...found.map((f) => `Use ${f.root}`), TYPE_ANOTHER, CANCEL];
    const choice = await ui.select(`Found llama-swap on this machine:\n${details}\nUse one of these?`, options);
    if (choice === undefined || choice === CANCEL) return undefined;
    root = choice === TYPE_ANOTHER ? await askRoot(ui, "This is not the one.") : found[options.indexOf(choice)]?.root;
  } else {
    root = await askRoot(ui, "No llama-swap found on this machine.");
  }
  for (let attempt = 1; attempt <= MAX_ATTEMPTS; attempt++) {
    if (root === undefined) return undefined;
    const result = await connectionTest(root, deps.fetcher, timeoutMs);
    if (result.ok) {
      const saved: SavedLlamaSwap = { baseUrl: root, models: result.models };
      deps.save(saved);
      deps.register(saved);
      ui.notify(`llama-swap at ${root}: connected, ${result.models.length} models. Saved to the spidair config.`, "info");
      return saved;
    }
    ui.notify(`Connection test failed for ${root}: ${result.error}`, "error");
    if (attempt === MAX_ATTEMPTS) break;
    const next = await ui.select("The connection test failed. What now?", [TYPE_ANOTHER, CANCEL]);
    if (next !== TYPE_ANOTHER) return undefined;
    root = await askRoot(ui, "Try a different URL.");
  }
  return undefined;
}
