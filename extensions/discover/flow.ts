// Pure orchestration for discover. No Pi imports, no network, no clock or file reads of its own.
// Every side effect is passed in: the fetch, the model call, staging, promotion, confirms and the MCP file.
// index.ts wires these to Pi. flow.test.ts runs them with fakes.
import type { SkillFile } from "./install/files.ts";
import type { FetchedSkill, SkillRef } from "./install/fetch.ts";
import { buildAdaptPrompt, destinationName, parseModelOutput, validateAdapted } from "./install/adapt.ts";
import type { ModelOutput } from "./install/adapt.ts";
import { scanFiles } from "./install/scan.ts";
import type { Finding, Verdict } from "./install/scan.ts";
import type { Promoted, StageInput, Staged } from "./install/stage.ts";
import { buildIndex, search } from "./skills/search.ts";
import type { SearchHit } from "./skills/search.ts";
import type { RefreshReport } from "./skills/catalog.ts";
import type { SkillEntry } from "./skills/types.ts";
import type { ConvertedServer, PiServer, RankedServer, RankResult } from "./mcp/types.ts";

export const MAX_REPAIR_ROUNDS = 2;
export const SUBMIT_TOOL = "skill_adapt_submit";
export const MAX_CATALOG_HITS = 8;
const DEFAULT_CATALOG_HITS = 5;
const CATALOG_LINE_MAX = 160;
const DIFF_CELLS = 2_000_000;
const MAX_SHOWN_FINDINGS = 12;

// The instruction added to the adapt prompt. The model replies through the tool, not in chat.
export const SUBMIT_HINT = `When the reply is ready, call ${SUBMIT_TOOL} once with the whole reply as output. Do not paste the files in chat.`;

// ---------- small helpers

export function oneLine(text: string, max: number): string {
  const t = text.replace(/\s+/g, " ").trim();
  if (t.length <= max) return t;
  return `${t.slice(0, Math.max(0, max - 3)).trimEnd()}...`;
}

