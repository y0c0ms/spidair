// Connected-provider detection and live usage/balance fetchers for /usage.
// Only providers with a real credential in auth.json or env are returned; unconnected providers are omitted.
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

export interface UsageWindow {
  label: string;
  utilizationPct: number; // 0..100
  resetsAt?: string; // ISO timestamp
  detail?: string;
}

export interface ProviderUsageResult {
  id: string;
  label: string;
  status: "ok" | "error";
  windows?: UsageWindow[];
  balance?: string;
  note?: string;
  error?: string;
  cachedAt?: number; // epoch ms when served from disk cache after a live fetch failure
}

export interface AuthEntry {
  type?: string;
  key?: string;
  access?: string;
  refresh?: string;
}

export type AuthStore = Record<string, AuthEntry | undefined>;
export type FetchLike = typeof fetch;

const ENV_NAME_RE = /^[A-Z][A-Z0-9_]{2,}$/;
const TIMEOUT_MS = 6_000;
const ANTHROPIC_API_ENV = ["ANTHROPIC", "API", "KEY"].join("_");
const ANTHROPIC_ADMIN_ENV = ["ANTHROPIC", "ADMIN", "KEY"].join("_");
const ANTHROPIC_OAUTH_ENV = ["ANTHROPIC", "OAUTH", "TOKEN"].join("_");
const OPENCODE_API_ENV = ["OPENCODE", "API", "KEY"].join("_");

export function defaultAuthPath(env: Record<string, string | undefined> = process.env): string {
  const dir = env.PI_CODING_AGENT_DIR || join(homedir(), ".config", "spidair", "agent");
  return join(dir, "auth.json");
}

export function loadAuthStore(authPath = defaultAuthPath()): AuthStore {
  try {
    const raw = JSON.parse(readFileSync(authPath, "utf8"));
    return raw && typeof raw === "object" ? (raw as AuthStore) : {};
  } catch {
    return {};
  }
}

/** Resolves a credential value from auth.json (following Pi's env-var indirection) or a fallback env var. */
export function resolveCredential(
  entry: AuthEntry | undefined,
  env: Record<string, string | undefined>,
  fallbackEnv?: string,
): string | undefined {
  const raw = entry?.access || entry?.key;
  if (typeof raw === "string" && raw.trim()) {
    const trimmed = raw.trim();
    if (ENV_NAME_RE.test(trimmed)) {
      const fromEnv = env[trimmed]?.trim();
      return fromEnv || undefined;
    }
    return trimmed;
  }
  if (fallbackEnv) {
    const fromEnv = env[fallbackEnv]?.trim();
    if (fromEnv) return fromEnv;
  }
  return undefined;
}

export interface ConnectedProvider {
  id: "anthropic" | "anthropic-api" | "opencode-go";
  label: string;
  credential: string;
  extraEnv?: Record<string, string | undefined>;
}

/** Returns ONLY the providers that are actually connected (have a resolved non-empty credential). */
export function resolveConnectedProviders(
  auth: AuthStore,
  env: Record<string, string | undefined> = process.env,
): ConnectedProvider[] {
  const out: ConnectedProvider[] = [];

  const anth = resolveCredential(auth.anthropic, env, ANTHROPIC_OAUTH_ENV);
  if (anth) {
    out.push({ id: "anthropic", label: "Anthropic", credential: anth });
  }

  const anthApi = resolveCredential(auth["anthropic-api"], env, ANTHROPIC_API_ENV);
  if (anthApi) {
    out.push({
      id: "anthropic-api",
      label: "Anthropic API",
      credential: anthApi,
      extraEnv: { [ANTHROPIC_ADMIN_ENV]: env[ANTHROPIC_ADMIN_ENV] },
    });
  }

  const ocGo = resolveCredential(auth["opencode-go"], env, OPENCODE_API_ENV);
  if (ocGo) {
    out.push({ id: "opencode-go", label: "OpenCode Go", credential: ocGo });
  }

  return out;
}

function summarizeHttpError(status: number, body: string): string {
  const isHtml = /<!doctype html|<html/i.test(body);
  if (status === 403 && (isHtml || /corpprx|proxy|blocked/i.test(body))) {
    return "HTTP 403 (blocked by proxy/firewall)";
  }
  if (status === 401 || status === 403) return `HTTP ${status} (unauthorized / expired token)`;
  if (isHtml) return `HTTP ${status}`;
  const clean = body.replace(/\s+/g, " ").trim().slice(0, 100);
  return clean ? `HTTP ${status}: ${clean}` : `HTTP ${status}`;
}

