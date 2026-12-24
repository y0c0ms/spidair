// discover: find and install skills and MCP servers. Logic lives in flow.ts. This file wires it to Pi.
// Commands: /skills-find, /skills-refresh, /skills-install, /mcp-find, /mcp-add.
// catalog_search (search only) is registered by the first discover command, or at startup when discover.tool is true.
// The adapt tool skill_adapt_submit exists only during an install.
// Pi API used (node_modules/@earendil-works/pi-coding-agent/docs/):
//   pi.registerCommand ("pi.registerCommand(name, options)"). pi.registerTool ("pi.registerTool(definition)").
//     Tool Exposure: exposure "hidden" withdraws a tool. Tools cannot be unregistered.
//   pi.sendUserMessage ("pi.sendUserMessage(content, options?)"). deliverAs "followUp" is used while the agent streams.
//   pi.on("agent_settled") ("#### agent_start / agent_end / agent_before_settle / agent_settled"). It is the idle boundary.
//   pi.appendEntry and pi.registerEntryRenderer ("pi.appendEntry(customType, data?)"). Result text shows in the transcript.
//     Custom entries stay out of LLM context.
//   ctx.ui.confirm and ctx.ui.notify ("### Dialogs"). Also ctx.hasUI, ctx.isIdle() and ctx.cwd ("ExtensionContext").
//   getAgentDir and CONFIG_DIR_NAME are exported by pi-coding-agent. docs/mcp.md: user servers live in <agent-dir>/mcp.json.
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { StringEnum } from "@earendil-works/pi-ai";
import { CONFIG_DIR_NAME, getAgentDir } from "@earendil-works/pi-coding-agent";
import type { ExtensionAPI, ExtensionCommandContext } from "@earendil-works/pi-coding-agent";
import { Text } from "@earendil-works/pi-tui";
import { Type } from "typebox";
import { loadConfig } from "../_shared/config.ts";
import { fetchSkill as fetchSkillAt } from "./install/fetch.ts";
import type { FetchedSkill, SkillRef } from "./install/fetch.ts";
import { promote, stageSkill } from "./install/stage.ts";
import { loadMcpConfig, searchRegistry } from "./mcp/registry.ts";
import { rankServers } from "./mcp/rank.ts";
import { repoStats } from "./mcp/stars.ts";
import { convertEntry } from "./mcp/convert.ts";
import type { RankedServer } from "./mcp/types.ts";
import {
  addMcpServer,
  catalogSearchText,
  clampLimit,
  describeOutcome,
  errMsg,
  formatMcpFind,
  formatSkillFind,
  indexStatus,
  MAX_CATALOG_HITS,
  mcpAddPreview,
  mcpSearchLines,
  oneLine,
  parseMcpAddArgs,
  parseRefreshArgs,
  parseSkillRef,
  pickNumbered,
  refreshText,
  runInstall,
  searchSkills,
  skillSearchLines,
  SUBMIT_TOOL,
} from "./flow.ts";
import type { AdaptRound, McpFileIO, Submission } from "./flow.ts";
import { SkillCatalog, loadSkillsConfig } from "./skills/catalog.ts";
import { RequestBudget, sourcesFromEnv } from "./skills/sources.ts";
import type { SkillEntry } from "./skills/types.ts";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const CATALOG_TOOL = "catalog_search";
const RESULT_ENTRY = "discover-result";
const INDEX_TTL_DAYS = 7;
const DAY_MS = 86_400_000;
const DEFAULT_INSTALL = { skillsDir: "skills" };
const FIND_LIMIT = 10;

export interface DiscoverDeps {
  // Default: Pi's agent dir, the same directory the launcher sets (config/mcp.json and the discover cache live here).
  agentDir?: string;
  // Default: install.skillsDir from the config, resolved against the spidair repo root.
  skillsDir?: string;
  now?: () => number;
  fetchSkill?: (ref: SkillRef) => Promise<FetchedSkill>;
}

interface Pending {
  resolve: (s: Submission) => void;
}

interface State {
  lastSkills: SkillEntry[];
  lastMcp: RankedServer[];
  installing: boolean;
  refreshing: boolean;
  pending?: Pending;
}