export function errMsg(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

// Picks an entry by its 1-based number from the last list shown to the user.
export function pickNumbered<T>(list: readonly T[], arg: string): { ok: true; item: T } | { ok: false; reason: string } {
  if (!/^\d+$/.test(arg)) return { ok: false, reason: `"${arg}" is not a number from the last list` };
  const n = Number(arg);
  if (n < 1 || n > list.length) return { ok: false, reason: `no result numbered ${n}; the last list has ${list.length}` };
  return { ok: true, item: list[n - 1] };
}

// ---------- argument parsing

export type SkillRefArg = { ok: true; ref: SkillRef } | { ok: false; reason: string };

// Accepts a number from the last /skills-find list, or "owner/repo/path/to/skill@ref".
export function parseSkillRef(arg: string, last: readonly SkillEntry[]): SkillRefArg {
  const text = arg.trim();
  if (text === "") return { ok: false, reason: "Usage: /skills-install <n> or /skills-install owner/repo/path@ref" };
  if (/^\d+$/.test(text)) {
    const picked = pickNumbered(last, text);
    if (!picked.ok) return { ok: false, reason: `${picked.reason}. Run /skills-find first.` };
    const entry = picked.item;
    const folder = entry.path.replace(/\/?SKILL\.md$/, "");
    if (folder === "") return { ok: false, reason: `${entry.sourceRepo} has its SKILL.md at the repo root; that layout cannot be installed yet` };
    return { ok: true, ref: { repo: entry.sourceRepo, path: folder, ref: entry.ref } };
  }
  const m = /^([\w.-]+\/[\w.-]+)\/([^@\s]+)@(\S+)$/.exec(text);
  if (!m) return { ok: false, reason: "Use a number from /skills-find, or owner/repo/path/to/skill@ref" };
  return { ok: true, ref: { repo: m[1], path: m[2].replace(/\/SKILL\.md$/, "").replace(/\/+$/, ""), ref: m[3] } };
}

export function parseRefreshArgs(args: string): { force: boolean; query: string } {
  const tokens = args.trim().split(/\s+/).filter(Boolean);
  const force = tokens.includes("--force");
  return { force, query: tokens.filter((t) => t !== "--force").join(" ") };
}

export type McpAddArgs = { ok: true; index: number; project: boolean } | { ok: false; reason: string };

export function parseMcpAddArgs(args: string): McpAddArgs {
  const tokens = args.trim().split(/\s+/).filter(Boolean);
  const project = tokens.includes("--project");
  const rest = tokens.filter((t) => t !== "--project");
  if (rest.length !== 1) return { ok: false, reason: "Usage: /mcp-add <n> [--project]" };
  const picked = /^\d+$/.test(rest[0]) ? Number(rest[0]) : Number.NaN;
  if (!Number.isInteger(picked) || picked < 1) return { ok: false, reason: `"${rest[0]}" is not a number from the last /mcp-find list` };
  return { ok: true, index: picked, project };
}

// ---------- skills index status and search text

export interface IndexStatus {
  empty: boolean;
  stale: boolean;
  text: string;
}

function ageText(ms: number): string {
  const hours = Math.floor(ms / 3_600_000);
  if (hours < 1) return "less than an hour";
  if (hours < 48) return `${hours} hour${hours === 1 ? "" : "s"}`;
  return `${Math.floor(hours / 24)} days`;
}

// Describes the index age from the newest fetch time in it. "stale" when that is at least ttlMs old.
export function indexStatus(input: {
  entries: readonly { sourceRepo: string; fetchedAt?: string }[];
  repos: readonly { fetchedAt?: string }[];
  now: number;
  ttlMs: number;
}): IndexStatus {
  const times = [...input.entries.map((e) => e.fetchedAt), ...input.repos.map((r) => r.fetchedAt)]
    .map((t) => (t ? Date.parse(t) : Number.NaN))
    .filter((t) => Number.isFinite(t));
  if (times.length === 0) {
    return { empty: true, stale: true, text: "The skills index is empty. Run /skills-refresh first." };
  }
  const age = Math.max(0, input.now - Math.max(...times));
  const repos = new Set(input.entries.map((e) => e.sourceRepo.toLowerCase())).size;
  const stale = age >= input.ttlMs;
  const tail = stale ? " It is older than the refresh interval: run /skills-refresh." : "";
  return {
    empty: input.entries.length === 0,
    stale,
    text: `Index refreshed ${ageText(age)} ago: ${input.entries.length} skills from ${repos} repos.${tail}`,
  };
}

export function searchSkills(entries: readonly SkillEntry[], query: string, preferred: readonly string[], limit: number): SearchHit[] {
  return search(buildIndex(entries), query, { limit, preferredSources: preferred });
}

function isPreferred(repo: string, preferred: readonly string[]): boolean {
  const r = repo.toLowerCase();
  return preferred.some((p) => p.toLowerCase() === r);
}

export function formatSkillFind(query: string, hits: readonly SearchHit[], preferred: readonly string[], status: IndexStatus): string {
  if (hits.length === 0) return [`No skill matches "${oneLine(query, 80)}".`, status.text].join("\n");
  const lines: string[] = [`Skills for "${oneLine(query, 80)}" (${hits.length} shown):`];
  hits.forEach((h, i) => {
    const e = h.entry;
    lines.push(`${i + 1}. ${e.name} - ${oneLine(e.description, 160)}`);
    const bits = [`${e.sourceRepo} ${e.path}`];
    if (e.stars > 0) bits.push(`${e.stars} stars`);
    if (isPreferred(e.sourceRepo, preferred)) bits.push("preferred source");
    lines.push(`   ${bits.join(" | ")}`);
  });
  lines.push(status.text);
  lines.push("Install one with /skills-install <n>.");
  return lines.join("\n");
}

export function refreshText(report: RefreshReport, total: number, requests: number, budget: number): string {
  const why =
    report.stopped === "done"
      ? "all stale entries were refreshed"
      : report.stopped === "budget"
        ? "the request budget ran out"
        : report.stopped === "rate-limit"
          ? `GitHub rate limit${report.retryAt ? `, retry after ${report.retryAt}` : ""}`
          : "an error stopped the run";
  const lines = [
    `Skills refresh: ${why}.`,
    `Fetched ${report.skillsFetched} skills; ${report.skillsFresh} were already fresh; ${report.skillsInvalid} had no description.`,
    `Repos expanded: ${report.reposExpanded.length}; already fresh: ${report.reposFresh.length}; topic searches run: ${report.topicSearches}.`,
    `Requests used: ${requests} of ${budget}. Index now holds ${total} skills.`,
  ];
  for (const e of report.errors.slice(0, 5)) lines.push(`Error ${e.target}: ${oneLine(e.message, 200)}`);
  if (report.errors.length > 5) lines.push(`... ${report.errors.length - 5} more errors`);
  return lines.join("\n");
}

// ---------- MCP results

export function formatMcpFind(
  query: string,
  ranked: RankResult,
  info: { entries: number; error?: string; stale?: boolean },
): string {
  const label = query ? `for "${oneLine(query, 80)}"` : "(newest)";
  const lines: string[] = [];
  if (ranked.ranked.length === 0) {
    lines.push(`No MCP server ${label} passed the quality filter (${info.entries} read, ${ranked.rejected.length} hidden).`);
  } else {
    lines.push(`MCP servers ${label} (${ranked.ranked.length} shown, ${info.entries} read, ${ranked.rejected.length} hidden):`);
    ranked.ranked.forEach((s, i) => {
      lines.push(`${i + 1}. ${s.name} [${s.kind}] score ${s.score}`);
      const desc = [s.title, s.description].filter(Boolean).join(" - ");
      lines.push(`   ${oneLine(desc, 160)}`);
      lines.push(`   why: ${s.reasons.join("; ")}`);
      for (const r of s.risks) lines.push(`   risk: ${oneLine(r, 200)}`);
    });
  }
  if (info.stale) lines.push("The registry could not be reached; cached results are shown.");
  if (info.error) lines.push(`Registry: ${oneLine(info.error, 200)}`);
  for (const e of ranked.starErrors.slice(0, 2)) lines.push(`GitHub stars: ${oneLine(e, 160)}`);
  if (ranked.ranked.length > 0) lines.push("Add one with /mcp-add <n> [--project].");
  return lines.join("\n");
}

export function mcpSearchLines(ranked: readonly RankedServer[]): string[] {
  return ranked.map((s) => oneLine(`${s.name} | mcp ${s.kind} | ${s.description}`, CATALOG_LINE_MAX));
}

export function skillSearchLines(hits: readonly SearchHit[]): string[] {
  return hits.map((h) => oneLine(`${h.entry.name} | ${h.entry.sourceRepo}/${h.entry.path} | ${h.entry.description}`, CATALOG_LINE_MAX));
}

export function clampLimit(raw: unknown): number {
  const n = typeof raw === "number" && Number.isFinite(raw) ? Math.floor(raw) : DEFAULT_CATALOG_HITS;
  return Math.min(MAX_CATALOG_HITS, Math.max(1, n));
}

// The text the model gets back from catalog_search: a header and at most 8 lines of at most 160 characters each.
export function catalogSearchText(kind: "skill" | "mcp", query: string, lines: readonly string[], limit: number): string {
  const q = oneLine(query, 80);
  if (lines.length === 0) return oneLine(`No ${kind} match "${q}". Try other words.`, CATALOG_LINE_MAX);
  const shown = lines.slice(0, clampLimit(limit));
  const head = oneLine(`${kind} matches for "${q}": ${lines.length}, showing ${shown.length}.`, CATALOG_LINE_MAX);
  return [head, ...shown.map((l) => oneLine(l, CATALOG_LINE_MAX))].join("\n");
}

// ---------- install flow

export interface InstallInput {
  ref: SkillRef;
}

export type Submission = { kind: "submitted"; output: string } | { kind: "silent" } | { kind: "aborted" };

export interface AdaptRound {
  prompt: string;
  // 0 for the first ask, then 1 and 2 for repairs.
  round: number;
}

export interface InstallDeps {
  hasUI: boolean;
  skillsDir: string;
  // Each run stages into a new folder under this one.
  stagingBase: string;
  now: () => Date;
  fetchSkill: (ref: SkillRef) => Promise<FetchedSkill>;
  // Sends the prompt to the session model and resolves with its submission, or silent / aborted.
  askModel: (req: AdaptRound) => Promise<Submission>;
  stage: (input: StageInput) => Promise<Staged>;
  promote: (skillDir: string, skillsDir: string) => Promise<Promoted>;
  confirm: (title: string, message: string) => Promise<boolean>;
  progress?: (text: string) => void;
}

export type InstallOutcome =
  | { status: "blocked"; source: string; sha: string; findings: Finding[] }
  | { status: "gave-up"; attempts: number; errors: string[] }
  | { status: "aborted" }
  | { status: "failed"; message: string }
  | { status: "staged"; folderName: string; skillDir: string; skillsDir: string; summary: string }
  | { status: "declined"; folderName: string; skillDir: string; summary: string }
  | { status: "promoted"; folderName: string; target: string };

export function repairPrompt(errors: readonly string[]): string {
  const shown = errors.slice(0, 20).map((e) => `- ${oneLine(e, 300)}`);
  return [
    "The adapted files did not pass the checks:",
    ...shown,
    "",
    `Fix only these problems and keep the rest unchanged. Then call ${SUBMIT_TOOL} once more with the whole corrected reply as output.`,
  ].join("\n");
}

// One reply checked against the format and the source. Returns the parsed files, or the errors to repair.
export function checkSubmission(
  sub: Submission,
  folderName: string,
  original: readonly SkillFile[],
): { ok: true; value: ModelOutput } | { ok: false; errors: string[] } {
  if (sub.kind === "silent") {
    return { ok: false, errors: [`the turn ended without a ${SUBMIT_TOOL} call`] };
  }
  if (sub.kind !== "submitted") return { ok: false, errors: ["no submission"] };
  let parsed: ModelOutput;
  try {
    parsed = parseModelOutput(sub.output);
  } catch (err) {
    return { ok: false, errors: [errMsg(err)] };
  }
  const v = validateAdapted(parsed.files, { folderName, original });
  if (!v.ok) return { ok: false, errors: v.errors };
  return { ok: true, value: parsed };
}

// Runs the whole install. Nothing reaches the skills folder without a confirm from a UI.
// Order: fetch at the pinned SHA, scan the source (a block stops here, the model never sees it),
// ask the model to adapt (up to MAX_REPAIR_ROUNDS repairs), stage with provenance, show the summary,
// confirm, promote. Headless runs stop after staging.
export async function runInstall(input: InstallInput, deps: InstallDeps): Promise<InstallOutcome> {
  const say = deps.progress ?? (() => undefined);
  const label = `${input.ref.repo}/${input.ref.path}@${input.ref.ref}`;

  say(`Fetching ${label}`);
  let fetched: FetchedSkill;
  try {
    fetched = await deps.fetchSkill(input.ref);
  } catch (err) {
    return { status: "failed", message: errMsg(err) };
  }

  const source = scanFiles(fetched.files);
  if (source.verdict === "block") {
    return { status: "blocked", source: label, sha: fetched.sha, findings: source.findings };
  }

  const folderName = destinationName(fetched.path);
  if (folderName === "") return { status: "failed", message: `cannot name a skill folder from ${fetched.path}` };

  const first = `${buildAdaptPrompt({
    folderName,
    source: { repo: fetched.repo, path: fetched.path, sha: fetched.sha },
    files: fetched.files,
    findings: source.findings,
  })}\n\n${SUBMIT_HINT}`;

  let prompt = first;
  let adapted: ModelOutput | undefined;
  for (let round = 0; adapted === undefined; round++) {
    say(`Adapting ${folderName}, attempt ${round + 1} of ${MAX_REPAIR_ROUNDS + 1}`);
    const sub = await deps.askModel({ prompt, round });
    if (sub.kind === "aborted") return { status: "aborted" };
    const check = checkSubmission(sub, folderName, fetched.files);
    if (check.ok) {
      adapted = check.value;
      break;
    }
    if (round >= MAX_REPAIR_ROUNDS) return { status: "gave-up", attempts: round + 1, errors: check.errors };
    prompt = repairPrompt(check.errors);
  }

  let staged: Staged;
  try {
    const stamp = deps.now().getTime();
    staged = await deps.stage({
      stagingRoot: `${deps.stagingBase}/${folderName}-${fetched.sha.slice(0, 12)}-${stamp}`,
      folderName,
      files: adapted.files,
      original: fetched.files,
      source: {
        repo: fetched.repo,
        path: fetched.path,
        ref: fetched.ref,
        sha: fetched.sha,
        committedAt: fetched.committedAt,
        fetchedAt: fetched.fetchedAt,
        license: fetched.license,
      },
      now: deps.now,
    });
  } catch (err) {
    return { status: "failed", message: errMsg(err) };
  }

  const summary = installSummary({
    folderName,
    source: fetched,
    verdict: staged.provenance.scan.verdict,
    findings: staged.provenance.scan.findings,
    notes: adapted.notes,
    diff: diffFiles(fetched.files, adapted.files),
    skillDir: staged.skillDir,
    skillsDir: deps.skillsDir,
  });

  if (!deps.hasUI) {
    return { status: "staged", folderName, skillDir: staged.skillDir, skillsDir: deps.skillsDir, summary };
  }

  const ok = await deps.confirm(`Install skill ${folderName}?`, summary);
  if (!ok) return { status: "declined", folderName, skillDir: staged.skillDir, summary };

  try {
    const promoted = await deps.promote(staged.skillDir, deps.skillsDir);
    return { status: "promoted", folderName, target: promoted.target };
  } catch (err) {
    return { status: "failed", message: errMsg(err) };
  }
}

export interface SummaryInput {
  folderName: string;
  source: FetchedSkill;
  verdict: Verdict;
  findings: readonly Finding[];
  notes: readonly string[];
  diff: string;
  skillDir: string;
  skillsDir: string;
}

export function installSummary(p: SummaryInput): string {
  const s = p.source;
  const license = s.license.frontmatter ?? (s.license.files.length > 0 ? s.license.files.join(", ") : "none found");
  const lines = [
    `Skill: ${p.folderName} from ${s.repo} ${s.path}`,
    `Commit: ${s.sha} (committed ${s.committedAt || "unknown"})`,
    `Licence: ${license}`,
    `Scan of the adapted files: ${p.verdict}`,
  ];
  if (p.findings.length === 0) lines.push("Findings: none");
  for (const f of p.findings.slice(0, MAX_SHOWN_FINDINGS)) {
    const at = f.line ? `${f.file}:${f.line}` : f.file;
    lines.push(`- [${f.severity}] ${f.rule} at ${at}: ${f.message}. Text: ${f.excerpt}`);
  }
  if (p.findings.length > MAX_SHOWN_FINDINGS) lines.push(`... ${p.findings.length - MAX_SHOWN_FINDINGS} more findings`);
  if (p.notes.length > 0) {
    lines.push("Model notes:");
    for (const n of p.notes.slice(0, 20)) lines.push(`- ${oneLine(n, 240)}`);
  }
  lines.push("Changes from the original:", p.diff);
  lines.push(`Staged at ${p.skillDir}.`);
  lines.push(`Confirm to copy it to ${p.skillsDir}/${p.folderName}.`);
  return lines.join("\n");
}

export function describeOutcome(o: InstallOutcome): string {
  switch (o.status) {
    case "blocked": {
      const lines = [`Blocked: the scanner found a block-level issue in ${o.source} (commit ${o.sha.slice(0, 12)}). The model was not asked.`];
      for (const f of o.findings.filter((x) => x.severity === "block").slice(0, MAX_SHOWN_FINDINGS)) {
        lines.push(`- ${f.rule} at ${f.file}${f.line ? `:${f.line}` : ""}: ${f.message}. Text: ${f.excerpt}`);
      }
      return lines.join("\n");
    }
    case "gave-up":
      return [`Gave up after ${o.attempts} attempts. The last errors:`, ...o.errors.slice(0, 10).map((e) => `- ${oneLine(e, 300)}`)].join("\n");
    case "aborted":
      return "Install aborted. Nothing was staged or installed.";
    case "failed":
      return `Install failed: ${o.message}`;
    case "staged":
      return `${o.summary}\nHeadless run: staged only, nothing was copied. Staged copy: ${o.skillDir}`;
    case "declined":
      return `Not installed. The staged copy is kept at ${o.skillDir}; delete it when you no longer need it.`;
    case "promoted":
      return `Installed ${o.folderName} at ${o.target}. Run /reload so the skill is loaded.`;
  }
}

// ---------- compact diff

// Changed lines of two texts as "- old" and "+ new" lines. Equal head and tail are skipped. The middle is an LCS.
export function lineDiff(before: string, after: string): string[] {
  const a = before.split("\n");
  const b = after.split("\n");
  let head = 0;
  while (head < a.length && head < b.length && a[head] === b[head]) head++;
  let tail = 0;
  while (tail < a.length - head && tail < b.length - head && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail++;
  const x = a.slice(head, a.length - tail);
  const y = b.slice(head, b.length - tail);
  const n = x.length;
  const m = y.length;
  if (n * m > DIFF_CELLS) return [`- ${n} lines changed`, `+ ${m} lines changed`, "(too large for a line diff)"];

  const w = m + 1;
  const lcs = new Uint32Array((n + 1) * w);
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      lcs[i * w + j] = x[i] === y[j] ? lcs[(i + 1) * w + j + 1] + 1 : Math.max(lcs[(i + 1) * w + j], lcs[i * w + j + 1]);
    }
  }
  const out: string[] = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (x[i] === y[j]) {
      i++;
      j++;
    } else if (lcs[(i + 1) * w + j] >= lcs[i * w + j + 1]) {
      out.push(`- ${x[i++]}`);
    } else {
      out.push(`+ ${y[j++]}`);
    }
  }
  while (i < n) out.push(`- ${x[i++]}`);
  while (j < m) out.push(`+ ${y[j++]}`);
  return out;
}

