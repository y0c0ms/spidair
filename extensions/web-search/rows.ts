// The settings page rows of the web search providers (web-search.json), and the first-use notice of Parallel's search.
// Pure apart from the injected file reads and the save, so the tests load this file directly.
//
// web-search.json is the one list both engines route through: `searchRouting.providers` is the chain pi-web-access
// runs and the Rust engine reads, so a provider that is off is never called by either. A change is written at once;
// both engines read the file when they start, so it takes effect at the next session start.
import { join } from "node:path";
import { readJson } from "../../lib/json.mjs";
import { PARALLEL_WARNING, SEARCH_PROVIDERS, enabledSearchProviders, saveSearchProvider } from "../../lib/packages/config.mjs";
import type { SettingRow } from "../_shared/settings-page.ts";

export const WEB_SEARCH_GROUP = "Web search";

const SAVED = "Saved in web-search.json; both engines read it at the next session start.";

// What a user should know before turning a provider on.
const HELP: Record<string, string> = {
  searxng: `Searches the homelab SearXNG, or the local browser search server answering for it. ${SAVED}`,
  duckduckgo: `Keyless DuckDuckGo. It answers a bot check on many queries, so it often finds nothing. ${SAVED}`,
  "parallel-mcp": `Parallel's free search: no key and no account needed, and it is not private. ${SAVED}`,
};

/** The enabled providers, read from the agent dir's web-search.json now. */
export function enabledProviders(agentDir: string): string[] {
  const parsed: unknown = readJson(join(agentDir, "web-search.json"), {});
  const config = typeof parsed === "object" && parsed !== null && !Array.isArray(parsed) ? parsed : {};
  return enabledSearchProviders(config as Record<string, unknown>);
}

/**
 * One toggle per provider, in the panel's order. A change is written to web-search.json at once, so the row has no
 * config key to save, and the warning under Parallel's row says what a search through it means.
 */
export function webSearchRows(agentDir: string): SettingRow[] {
  return SEARCH_PROVIDERS.map(({ id, label }) => ({
    id: `web-search.${id}`,
    group: WEB_SEARCH_GROUP,
    label,
    kind: "toggle" as const,
    help: HELP[id] ?? SAVED,
    value: () => enabledProviders(agentDir).includes(id),
    set: (value: unknown) => {
      saveSearchProvider(agentDir, id, value === true);
    },
    warn: (value: unknown) => (id === "parallel-mcp" && value === true ? PARALLEL_WARNING : undefined),
  }));
}

/**
 * The providers a web_search result came from: pi-web-access reports one entry per query in `details.queryProviders`,
 * and `details.provider` for a search of one provider.
 */
export function usedProviders(details: unknown): string[] {
  if (typeof details !== "object" || details === null) return [];
  const named: string[] = [];
  const queries = (details as { queryProviders?: unknown }).queryProviders;
  if (Array.isArray(queries)) {
    for (const entry of queries) {
      const providers = typeof entry === "object" && entry !== null ? (entry as { providers?: unknown }).providers : undefined;
      for (const provider of Array.isArray(providers) ? providers : []) {
        if (typeof provider === "string" && !named.includes(provider)) named.push(provider);
      }
    }
  }
  const single = (details as { provider?: unknown }).provider;
  if (typeof single === "string" && !named.includes(single)) named.push(single);
  return named;
}

/** The result's content with the Parallel warning as a last text block. */
export function withWarning<T extends { type: string }>(content: readonly T[]): (T | { type: "text"; text: string })[] {
  return [...content, { type: "text", text: PARALLEL_WARNING }];
}
