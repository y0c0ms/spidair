// Repo hints from Gemini: asks the shared gemini_answer server for GitHub repositories that implement one part of a
// request, and parses owner/repo pairs out of the reply. Any failure gives [] (the error text is never returned).
import type { PartSpec } from "../types.ts";
import { geminiAnswer, resolveAgentDir } from "../../gemini-search/index.ts";

export interface RepoHintDeps {
  ask?: (query: string, mode: "repos") => Promise<{ text: string }>;
  agentDir?: string;
  timeoutMs?: number;
}

const DEFAULT_TIMEOUT_MS = 120_000;
const NAME = /^[A-Za-z0-9_.-]+$/;
const OWNER = /^[A-Za-z0-9_-]+$/;

// github.com first segments that are not owners (pages, not repositories).
const NOT_OWNERS = new Set([
  "about", "apps", "codespaces", "collections", "customer-stories", "enterprise", "events", "explore", "features",
  "issues", "join", "login", "marketplace", "notifications", "orgs", "pricing", "pulls", "readme", "resources",
  "search", "security", "settings", "signup", "site", "sponsors", "team", "teams", "topics", "trending", "users",
]);

/** A full-sentence question for repositories that implement `part` in `stack`, one github.com URL per line. */
export function repoQuestion(part: PartSpec, stack: string): string {
  return (
    `Which open-source GitHub repositories implement ${part.name} for ${stack} projects? ` +
    `The part must ${part.role.replace(/[.\s]+$/, "")}. ` +
    "Reply with one github.com repository URL per line and no commentary."
  );
}

/** owner/repo pairs from the text: github.com URLs first, then bare owner/repo tokens. Deduped case-insensitively. */
export function parseRepoHints(text: string, max = 8): string[] {
  if (typeof text !== "string" || max <= 0) return [];
  const found: Array<{ at: number; owner: string; repo: string }> = [];
  const urlPattern = /(?:https?:\/\/)?(?:www\.)?github\.com\/([A-Za-z0-9_.-]+)(?:\/([A-Za-z0-9_.-]+))?/gi;
  let rest = "";
  let last = 0;
  for (const m of text.matchAll(urlPattern)) {
    const at = m.index ?? 0;
    rest += text.slice(last, at) + " ".repeat(m[0].length);
    last = at + m[0].length;
    if (m[2]) found.push({ at, owner: m[1], repo: m[2] });
  }
  rest += text.slice(last);
  // Bare tokens: not part of a longer path, host or address (so "example.com/foo/bar" is not a repo).
  const barePattern = /(?<![A-Za-z0-9_.\/:@-])([A-Za-z0-9_-]+)\/([A-Za-z0-9_.-]+)(?!\/|[A-Za-z0-9_-]|\.[A-Za-z0-9_-])/g;
  for (const m of rest.matchAll(barePattern)) {
    found.push({ at: m.index ?? 0, owner: m[1], repo: m[2] });
  }
  found.sort((a, b) => a.at - b.at);

  const seen = new Set<string>();
  const out: string[] = [];
  for (const { owner, repo: rawRepo } of found) {
    if (out.length >= max) break;
    const repo = rawRepo.replace(/\.git$/i, "").replace(/\.+$/, "");
    if (!OWNER.test(owner) || NOT_OWNERS.has(owner.toLowerCase())) continue;
    if (!NAME.test(repo) || repo === "." || repo === "..") continue;
    const id = `${owner}/${repo}`;
    if (seen.has(id.toLowerCase())) continue;
    seen.add(id.toLowerCase());
    out.push(id);
  }
  return out;
}

/** Repo hints for one part. Any error (server down, timeout, bad reply) gives []. */
export async function geminiRepoHints(part: PartSpec, stack: string, deps: RepoHintDeps = {}): Promise<string[]> {
  try {
    const query = repoQuestion(part, stack);
    const reply = deps.ask
      ? await deps.ask(query, "repos")
      : await geminiAnswer(
          { query, mode: "repos" },
          AbortSignal.timeout(deps.timeoutMs ?? DEFAULT_TIMEOUT_MS),
          { agentDir: deps.agentDir ?? resolveAgentDir() },
        );
    return parseRepoHints(reply.text);
  } catch {
    return [];
  }
}