export function diffFiles(before: readonly SkillFile[], after: readonly SkillFile[], maxLines = 120): string {
  const A = new Map(before.map((f) => [f.path, f.text]));
  const B = new Map(after.map((f) => [f.path, f.text]));
  const paths = [...new Set([...A.keys(), ...B.keys()])].sort();
  const lines: string[] = [];
  for (const p of paths) {
    const a = A.get(p);
    const b = B.get(p);
    if (a === b) continue;
    if (a === undefined) {
      lines.push(`added ${p}`);
    } else if (b === undefined) {
      lines.push(`removed ${p}`);
    } else {
      lines.push(`--- original ${p}`, `+++ adapted ${p}`, ...lineDiff(a, b));
    }
  }
  if (lines.length === 0) return "no changes";
  const cut = lines.slice(0, maxLines).map((l) => oneLine(l, 200));
  if (lines.length > maxLines) cut.push(`... ${lines.length - maxLines} more diff lines`);
  return cut.join("\n");
}

// ---------- MCP config merge

// Reads and writes one JSON file. Injected so the merge runs on a map in tests and on disk in index.ts.
export interface McpFileIO {
  // undefined when the file does not exist.
  read(file: string): string | undefined;
  write(file: string, text: string): void;
}

export interface McpAddResult {
  file: string;
  // Path of the copy of the previous file. Undefined when the file was created.
  backup?: string;
  servers: number;
}

