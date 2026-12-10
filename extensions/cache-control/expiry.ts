// Asks before a prompt that would re-send a large context whose provider cache has expired: "compact first?".
// Anthropic keeps a prompt cache for 5 minutes, or 1 hour with long retention (the most it offers; the launcher sets
// PI_CACHE_RETENTION=long). A prompt after that re-sends everything at full input price, so compacting first is
// usually cheaper. Yes (the default) compacts, then sends the prompt unchanged; No sends it as is.
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

export const CACHE_TTL_MS = { short: 5 * 60_000, long: 60 * 60_000 } as const;
// Below this context size a re-send is cheap; never ask.
export const MIN_CONTEXT_TOKENS = 40_000;
export const YES = "Yes, compact first (recommended)";
export const NO = "No, send it as it is";

export function ttlMs(env: Record<string, string | undefined>): number {
  return env.PI_CACHE_RETENTION === "long" ? CACHE_TTL_MS.long : CACHE_TTL_MS.short;
}

export function shouldAsk(idleMs: number, ttl: number, contextTokens: number | undefined): boolean {
  return idleMs > ttl && (contextTokens ?? 0) >= MIN_CONTEXT_TOKENS;
}

const fmtIdle = (ms: number) => {
  const m = Math.round(ms / 60_000);
  return m < 90 ? `${m} min` : `${(m / 60).toFixed(1)} h`;
};
const fmtTokens = (n: number) => (n >= 1e6 ? `${(n / 1e6).toFixed(1)}M` : `${Math.round(n / 1000)}k`);

export function question(idleMs: number, ttl: number, tokens: number): string {
  return `The provider cache expired (idle ${fmtIdle(idleMs)}, it keeps ${fmtIdle(ttl)}). Sending now re-sends ~${fmtTokens(tokens)} tokens. Compact first?`;
}

// The last time a request went out, from the newest assistant message on the branch (after a restart too).
function lastRequestAt(ctx: ExtensionContext): number | undefined {
  const branch = ctx.sessionManager.getBranch();
  for (let i = branch.length - 1; i >= 0; i--) {
    const e = branch[i] as { type?: string; timestamp?: string; message?: { role?: string } };
    if (e.type === "message" && e.message?.role === "assistant" && e.timestamp) return Date.parse(e.timestamp);
    if (e.type === "compaction") return undefined; // a fresh prefix after compaction: nothing cached to lose
  }
  return undefined;
}

export function registerExpiryPrompt(pi: ExtensionAPI, opts: { env?: Record<string, string | undefined>; now?: () => number; enabled?: boolean } = {}): void {
  if (opts.enabled === false) return;
  const env = opts.env ?? process.env;
  const now = opts.now ?? Date.now;
  let resending = false;
  pi.on("input", async (event, ctx) => {
    if (resending || !ctx.hasUI || event.source !== "interactive" || event.streamingBehavior !== undefined) return;
    const at = lastRequestAt(ctx);
    if (at === undefined) return;
    const idle = now() - at;
    const ttl = ttlMs(env);
    const tokens = ctx.getContextUsage()?.tokens ?? undefined;
    if (!shouldAsk(idle, ttl, tokens)) return;
    const choice = await ctx.ui.select(question(idle, ttl, tokens ?? 0), [YES, NO]);
    if (choice !== YES) return;
    const content = event.images?.length ? [{ type: "text" as const, text: event.text }, ...event.images] : event.text;
    ctx.compact({
      onComplete: () => {
        resending = true;
        try {
          pi.sendUserMessage(content, { expandPromptTemplates: true });
        } finally {
          resending = false;
        }
      },
      onError: (error) => {
        ctx.ui.notify(`Compaction failed (${error.message}); sending the prompt as it is.`, "warning");
        resending = true;
        try {
          pi.sendUserMessage(content, { expandPromptTemplates: true });
        } finally {
          resending = false;
        }
      },
    });
    return { action: "handled" as const };
  });
}
