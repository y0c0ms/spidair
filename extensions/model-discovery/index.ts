// Model discovery: every catalog provider marked "discovery": true lists its models from its own /models endpoint.
// Nothing is listed by hand; the gateway decides what the key may use. The catalog gives the endpoint; lib/discovery
// maps the answer. The key is the one /login stores in auth.json.
//  - At load, cached models (<agentDir>/cache/discovery-<provider>.json) register immediately and a background fetch
//    refreshes them without blocking startup. Only a cold start with no cache awaits the network fetch once.
//  - refreshModels is Pi's hook for the registry refresh, which ctrl+r in /model runs. Pi passes the credential it resolved.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { fetchModels } from "../../lib/discovery/openai-models.mjs";
const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const LOAD_TIMEOUT_MS = 5_000;

interface DiscoveryProvider {
  name: string;
  baseUrl: string;
  // "combos": only the gateway's combos (bare ids like opus-latest), as omp's combo-scoped key sees them; individual
  // models are provider/model ids. `keep` lists individual models to keep anyway (e.g. direct Haiku for images).
  scope?: "combos" | "all";
  keep?: string[];
  // Per-model fields the gateway's /models cannot tell (reasoning, image input, output limit), as omp's modelOverrides.
  overrides?: Record<string, Partial<DiscoveredModel>>;
}

export function scoped(provider: DiscoveryProvider, models: DiscoveredModel[]): DiscoveredModel[] {
  const keep = new Set(provider.keep ?? []);
  const kept = provider.scope === "combos" ? models.filter((m) => !m.id.includes("/") || keep.has(m.id)) : models;
  const o = provider.overrides ?? {};
  return kept.map((m) => (o[m.id] ? { ...m, ...o[m.id] } : m));
}

// What lib/discovery maps a /models entry to: the fields Pi's provider model config takes.
interface DiscoveredModel {
  id: string;
  name: string;
  reasoning: boolean;
  input: ("text" | "image")[];
  contextWindow: number;
  maxTokens: number;
  cost: { input: number; output: number; cacheRead: number; cacheWrite: number };
}

// The catalog's providers that ask for discovery. A catalog that cannot be read registers nothing.
export function discoveryProviders(catalogFile = join(ROOT, "config", "model-profiles.json")): DiscoveryProvider[] {
  const parsed: unknown = JSON.parse(readFileSync(catalogFile, "utf8"));
  if (typeof parsed !== "object" || parsed === null || !("providers" in parsed)) return [];
  const providers = parsed.providers;
  if (typeof providers !== "object" || providers === null) return [];
  const out: DiscoveryProvider[] = [];
  for (const [name, entry] of Object.entries(providers)) {
    if (typeof entry !== "object" || entry === null) continue;
    const e = entry as Record<string, unknown>;
    if (e.discovery !== true || typeof e.baseUrl !== "string") continue;
    out.push({
      name,
      baseUrl: e.baseUrl,
      scope: e.discoveryScope === "combos" ? "combos" : "all",
      keep: Array.isArray(e.discoveryKeep) ? e.discoveryKeep.filter((x): x is string => typeof x === "string") : [],
      overrides: typeof e.discoveryOverrides === "object" && e.discoveryOverrides !== null ? (e.discoveryOverrides as Record<string, Partial<DiscoveredModel>>) : {},
    });
  }
  return out;
}

// The api key a provider has in auth.json (the file /login writes). Undefined when there is none.
export function storedApiKey(agentDir: string | undefined, provider: string): string | undefined {
  if (agentDir === undefined) return undefined;
  const file = join(agentDir, "auth.json");
  if (!existsSync(file)) return undefined;
  const parsed: unknown = JSON.parse(readFileSync(file, "utf8"));
  if (typeof parsed !== "object" || parsed === null) return undefined;
  const entry = (parsed as Record<string, unknown>)[provider];
  if (typeof entry !== "object" || entry === null) return undefined;
  const cred = entry as Record<string, unknown>;
  return cred.type === "api_key" && typeof cred.key === "string" && cred.key !== "" ? cred.key : undefined;
}