const PI_SERVER_NAME = /^[A-Za-z0-9_-]+$/;

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

// Adds one server to mcpServers. Other keys and servers keep their order and values. A name that
// already exists is refused, and so is a file that is not valid JSON. Pi treats names that differ only
// in "-" and "_" as one server, so those clash too. The previous file is copied to <file>.bak before the new text is written.
export function addMcpServer(io: McpFileIO, file: string, name: string, server: PiServer): McpAddResult {
  if (!PI_SERVER_NAME.test(name)) throw new Error(`server name ${JSON.stringify(name)} must use only letters, digits, "_" and "-"`);
  const before = io.read(file);
  let root: Record<string, unknown> = {};
  if (before !== undefined) {
    let parsed: unknown;
    try {
      parsed = JSON.parse(before);
    } catch {
      throw new Error(`${file} is not valid JSON; it was not changed`);
    }
    if (!isRecord(parsed)) throw new Error(`${file} must hold a JSON object; it was not changed`);
    root = parsed;
  }
  const existing = root.mcpServers ?? {};
  if (!isRecord(existing)) throw new Error(`mcpServers in ${file} must be an object; it was not changed`);
  const key = name.replace(/_/g, "-");
  const clash = Object.keys(existing).find((k) => k.replace(/_/g, "-") === key);
  if (clash !== undefined) throw new Error(`${file} already has server ${clash}; it was not changed`);

  const next = { ...root, mcpServers: { ...existing, [name]: server } };
  if (before !== undefined) io.write(`${file}.bak`, before);
  io.write(file, `${JSON.stringify(next, null, 2)}\n`);
  return { file, backup: before === undefined ? undefined : `${file}.bak`, servers: Object.keys(next.mcpServers).length };
}

// Text shown before the confirm. It lists the placeholders the entry reads and never asks for a value.
export function mcpAddPreview(conv: ConvertedServer, file: string): string {
  const lines = [`Server: ${conv.name} (${conv.kind})`, "Entry:", JSON.stringify({ [conv.name]: conv.server }, null, 2)];
  if (conv.required.length > 0) {
    lines.push("Required environment variables (the entry uses ${NAME}; Pi reads the value from your environment at start):");
    for (const p of conv.required) lines.push(`  ${p.name}${p.secret ? " (secret)" : ""}${p.description ? ` - ${oneLine(p.description, 120)}` : ""}`);
  }
  if (conv.optional.length > 0) {
    lines.push("Optional, not in the entry:");
    for (const p of conv.optional) lines.push(`  ${p.name}`);
  }
  lines.push("Secrets are never asked for or written. Keep their values in your environment or your secret store.");
  for (const r of conv.risks) lines.push(`Risk: ${oneLine(r, 240)}`);
  lines.push(`Writes this one entry to ${file}. The previous file is kept as a .bak copy. Run /reload afterwards.`);
  return lines.join("\n");
}