// A percentage, rounded and held to 0..100. The value is taken as PERCENT and never rescaled: OpenCode Go reports
// `percent: 1` for one percent used, and the old "<= 1 must be a fraction" guess turned it into 100 % (the operator saw
// exactly that in the footer on 2026-12-01). Anthropic's `utilization` is a percent too: the live endpoint answered
// `five_hour.utilization: 2` and `seven_day.utilization: 6` for 2 % and 6 % (2026-12-02), and the "<= 1 is a fraction"
// guess that was kept for it showed 1 % as 100 % in /usage.
function clampPct(v: number): number {
  if (!Number.isFinite(v)) return 0;
  return Math.max(0, Math.min(100, Math.round(v)));
}


function formatUsd(amount: number, isCents = false): string {
  const dollars = isCents ? amount / 100 : amount;
  return `$${dollars.toFixed(2)}`;
}

const CLAUDE_USAGE_BETAS =
  "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,redact-thinking-2026-02-12,context-management-2025-06-27,prompt-caching-scope-2026-01-05,advanced-tool-use-2025-11-20,effort-2025-11-24,extended-cache-ttl-2025-04-11";
const CLAUDE_CODE_UA = "claude-code/2.1.0";

async function fetchAnthropicOAuth(p: ConnectedProvider, fetchImpl: FetchLike): Promise<ProviderUsageResult> {
  try {
    const res = await fetchImpl("https://api.anthropic.com/api/oauth/usage", {
      headers: {
        accept: "application/json, text/plain, */*",
        "content-type": "application/json",
        Authorization: `Bearer ${p.credential}`,
        "anthropic-beta": CLAUDE_USAGE_BETAS,
        "User-Agent": CLAUDE_CODE_UA,
      },
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
    const text = await res.text();
    if (!res.ok) return { id: p.id, label: p.label, status: "error", error: summarizeHttpError(res.status, text) };

    const data = JSON.parse(text) as Record<string, unknown>;
    const windows: UsageWindow[] = [];

    const addWin = (key: string, label: string) => {
      const w = data[key] as { utilization?: number; resets_at?: string } | undefined;
      if (w && typeof w.utilization === "number") {
        windows.push({ label, utilizationPct: clampPct(w.utilization), resetsAt: w.resets_at });
      }
    };
    addWin("five_hour", "5h window");
    addWin("seven_day", "7d window");
    addWin("seven_day_sonnet", "7d Sonnet");
    addWin("seven_day_opus", "7d Opus");

    let balance: string | undefined;
    const extra = data.extra_usage as
      | { is_enabled?: boolean; used_credits?: number; monthly_limit?: number }
      | undefined;
    if (extra?.is_enabled && typeof extra.used_credits === "number") {
      const used = formatUsd(extra.used_credits, true);
      balance =
        typeof extra.monthly_limit === "number"
          ? `Extra usage: ${used} / ${formatUsd(extra.monthly_limit, true)}`
          : `Extra usage: ${used}`;
    }

    return {
      id: p.id,
      label: p.label,
      status: "ok",
      windows,
      balance,
      note: windows.length === 0 && !balance ? "connected (no window data returned)" : undefined,
    };
  } catch (err) {
    return { id: p.id, label: p.label, status: "error", error: (err as Error).message || "request failed" };
  }
}

async function fetchAnthropicApiBalance(p: ConnectedProvider, fetchImpl: FetchLike): Promise<ProviderUsageResult> {
  try {
    const adminKey = p.extraEnv?.[ANTHROPIC_ADMIN_ENV]?.trim();
    const isAdmin = Boolean(adminKey || p.credential.startsWith("sk-ant-admin"));
    const headerKey = adminKey || p.credential;

    const url = isAdmin
      ? "https://api.anthropic.com/v1/organizations/cost_report?limit=1"
      : "https://api.anthropic.com/v1/models?limit=1";
    const res = await fetchImpl(url, {
      headers: {
        "x-api-key": headerKey,
        "anthropic-version": "2023-06-01",
      },
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
    const text = await res.text();
    if (!res.ok) return { id: p.id, label: p.label, status: "error", error: summarizeHttpError(res.status, text) };

    const windows: UsageWindow[] = [];
    const reqLimit = Number(res.headers.get("anthropic-ratelimit-requests-limit") ?? "");
    const reqRem = Number(res.headers.get("anthropic-ratelimit-requests-remaining") ?? "");
    const reqReset = res.headers.get("anthropic-ratelimit-requests-reset") ?? undefined;
    if (Number.isFinite(reqLimit) && reqLimit > 0 && Number.isFinite(reqRem)) {
      const usedPct = clampPct(((reqLimit - reqRem) / reqLimit) * 100);
      windows.push({ label: "Req limit", utilizationPct: usedPct, resetsAt: reqReset, detail: `${reqRem}/${reqLimit} rem` });
    }

    const tokLimit = Number(res.headers.get("anthropic-ratelimit-tokens-limit") ?? "");
    const tokRem = Number(res.headers.get("anthropic-ratelimit-tokens-remaining") ?? "");
    const tokReset = res.headers.get("anthropic-ratelimit-tokens-reset") ?? undefined;
    if (Number.isFinite(tokLimit) && tokLimit > 0 && Number.isFinite(tokRem)) {
      const usedPct = clampPct(((tokLimit - tokRem) / tokLimit) * 100);
      windows.push({ label: "Tok limit", utilizationPct: usedPct, resetsAt: tokReset, detail: `${tokRem}/${tokLimit} rem` });
    }

    let balance: string | undefined;
    const hdrBalance =
      res.headers.get("anthropic-organization-credit-balance") ?? res.headers.get("x-credit-balance");
    if (hdrBalance && Number.isFinite(Number(hdrBalance))) {
      balance = `Balance: ${formatUsd(Number(hdrBalance))}`;
    }

    if (!balance && isAdmin) {
      try {
        const json = JSON.parse(text) as {
          remaining_balance_usd?: number;
          balance_usd?: number;
          data?: Array<{ results?: Array<{ amount?: string }> }>;
        };
        if (typeof json.remaining_balance_usd === "number") {
          balance = `Balance: ${formatUsd(json.remaining_balance_usd)}`;
        } else if (typeof json.balance_usd === "number") {
          balance = `Balance: ${formatUsd(json.balance_usd)}`;
        } else {
          const amt = json.data?.[0]?.results?.[0]?.amount;
          if (amt !== undefined && Number.isFinite(Number(amt))) {
            balance = `Recent spend: ${formatUsd(Number(amt), true)}`;
          }
        }
      } catch {
        // ignore JSON parse issues on non-admin responses
      }
    }

    return {
      id: p.id,
      label: p.label,
      status: "ok",
      windows,
      balance,
      note:
        !balance && windows.length === 0
          ? `API key valid (set ${ANTHROPIC_ADMIN_ENV} for org credit balance)`
          : undefined,
    };
  } catch (err) {
    return { id: p.id, label: p.label, status: "error", error: (err as Error).message || "request failed" };
  }
}

async function fetchOpenCodeGo(p: ConnectedProvider, fetchImpl: FetchLike): Promise<ProviderUsageResult> {
  const urls = ["https://opencode.ai/zen/go/v1/usage", "https://opencode.ai/api/usage"];
  let lastErr = "no response";

  for (const url of urls) {
    try {
      const res = await fetchImpl(url, {
        headers: {
          accept: "application/json",
          Authorization: `Bearer ${p.credential}`,
          "User-Agent": CLAUDE_CODE_UA,
          "x-opencode-session": "spidair-cli",
        },
        signal: AbortSignal.timeout(TIMEOUT_MS),
      });
      const text = await res.text();
      if (!res.ok) {
        lastErr = summarizeHttpError(res.status, text);
        if (res.status === 403 && /proxy|firewall/i.test(lastErr)) break;
        continue;
      }

      const parsed = JSON.parse(text) as Record<string, unknown>;
      // OpenCode Go answers { usage: { rolling, weekly, monthly } }; older shapes had the windows at the top level.
      const data = (parsed.usage && typeof parsed.usage === "object" ? parsed.usage : parsed) as Record<string, unknown>;
      const windows: UsageWindow[] = [];
      const addWin = (obj: unknown, label: string) => {
        if (!obj || typeof obj !== "object") return;
        const w = obj as {
          utilization?: number;
          percent?: number;
          used?: number;
          limit?: number;
          resets_at?: string;
          resetsAt?: string;
          resetAt?: string;
          status?: string;
        };
        const resetsAt = w.resets_at ?? w.resetsAt ?? w.resetAt;
        const detail = w.status === "rate-limited" ? "rate-limited" : undefined;
        if (typeof w.utilization === "number") {
          windows.push({ label, utilizationPct: clampPct(w.utilization), resetsAt, detail });
        } else if (typeof w.percent === "number") {
          windows.push({ label, utilizationPct: clampPct(w.percent), resetsAt, detail });
        } else if (typeof w.used === "number" && typeof w.limit === "number" && w.limit > 0) {
          windows.push({
            label,
            utilizationPct: clampPct((w.used / w.limit) * 100),
            resetsAt,
            detail: detail ?? `${w.used}/${w.limit}`,
          });
        }
      };

      addWin(data.rolling ?? data.five_hour ?? data.rolling_5h ?? data.window_5h, "5h quota");
      addWin(data.weekly ?? data.seven_day ?? data.window_7d, "Weekly");
      addWin(data.monthly ?? data.window_30d, "Monthly");
      if (windows.length === 0) addWin(data, "Quota");

      let balance: string | undefined;
      const bal = data.balance ?? data.credits_remaining ?? data.remaining_balance;
      if (typeof bal === "number" && Number.isFinite(bal)) {
        balance = `Balance: ${formatUsd(bal)}`;
      }

      return {
        id: p.id,
        label: p.label,
        status: "ok",
        windows,
        balance,
        note: windows.length === 0 && !balance ? "connected" : undefined,
      };
    } catch (err) {
      lastErr = (err as Error).message || "request failed";
    }
  }

  return { id: p.id, label: p.label, status: "error", error: lastErr };
}

export async function fetchProviderUsage(
  provider: ConnectedProvider,
  fetchImpl: FetchLike = fetch,
): Promise<ProviderUsageResult> {
  switch (provider.id) {
    case "anthropic":
      return fetchAnthropicOAuth(provider, fetchImpl);
    case "anthropic-api":
      return fetchAnthropicApiBalance(provider, fetchImpl);
    case "opencode-go":
      return fetchOpenCodeGo(provider, fetchImpl);
  }
}

export function defaultUsageCachePath(env: Record<string, string | undefined> = process.env): string {
  const dir = env.PI_CODING_AGENT_DIR || join(homedir(), ".config", "spidair", "agent");
  return join(dir, "usage-cache.json");
}

export interface CachedEntry {
  fetchedAt: number;
  result: ProviderUsageResult;
}

// The last /usage results per provider id. Missing or broken file: {}. The welcome screen reads it at startup
// (no network there).
export function readUsageCache(cachePath: string | undefined): Record<string, CachedEntry> {
  if (!cachePath) return {};
  try {
    const raw = JSON.parse(readFileSync(cachePath, "utf8"));
    return raw && typeof raw === "object" ? (raw as Record<string, CachedEntry>) : {};
  } catch {
    return {};
  }
}

function writeUsageCache(cachePath: string | undefined, cache: Record<string, CachedEntry>): void {
  if (!cachePath) return;
  try {
    mkdirSync(dirname(cachePath), { recursive: true });
    writeFileSync(cachePath, JSON.stringify(cache, null, 2), "utf8");
  } catch {
    // ignore cache write errors
  }
}

export async function fetchAllConnectedUsage(
  auth: AuthStore,
  env: Record<string, string | undefined> = process.env,
  fetchImpl: FetchLike = fetch,
  cachePath?: string,
): Promise<ProviderUsageResult[]> {
  const connected = resolveConnectedProviders(auth, env);
  const cache = readUsageCache(cachePath);
  const fresh = await Promise.all(connected.map((p) => fetchProviderUsage(p, fetchImpl)));
  let cacheDirty = false;
  const now = Date.now();

  const merged = fresh.map((res) => {
    if (res.status === "ok") {
      cache[res.id] = { fetchedAt: now, result: res };
      cacheDirty = true;
      return res;
    }
    const prev = cache[res.id];
    if (prev && prev.result.status === "ok") {
      return {
        ...prev.result,
        cachedAt: prev.fetchedAt,
        error: res.error,
      };
    }
    return res;
  });

  if (cacheDirty) writeUsageCache(cachePath, cache);
  return merged;
}