function cacheFile(agentDir: string, provider: string): string {
  return join(agentDir, "cache", `discovery-${provider}.json`);
}

/** Cached models for a provider when the cache matches its baseUrl and is non-empty. */
export function readCachedModels(agentDir: string | undefined, provider: string, baseUrl: string): DiscoveredModel[] | undefined {
  if (agentDir === undefined) return undefined;
  const file = cacheFile(agentDir, provider);
  if (!existsSync(file)) return undefined;
  try {
    const parsed: unknown = JSON.parse(readFileSync(file, "utf8"));
    if (typeof parsed !== "object" || parsed === null) return undefined;
    const rec = parsed as Record<string, unknown>;
    if (rec.baseUrl !== baseUrl || !Array.isArray(rec.models) || rec.models.length === 0) return undefined;
    return rec.models as DiscoveredModel[];
  } catch {
    return undefined;
  }
}

/** Saves discovered models for subsequent startups. Write failures are ignored. */
export function writeCachedModels(agentDir: string | undefined, provider: string, baseUrl: string, models: DiscoveredModel[]): void {
  if (agentDir === undefined || models.length === 0) return;
  try {
    const file = cacheFile(agentDir, provider);
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, JSON.stringify({ baseUrl, models }));
  } catch {
    // Unwritable cache dir never blocks discovery.
  }
}

// A catalog fetched this recently is reused instead of downloaded again (a re-registration triggers Pi's refresh).
const FRESH_FOR_MS = 60_000;

export default async function modelDiscovery(pi: ExtensionAPI): Promise<void> {
  const agentDir = process.env.SPIDAIR_CODING_AGENT_DIR;
  // Pi runs every provider's refreshModels while it starts and waits for them. A gateway catalog (omniroute: ~2.5k
  // models through a tunnel) took 2-4 s there, every launch. Until the session has started, refreshModels answers
  // from the cache (the background fetch below keeps it current); after that, ctrl+r in /model fetches for real.
  let started = false;
  pi.on("session_start", () => {
    started = true;
  });
  for (const provider of discoveryProviders()) {
    let last: { at: number; models: DiscoveredModel[] } | undefined;
    const apiKey = storedApiKey(agentDir, provider.name);
    const register = (all: DiscoveredModel[]): void => {
      const models = scoped(provider, all);
      pi.registerProvider(provider.name, {
        baseUrl: provider.baseUrl,
        api: "openai-completions",
        authHeader: true,
        models,
        refreshModels: async ({ signal, credential }) => {
          const cachedNow = last?.models ?? readCachedModels(agentDir, provider.name, provider.baseUrl);
          if (cachedNow && (!started || (last && Date.now() - last.at < FRESH_FOR_MS))) return scoped(provider, cachedNow);
          const fresh = await fetchModels({
            baseUrl: provider.baseUrl,
            apiKey: credential?.type === "api_key" && typeof credential.key === "string" ? credential.key : undefined,
            signal,
          });
          writeCachedModels(agentDir, provider.name, provider.baseUrl, fresh);
          last = { at: Date.now(), models: fresh };
          return scoped(provider, fresh);
        },
      });
    };

    const cached = readCachedModels(agentDir, provider.name, provider.baseUrl);
    if (cached !== undefined) {
      register(cached);
      // Refresh in the background so startup never waits on the gateway.
      if (apiKey !== undefined) {
        void fetchModels({ baseUrl: provider.baseUrl, apiKey, timeoutMs: LOAD_TIMEOUT_MS })
          .then((fresh) => {
            if (fresh.length === 0) return;
            last = { at: Date.now(), models: fresh };
            writeCachedModels(agentDir, provider.name, provider.baseUrl, fresh);
            register(fresh);
          })
          .catch(() => {});
      }
      continue;
    }

    let models: DiscoveredModel[] = [];
    try {
      models = await fetchModels({ baseUrl: provider.baseUrl, apiKey, timeoutMs: LOAD_TIMEOUT_MS });
      writeCachedModels(agentDir, provider.name, provider.baseUrl, models);
    } catch {
      // Left empty on purpose: ctrl+r in /model fetches again and reports the reason.
    }
    register(models);
  }
}
