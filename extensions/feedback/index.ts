// feedback: the model reports harness friction that cost it tokens or time (a misleading tool description, a guard that
// blocked with no hint, a retry loop). Each call appends one JSON line to <agent dir>/feedback.jsonl, for the owner to read,
// and files the same report as a Forgejo issue (or a comment on the open issue for its target).
// Always loaded, so the tool costs one short description in every request. At most 3 reports per session.
// /feedback lists the last 20 reports grouped by target.
// Config: the "feedback" namespace (extensions/_shared/config.ts). Children load it too (lib/subagents/config.mjs).
// The Forgejo token is read from the file named by feedback.forgejoTokenFile and is never printed or stored in a report.
// Pi APIs: pi.registerTool, pi.registerCommand, pi.on("session_start" | "tool_result"), ctx.sessionManager, ctx.model, ctx.ui.notify.
import { appendFileSync, existsSync, mkdirSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { StringEnum } from "@earendil-works/pi-ai";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import { redactPatterns } from "../secret-guard/detect.ts";
import { loadConfig } from "../_shared/config.ts";

export const FEEDBACK_TOOL = "feedback";
export const FEEDBACK_COMMAND = "feedback";
export const FEEDBACK_FILE = "feedback.jsonl";
export const RATE_LIMIT = 3;
export const LIST_SIZE = 20;
export const COSTS = ["tokens", "time", "both"] as const;
export type FeedbackCost = (typeof COSTS)[number];

export type FeedbackConfig = {
  forgejoUrl: string;
  forgejoRepo: string;
  forgejoTokenFile: string;
};
export const FEEDBACK_DEFAULTS: FeedbackConfig = {
  forgejoUrl: "",
  forgejoRepo: "y0c0ms/spidair",
  forgejoTokenFile: "~/.config/spidair/forgejo-issues.token",
};
export const FORGEJO_TIMEOUT_MS = 10_000;
export const FORGEJO_LABEL = "feedback";
const FORGEJO_LABEL_COLOR = "#ca8a04";

export interface FeedbackEntry {
  ts: string;
  session: string;
  model: string;
  cwd: string;
  target: string;
  cost: FeedbackCost;
  note: string;
  lastToolCallId?: string;
}

// $SPIDAIR_AGENT_DIR, else ~/.config/spidair/agent. Same rule as bin/spidair.mjs resolveAgentDir and discover/skills/catalog.ts
// (defaultAgentDir); copied here so this extension does not import discover's code.
export function feedbackFile(env: Record<string, string | undefined> = process.env, home = homedir()): string {
  const agentDir = env.SPIDAIR_AGENT_DIR || join(home, ".config", "spidair", "agent");
  return join(agentDir, FEEDBACK_FILE);
}

// Secret-looking tokens in the text become [REDACTED:<name>] before anything is written.
export function scrub(text: string): string {
  return redactPatterns(text, () => {});
}

// The title every report for one target shares: "feedback: <target>", target lowercased and trimmed.
export function issueTitle(target: string): string {
  return `feedback: ${target.trim().toLowerCase()}`;
}

function reportDetails(entry: FeedbackEntry): string {
  return [`- model: ${entry.model}`, `- session: ${entry.session}`, `- cwd: ${entry.cwd}`, `- ts: ${entry.ts}`].join("\n");
}

export function issueBody(entry: FeedbackEntry): string {
  return [`**Target:** ${entry.target}`, `**Cost:** ${entry.cost}`, "", entry.note, "", reportDetails(entry)].join("\n");
}

export function commentBody(entry: FeedbackEntry): string {
  return [`**Cost:** ${entry.cost}`, "", entry.note, "", reportDetails(entry)].join("\n");
}

// The token file, with a leading ~ expanded. Undefined when the file is missing or empty: Forgejo filing is then skipped.
export function readForgejoToken(tokenFile: string): string | undefined {
  const path = tokenFile.startsWith("~/") ? join(homedir(), tokenFile.slice(2)) : tokenFile;
  if (!existsSync(path)) return undefined;
  return readFileSync(path, "utf8").trim() || undefined;
}

// One Forgejo API v1 request. Errors name the method, path and status only: never the token or the response body.
async function forgejoJson(
  fetchFn: typeof fetch,
  config: FeedbackConfig,
  token: string,
  signal: AbortSignal,
  method: "GET" | "POST",
  path: string,
  body?: unknown,
): Promise<any> {
  const res = await fetchFn(`${config.forgejoUrl.replace(/\/$/, "")}/api/v1/${path}`, {
    method,
    headers: { Authorization: `token ${token}`, "Content-Type": "application/json", Accept: "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal,
  });
  if (!res.ok) throw new Error(`${method} ${path}: HTTP ${res.status}`);
  return res.json();
}

// The feedback label's id, created once if the repo does not have it yet.
async function feedbackLabelId(fetchFn: typeof fetch, config: FeedbackConfig, token: string, signal: AbortSignal): Promise<number> {
  const repo = config.forgejoRepo;
  const labels = (await forgejoJson(fetchFn, config, token, signal, "GET", `repos/${repo}/labels?limit=100`)) as { id: number; name: string }[];
  const existing = labels.find((l) => l.name === FORGEJO_LABEL);
  if (existing) return existing.id;
  const created = (await forgejoJson(fetchFn, config, token, signal, "POST", `repos/${repo}/labels`, { name: FORGEJO_LABEL, color: FORGEJO_LABEL_COLOR })) as { id: number };
  return created.id;
}

// Files the report as a Forgejo issue, or comments on the open feedback issue with the same title. Returns the issue
// number, or undefined when Forgejo is not configured, down, or slower than FORGEJO_TIMEOUT_MS. Never throws.
export async function fileForgejoReport(entry: FeedbackEntry, config: FeedbackConfig, fetchFn: typeof fetch): Promise<number | undefined> {
  // No Forgejo configured: the report stays in the local file only.
  if (!config.forgejoUrl) return undefined;
  try {
    const token = readForgejoToken(config.forgejoTokenFile);
    if (!token) return undefined;
    const signal = AbortSignal.timeout(FORGEJO_TIMEOUT_MS);
    const repo = config.forgejoRepo;
    const title = issueTitle(entry.target);
    const open = (await forgejoJson(fetchFn, config, token, signal, "GET", `repos/${repo}/issues?state=open&type=issues&labels=${FORGEJO_LABEL}&limit=100`)) as { number: number; title: string }[];
    const same = open.find((i) => i.title === title);
    if (same) {
      await forgejoJson(fetchFn, config, token, signal, "POST", `repos/${repo}/issues/${same.number}/comments`, { body: commentBody(entry) });
      return same.number;
    }
    const labelId = await feedbackLabelId(fetchFn, config, token, signal);
    const made = (await forgejoJson(fetchFn, config, token, signal, "POST", `repos/${repo}/issues`, { title, body: issueBody(entry), labels: [labelId] })) as { number: number };
    return made.number;
  } catch {
    return undefined;
  }
}

export function appendEntry(file: string, entry: FeedbackEntry): void {
  mkdirSync(dirname(file), { recursive: true });
  appendFileSync(file, `${JSON.stringify(entry)}\n`);
}

// The last `n` valid entries, oldest first. A bad line (hand edit, torn write) is skipped, not fatal.
export function readEntries(file: string, n = LIST_SIZE): FeedbackEntry[] {
  if (!existsSync(file)) return [];
  const out: FeedbackEntry[] = [];
  for (const line of readFileSync(file, "utf8").split("\n")) {
    if (!line.trim()) continue;
    try {
      const e = JSON.parse(line) as FeedbackEntry;
      if (e && typeof e.target === "string") out.push(e);
    } catch {
      // skip
    }
  }
  return out.slice(-n);
}

// "3× read (tokens 2, both 1)" per target, most reports first.
export function listText(entries: FeedbackEntry[]): string {
  if (entries.length === 0) return "No feedback yet.";
  const groups = new Map<string, { count: number; costs: Map<string, number> }>();
  for (const e of entries) {
    const g = groups.get(e.target) ?? { count: 0, costs: new Map<string, number>() };
    g.count++;
    g.costs.set(e.cost, (g.costs.get(e.cost) ?? 0) + 1);
    groups.set(e.target, g);
  }
  const rows = [...groups.entries()].sort((a, b) => b[1].count - a[1].count || a[0].localeCompare(b[0]));
  const lines = [`Feedback: last ${entries.length} report(s), by target`];
  for (const [target, g] of rows) {
    const costs = [...g.costs.entries()].map(([c, n]) => `${c} ${n}`).join(", ");
    lines.push(`${g.count}× ${target} (${costs})`);
  }
  return lines.join("\n");
}

export interface FeedbackDeps {
  file?: string;
  config?: FeedbackConfig;
  fetch?: typeof fetch;
}

export function install(pi: ExtensionAPI, deps: FeedbackDeps = {}): void {
  const file = deps.file ?? feedbackFile();
  const config = deps.config ?? loadConfig("feedback", FEEDBACK_DEFAULTS);
  const fetchFn = deps.fetch ?? fetch;
  let count = 0;
  let lastToolCallId: string | undefined;

  pi.on("session_start", () => {
    count = 0;
  });
  pi.on("tool_result", (event) => {
    lastToolCallId = event.toolCallId;
  });

  pi.registerTool({
    name: FEEDBACK_TOOL,
    label: "Feedback",
    description: "Report harness friction that cost you tokens or time (a misleading tool description, a guard that blocked with no hint, a retry loop). One call per problem; returns 'noted'.",
    promptSnippet: "Report harness friction that wasted your tokens or time",
    parameters: Type.Object({
      target: Type.String({ description: "What caused it: a tool name, a guard, an instruction, or a file." }),
      cost: StringEnum(COSTS as unknown as ["tokens", "time", "both"], { description: "What it cost you." }),
      note: Type.String({ description: "One sentence: what happened and why it wasted effort." }),
    }),
    async execute(_id, params, _signal, _onUpdate, ctx: ExtensionContext) {
      if (count >= RATE_LIMIT) return { content: [{ type: "text", text: "noted (limit reached)" }], details: {} };
      count++;
      const sessionFile = ctx.sessionManager.getSessionFile();
      const entry: FeedbackEntry = {
        ts: new Date().toISOString(),
        session: sessionFile ?? ctx.sessionManager.getSessionId(),
        model: ctx.model?.id ?? "unknown",
        cwd: ctx.cwd,
        target: scrub(params.target),
        cost: params.cost as FeedbackCost,
        note: scrub(params.note),
        ...(lastToolCallId ? { lastToolCallId } : {}),
      };
      appendEntry(file, entry);
      const issue = await fileForgejoReport(entry, config, fetchFn);
      return { content: [{ type: "text", text: issue ? `noted (filed #${issue})` : "noted" }], details: {} };
    },
  });

  pi.registerCommand(FEEDBACK_COMMAND, {
    description: `Feedback: list the last ${LIST_SIZE} harness reports the model filed, grouped by target`,
    handler: async (_args, ctx) => {
      ctx.ui.notify(listText(readEntries(file, LIST_SIZE)), "info");
    },
  });
}

export default function feedback(pi: ExtensionAPI): void {
  install(pi);
}