// The launcher loads this default export.
export default function discover(pi: ExtensionAPI): void {
  discoverExtension(pi, {});
}

export function discoverExtension(pi: ExtensionAPI, deps: DiscoverDeps = {}): void {
  const agentDir = deps.agentDir ?? getAgentDir();
  const cacheDir = join(agentDir, "discover");
  const mcpCache = join(cacheDir, "mcp");
  const now = deps.now ?? Date.now;
  const state: State = { lastSkills: [], lastMcp: [], installing: false, refreshing: false };

  pi.registerEntryRenderer(RESULT_ENTRY, (entry) => new Text(resultText(entry.data), 1, 0));

  const show = (ctx: ExtensionCommandContext, text: string): void => {
    if (!ctx.hasUI) {
      process.stdout.write(`${text}\n`);
      return;
    }
    pi.appendEntry(RESULT_ENTRY, { text });
  };

  const openCatalog = (ttlDays = INDEX_TTL_DAYS): SkillCatalog => new SkillCatalog({ dir: cacheDir, ttlDays, now });

  async function findServers(query: string, starLookups: number) {
    const cfg = loadMcpConfig();
    const res = await searchRegistry({
      baseUrl: cfg.registryUrl,
      search: query || undefined,
      pageSize: cfg.pageSize,
      maxRequests: cfg.maxRequests,
      maxEntries: cfg.maxEntries,
      cacheDir: mcpCache,
      cacheTtlMs: cfg.cacheTtlHours * 3_600_000,
      timeoutMs: cfg.timeoutMs,
      now,
    });
    const ranked = await rankServers(res.entries, {
      query,
      topN: cfg.topN,
      requireRepository: cfg.requireRepository,
      starLookups,
      now: now(),
      stars: (owner, repo) => repoStats(owner, repo, { cacheDir: mcpCache, timeoutMs: cfg.timeoutMs, now }),
    });
    return { res, ranked };
  }

  // ---------- model tool: search only

  async function catalogSearch(params: { kind: "skill" | "mcp"; query: string; limit?: number }): Promise<string> {
    const limit = clampLimit(params.limit);
    if (params.kind === "skill") {
      const cat = openCatalog();
      await cat.load();
      if (cat.entries().length === 0) return "The skills index is empty. Ask the user to run /skills-refresh.";
      const hits = searchSkills(cat.entries(), params.query, loadSkillsConfig().preferredSources, MAX_CATALOG_HITS);
      return catalogSearchText("skill", params.query, skillSearchLines(hits), limit);
    }
    try {
      // No GitHub star lookups from the model: only the registry, cached and budgeted by the MCP config.
      const found = await findServers(params.query, 0);
      return catalogSearchText("mcp", params.query, mcpSearchLines(found.ranked.ranked), limit);
    } catch (err) {
      return oneLine(`MCP registry unavailable: ${errMsg(err)}`, 160);
    }
  }

  // Registered on the first discover command, or at startup when discover.tool is true. Tools cannot be unregistered,
  // so a session that never runs a discover command pays nothing for it.
  let catalogRegistered = false;
  const registerCatalogTool = (): void => {
    if (catalogRegistered) return;
    catalogRegistered = true;
    pi.registerTool({
      name: CATALOG_TOOL,
      label: "Catalog search",
      description: "Search the local skills index or the MCP registry for a skill or MCP server. Returns up to 8 short matches. Installs nothing.",
      parameters: Type.Object({
        kind: StringEnum(["skill", "mcp"] as const, { description: "skill or mcp" }),
        query: Type.String({ maxLength: 200, description: "Keywords" }),
        limit: Type.Optional(Type.Integer({ minimum: 1, maximum: MAX_CATALOG_HITS })),
      }),
      async execute(_id, params) {
        const kind = params.kind === "mcp" ? "mcp" : "skill";
        return textResult(await catalogSearch({ kind, query: params.query, limit: params.limit }));
      },
    });
  };
  if (loadConfig<{ tool?: boolean }>("discover", {}).tool === true) registerCatalogTool();

  // ---------- skills

  async function skillsFind(args: string, ctx: ExtensionCommandContext): Promise<void> {
    const query = args.trim();
    if (query === "") return show(ctx, "Usage: /skills-find <query>");
    const cat = openCatalog();
    await cat.load();
    const cfg = loadSkillsConfig();
    const hits = searchSkills(cat.entries(), query, cfg.preferredSources, FIND_LIMIT);
    state.lastSkills = hits.map((h) => h.entry);
    const status = indexStatus({ entries: cat.entries(), repos: cat.repoRecords(), now: now(), ttlMs: INDEX_TTL_DAYS * DAY_MS });
    show(ctx, formatSkillFind(query, hits, cfg.preferredSources, status));
  }

  async function skillsRefresh(args: string, ctx: ExtensionCommandContext): Promise<void> {
    if (state.refreshing) return show(ctx, "A refresh is already running.");
    const { force, query } = parseRefreshArgs(args);
    const cfg = loadSkillsConfig();
    const cat = openCatalog(force ? 0 : INDEX_TTL_DAYS);
    await cat.load();
    state.refreshing = true;
    try {
      const sources = sourcesFromEnv({
        budget: new RequestBudget(cfg.requestBudget),
        ignoreDirs: cfg.ignoreDirs,
        apiReserve: cfg.apiReserve,
        now,
      });
      const report = await cat.refresh(sources, cfg);
      const lines: string[] = [];
      if (query) {
        try {
          const found = await cat.searchSkillsMp(sources, query, { limit: 30 });
          lines.push(`SkillsMP: stored ${found.length} results for "${oneLine(query, 80)}".`);
        } catch (err) {
          lines.push(`SkillsMP: ${oneLine(errMsg(err), 200)}`);
        }
      }
      lines.unshift(refreshText(report, cat.entries().length, sources.requests, cfg.requestBudget));
      show(ctx, lines.join("\n"));
    } finally {
      state.refreshing = false;
    }
  }

  // The adapt tool is registered for one install and withdrawn after it. Until then it costs no tokens.
  function submitTool(active: boolean) {
    return {
      name: SUBMIT_TOOL,
      label: "Submit adapted skill",
      description: active
        ? "Submit the adapted skill for the install in progress. Pass the whole reply as output."
        : "Not active: no skill install is running.",
      parameters: Type.Object({ output: Type.String({ description: "The whole reply: FILE blocks and the NOTES block." }) }),
      exposure: active ? ("direct" as const) : ("hidden" as const),
      async execute(_id: string, params: { output: string }) {
        const waiting = state.pending;
        if (!waiting) return textResult("No skill install is waiting for a reply.");
        state.pending = undefined;
        waiting.resolve({ kind: "submitted", output: params.output });
        return textResult("Received. The harness checks the files now.");
      },
    };
  }

  // Sends one prompt to the session model. The reply comes back through skill_adapt_submit, or as silent / aborted at idle.
  function askModel(req: AdaptRound, ctx: ExtensionCommandContext): Promise<Submission> {
    const { promise, resolve } = Promise.withResolvers<Submission>();
    state.pending = { resolve };
    pi.sendUserMessage(req.prompt, ctx.isIdle() ? undefined : { deliverAs: "followUp" });
    return promise;
  }

  pi.on("agent_settled", (event) => {
    const waiting = state.pending;
    if (!waiting) return;
    state.pending = undefined;
    waiting.resolve({ kind: event.aborted ? "aborted" : "silent" });
  });

  async function skillsInstall(args: string, ctx: ExtensionCommandContext): Promise<void> {
    if (state.installing) return show(ctx, "An install is already running.");
    const parsed = parseSkillRef(args, state.lastSkills);
    if (!parsed.ok) return show(ctx, parsed.reason);
    state.installing = true;
    pi.registerTool(submitTool(true));
    try {
      const outcome = await runInstall(
        { ref: parsed.ref },
        {
          hasUI: ctx.hasUI,
          skillsDir: resolve(ROOT, deps.skillsDir ?? loadInstallConfig().skillsDir),
          stagingBase: join(cacheDir, "staging"),
          now: () => new Date(now()),
          fetchSkill: deps.fetchSkill ?? fetchSkillAt,
          askModel: (req) => askModel(req, ctx),
          stage: stageSkill,
          promote,
          confirm: (title, message) => ctx.ui.confirm(title, message),
          progress: ctx.hasUI ? (text) => ctx.ui.notify(text, "info") : undefined,
        },
      );
      show(ctx, describeOutcome(outcome));
    } finally {
      state.installing = false;
      state.pending = undefined;
      pi.registerTool(submitTool(false));
    }
  }

  // ---------- MCP

  async function mcpFind(args: string, ctx: ExtensionCommandContext): Promise<void> {
    const query = args.trim();
    const found = await findServers(query, loadMcpConfig().starLookups);
    state.lastMcp = found.ranked.ranked;
    show(
      ctx,
      formatMcpFind(query, found.ranked, { entries: found.res.entries.length, error: found.res.error, stale: found.res.stale }),
    );
  }

  async function mcpAdd(args: string, ctx: ExtensionCommandContext): Promise<void> {
    const parsed = parseMcpAddArgs(args);
    if (!parsed.ok) return show(ctx, parsed.reason);
    const picked = pickNumbered(state.lastMcp, String(parsed.index));
    if (!picked.ok) return show(ctx, `${picked.reason}. Run /mcp-find first.`);
    const conv = convertEntry(picked.item.entry);
    if (!conv.ok) return show(ctx, `Cannot add ${picked.item.name}: ${conv.reason}`);

    const file = parsed.project ? join(ctx.cwd, CONFIG_DIR_NAME, "mcp.json") : join(agentDir, "mcp.json");
    const preview = mcpAddPreview(conv.value, file);
    if (!ctx.hasUI) return show(ctx, `${preview}\nNothing written: adding needs a confirm in the TUI.`);
    const ok = await ctx.ui.confirm(`Add MCP server ${conv.value.name}?`, preview);
    if (!ok) return show(ctx, "Not added.");
    try {
      const done = addMcpServer(diskMcpIO, file, conv.value.name, conv.value.server);
      const bak = done.backup ? ` The previous file is kept at ${done.backup}.` : "";
      show(ctx, `Added ${conv.value.name} to ${file}.${bak} Run /reload, then check it with /mcp.`);
    } catch (err) {
      show(ctx, `Not added: ${errMsg(err)}`);
    }
  }

  // ---------- commands

  const command = (work: (args: string, ctx: ExtensionCommandContext) => Promise<void>) => async (args: string, ctx: ExtensionCommandContext) => {
    registerCatalogTool();
    try {
      await work(args, ctx);
    } catch (err) {
      show(ctx, `discover: ${oneLine(errMsg(err), 300)}`);
    }
  };

  pi.registerCommand("skills-find", {
    description: "Search the local skills index: /skills-find <query>",
    handler: command(skillsFind),
  });
  pi.registerCommand("skills-refresh", {
    description: "Refresh the skills index within the request budget: /skills-refresh [--force] [SkillsMP query]",
    handler: command(skillsRefresh),
  });
  pi.registerCommand("skills-install", {
    description: "Fetch, adapt, scan and install a skill: /skills-install <n> or owner/repo/path@ref",
    handler: command(skillsInstall),
  });
  pi.registerCommand("mcp-find", {
    description: "Search the MCP registry: /mcp-find [query]",
    handler: command(mcpFind),
  });
  pi.registerCommand("mcp-add", {
    description: "Add one MCP server from the last /mcp-find list: /mcp-add <n> [--project]",
    handler: command(mcpAdd),
  });
}

function loadInstallConfig(): typeof DEFAULT_INSTALL {
  return { ...DEFAULT_INSTALL, ...loadConfig<{ install?: Partial<typeof DEFAULT_INSTALL> }>("discover", {}).install };
}

function textResult(text: string) {
  return { content: [{ type: "text" as const, text }], details: {} };
}

function resultText(data: unknown): string {
  return typeof data === "object" && data !== null && "text" in data && typeof data.text === "string" ? data.text : "";
}

// Writes mcp.json without a partial file: the new text goes to a temp file, then replaces the old one.
const diskMcpIO: McpFileIO = {
  read: (file) => (existsSync(file) ? readFileSync(file, "utf8") : undefined),
  write: (file, text) => {
    mkdirSync(dirname(file), { recursive: true });
    const tmp = `${file}.${process.pid}.tmp`;
    writeFileSync(tmp, text, { mode: 0o600 });
    renameSync(tmp, file);
  },
};
