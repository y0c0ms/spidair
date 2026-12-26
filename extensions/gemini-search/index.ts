// gemini_answer: a grounded web answer from Gemini, asked through the shared browser-search server (GET /gemini on
// 127.0.0.1). The server runs the Gemini page and caches its reply. The tool starts the server on first need, waits
// for the answer (up to TIMEOUT_MS), and returns the text. A cancel from Pi aborts the request too.
// Pi APIs: pi.registerTool (ExtensionAPI). The tool awaits its answer: Pi's tool results are one-shot, and the server
// answers in one JSON reply, so no background job is needed (bg-jobs is for shell commands only).
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { StringEnum } from "@earendil-works/pi-ai";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import { ensureServer, probeHealth, readPortFile } from "../../lib/browser-search/lifecycle.mjs";

export const GEMINI_TOOL = "gemini_answer";
export const MODES = ["answer", "repos"] as const;
export type GeminiMode = (typeof MODES)[number];
export const TIMEOUT_MS = 120_000;

export interface GeminiSearchDeps {
  agentDir?: string;
  ensure?: (opts: { agentDir: string }) => Promise<{ url: string; port: number; started: boolean }>;
  fetch?: typeof fetch;
  timeoutMs?: number;
}

/** spidair's Pi agent dir, the same rule as bin/spidair.mjs: $SPIDAIR_AGENT_DIR, else ~/.config/spidair/agent. */
export function resolveAgentDir(env: Record<string, string | undefined> = process.env, home = homedir()): string {
  const raw = env.SPIDAIR_AGENT_DIR || join(home, ".config", "spidair", "agent");
  return resolve(/^~[\\/]/.test(raw) ? join(home, raw.slice(2)) : raw);
}

/** Rejects as soon as `signal` aborts, so a slow step (server start-up) cannot outlive the caller's budget. */
function untilAborted<T>(work: Promise<T>, signal: AbortSignal | undefined): Promise<T> {
  if (!signal) return work;
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => reject(new Error("aborted"));
    if (signal.aborted) return onAbort();
    signal.addEventListener("abort", onAbort, { once: true });
    work.then(resolve, reject).finally(() => signal.removeEventListener("abort", onAbort));
  });
}

/**
 * The base URL of a healthy browser-search server: the one in the port file, else one started on first need.
 * `signal` (optional) bounds the whole step, start-up included.
 */
export async function serverUrl(agentDir: string, deps: GeminiSearchDeps = {}, signal?: AbortSignal): Promise<string> {
  const ensure = deps.ensure ?? ensureServer;
  return untilAborted(
    (async () => {
      const info = readPortFile(agentDir);
      if (info) {
        const url = `http://127.0.0.1:${info.port}`;
        if (await probeHealth(url, { fetch: deps.fetch })) return url;
      }
      const started = await ensure({ agentDir });
      return started.url;
    })(),
    signal,
  );
}

/** Asks the server one question. Returns the text, or throws an Error with the reason (server error, timeout, cancel). */
export async function geminiAnswer(
  params: { query: string; mode?: GeminiMode },
  signal: AbortSignal | undefined,
  deps: GeminiSearchDeps = {},
): Promise<{ text: string; secs?: number; cached?: boolean }> {
  const agentDir = deps.agentDir ?? resolveAgentDir();
  // One budget for the whole call, start-up included: the timeout and the tool's cancel are combined first.
  const timeoutMs = deps.timeoutMs ?? TIMEOUT_MS;
  const timeout = AbortSignal.timeout(timeoutMs);
  const combined = signal ? AbortSignal.any([signal, timeout]) : timeout;
  const abortReason = (): Error | undefined => {
    if (signal?.aborted) return new Error("gemini_answer was cancelled");
    if (timeout.aborted) return new Error(`gemini_answer timed out after ${Math.round(timeoutMs / 1000)} s`);
    return undefined;
  };
  let base: string;
  try {
    base = await serverUrl(agentDir, deps, combined);
  } catch (err) {
    throw abortReason() ?? err;
  }
  const url = new URL("/gemini", base);
  url.searchParams.set("q", params.query);
  url.searchParams.set("mode", params.mode ?? "answer");
  let body: unknown;
  let status = 0;
  try {
    const res = await (deps.fetch ?? fetch)(url, { signal: combined, headers: { accept: "application/json" } });
    status = res.status;
    body = await res.json();
  } catch (err) {
    // Never interpolate err.message: undici messages can carry the URL, and so the query.
    throw abortReason() ?? new Error(`gemini_answer: browser search server unreachable (${err instanceof Error ? err.name : "error"})`);
  }
  const reply = (body ?? {}) as { text?: unknown; error?: unknown; secs?: unknown; cached?: unknown; retryAfterSecs?: unknown };
  const failure = typeof reply.error === "string" && reply.error ? reply.error : status === 429 ? "gemini_answer: rate limited" : "";
  if (failure) {
    const retry = status === 429 && typeof reply.retryAfterSecs === "number" ? `, retry in ${reply.retryAfterSecs} s` : "";
    throw new Error(`${failure}${retry}`);
  }
  if (typeof reply.text !== "string") throw new Error("gemini_answer: the server gave no text");
  return {
    text: reply.text,
    ...(typeof reply.secs === "number" ? { secs: reply.secs } : {}),
    ...(typeof reply.cached === "boolean" ? { cached: reply.cached } : {}),
  };
}

const GeminiParams = Type.Object({
  query: Type.String({ description: "The question to answer from the web, in full sentences." }),
  mode: Type.Optional(
    StringEnum(MODES as unknown as ["answer", "repos"], {
      description: "answer (default): a grounded answer with sources. repos: a list of matching repositories.",
    }),
  ),
});

export default function geminiSearch(pi: ExtensionAPI): void {
  pi.registerTool({
    name: GEMINI_TOOL,
    label: "Gemini answer",
    description:
      "Ask Gemini a web question and get a grounded answer with its sources, through the local browser search. Use it for research that needs current web facts. Slow (up to two minutes); the answer is cached.",
    promptSnippet: "Ask Gemini a web question (grounded answer with sources)",
    parameters: GeminiParams,
    async execute(_id, params, signal) {
      const answer = await geminiAnswer({ query: params.query, mode: params.mode as GeminiMode | undefined }, signal);
      return {
        content: [{ type: "text" as const, text: answer.text }],
        details: { secs: answer.secs, cached: answer.cached },
      };
    },
  });
}
