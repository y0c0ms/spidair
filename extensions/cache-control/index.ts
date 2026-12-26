// Cache control for provider requests.
// before_provider_request: adds Anthropic cache_control markers (docs/extensions.md, "before_provider_request"),
// then checks the prompt prefix against the previous request and warns when the cache will be busted.
// message_end: reads the assistant usage of the request (docs/extensions.md, "message_end") and publishes
// the stats on the bus channel below (docs/extensions.md, "pi.events").
// /cache: prints the last requests (docs/extensions.md, "pi.registerCommand").
// Notifications use ctx.ui.notify. Custom messages are not used, because they would enter the prompt.
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { loadConfig } from "../_shared/config.ts";
import { registerExpiryPrompt } from "./expiry.ts";
import { addCacheMarkers, isObj } from "./markers.ts";
import { type Bust, type CacheStat, type Fingerprint, type Usage, findBust, fingerprint, formatReport, hitRate } from "./prefix.ts";

export const STATS_CHANNEL = "spidair:cache-stats";
const RECENT = 10;

export type CachingStyle = "auto" | "anthropic-markers" | "prefix-cache" | "none";
export type ResolvedStyle = "anthropic-markers" | "prefix-cache" | "none";

export type CacheConfig = {
  cachingStyle: CachingStyle;
  maxBreakpoints: number;
  warn: boolean;
};

export const DEFAULTS: CacheConfig = { cachingStyle: "auto", maxBreakpoints: 4, warn: true };

const STYLES: Record<string, true> = { auto: true, "anthropic-markers": true, "prefix-cache": true, none: true };

// Config values that are not valid fall back to the defaults.
export function parseConfig(raw: Record<string, unknown>): CacheConfig {
  const style =
    typeof raw.cachingStyle === "string" && STYLES[raw.cachingStyle] === true
      ? (raw.cachingStyle as CachingStyle)
      : DEFAULTS.cachingStyle;
  const mb =
    typeof raw.maxBreakpoints === "number" && Number.isFinite(raw.maxBreakpoints)
      ? Math.min(4, Math.max(0, Math.floor(raw.maxBreakpoints)))
      : DEFAULTS.maxBreakpoints;
  const warn = typeof raw.warn === "boolean" ? raw.warn : DEFAULTS.warn;
  return { cachingStyle: style, maxBreakpoints: mb, warn };
}

// Big Anthropic models get markers. Everything else (llama.cpp, other APIs) gets only the stability check.
export function resolveStyle(configured: CachingStyle, api: string | undefined): ResolvedStyle {
  if (configured === "none" || configured === "prefix-cache" || configured === "anthropic-markers") return configured;
  return api === "anthropic-messages" ? "anthropic-markers" : "prefix-cache";
}

// Some Anthropic-compatible providers reject cache_control on tool definitions (models-configuration.md,
// anthropic-messages: supportsCacheControlOnTools).
function toolMarkersAllowed(ctx: ExtensionContext): boolean {
  const model: unknown = ctx.model;
  if (!isObj(model) || !isObj(model.compat)) return true;
  return model.compat.supportsCacheControlOnTools !== false;
}

interface Pending {
  model: string;
  bust?: Bust;
}

export default function (pi: ExtensionAPI) {
  const cfg = parseConfig(loadConfig("cache-control", { ...DEFAULTS }));
  // "Cache expired, compact first?" before a large re-send (expiry.ts). cache-control.expiryPrompt: false turns it off.
  registerExpiryPrompt(pi, { enabled: loadConfig("cache-control", { expiryPrompt: true }).expiryPrompt !== false });

  let prev: Fingerprint | undefined;
  let pending: Pending | undefined;
  // The estimate counts characters / 4 over the payload JSON, which overshoots real tokens (spidair#24: 1,007,537
  // estimated, 433,163 rewritten). Scale it by the last request's real total over its estimate.
  let lastEstimate = 0;
  let lastReal = 0;
  const estimateOf = (fp: Fingerprint) => fp.components.reduce((n, c) => n + c.tokens, 0);
  let seq = 0;
  let requests = 0;
  let busts = 0;
  const recent: CacheStat[] = [];

  pi.on("session_start", () => {
    prev = undefined;
    pending = undefined;
    seq = 0;
    requests = 0;
    busts = 0;
    recent.length = 0;
  });

  // Compaction intentionally rewrites the conversation into a fresh summary, so the pre-compaction
  // prefix is gone. Resetting prev avoids a false bust warning (and stale pre-compaction token count)
  // on the first request after compacting — including when the user also switches models right after.
  pi.on("session_compact", () => {
    prev = undefined;
  });

  pi.on("before_provider_request", (event, ctx) => {
    const model = ctx.model?.id ?? "unknown";
    const style = resolveStyle(cfg.cachingStyle, ctx.model?.api);
    if (style === "none") {
      pending = { model };
      return undefined;
    }

    let payload: unknown = event.payload;
    let added = 0;
    if (style === "anthropic-markers") {
      const r = addCacheMarkers(payload, { maxBreakpoints: cfg.maxBreakpoints, markTools: toolMarkersAllowed(ctx) });
      payload = r.payload;
      added = r.added;
    }

    // Fingerprint what Pi built, before the marker pass. Converting a string message to a marked block
    // must not look like a change on the next turn. cache_control keys are ignored anyway.
    const fp = fingerprint(event.payload);
    const raw = prev ? findBust(prev, fp) : undefined;
    const scale = lastEstimate > 0 && lastReal > 0 ? lastReal / lastEstimate : 1;
    const bust = raw ? { ...raw, reprocessedTokens: Math.round(raw.reprocessedTokens * Math.min(1, scale)) } : undefined;
    prev = fp;
    lastEstimate = estimateOf(fp);
    pending = { model, bust };
    if (bust && cfg.warn) {
      ctx.ui.notify(
        `Prompt cache will be busted: ${bust.reason}. About ${bust.reprocessedTokens} tokens will be reprocessed.`,
        "warning",
      );
    }
    return added > 0 ? payload : undefined;
  });

  pi.on("message_end", (event) => {
    // Only assistant messages carry usage. Other roles are ignored.
    const msg: unknown = event.message;
    if (!isObj(msg) || msg.role !== "assistant" || !isObj(msg.usage)) return;
    const u = msg.usage;
    const usage: Usage = {
      input: typeof u.input === "number" ? u.input : 0,
      cacheRead: typeof u.cacheRead === "number" ? u.cacheRead : 0,
      cacheWrite: typeof u.cacheWrite === "number" ? u.cacheWrite : 0,
    };
    lastReal = usage.input + usage.cacheRead + usage.cacheWrite;
    const p = pending;
    pending = undefined;
    const stat: CacheStat = {
      seq: ++seq,
      model: typeof msg.model === "string" ? msg.model : (p?.model ?? "unknown"),
      ...usage,
      hitPct: hitRate(usage),
      bust: p?.bust,
    };
    requests += 1;
    if (stat.bust) busts += 1;
    recent.push(stat);
    if (recent.length > RECENT) recent.shift();
    pi.events.emit(STATS_CHANNEL, stat);
  });

  pi.registerCommand("cache", {
    description: "Show prompt-cache hit rate and cache busts for the last requests",
    handler: async (_args, ctx) => {
      ctx.ui.notify(formatReport(recent, { requests, busts }), "info");
    },
  });
}
