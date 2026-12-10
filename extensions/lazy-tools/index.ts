// lazy-tools: keeps the dormant tool bundles out of the request until a prompt names them or the model loads one.
//
// Window rule. The active set changes only inside a window: the first prompt of a session, and the first prompt after
// a compaction. Pi's cache keys on the tool list, so a change between two ordinary turns would rewrite the prefix.
// Inside the window the set is built from that prompt's trigger phrases and from the bundles enable_tools loaded
// earlier on this branch. Pi's built-in tool_search stays active as a fallback for deferred tools.
//
// Cache rule for enable_tools. It is the one change outside the window, and it runs only on an explicit model call.
// A call that adds a tool changes the list once, so the next request rewrites the cached prefix once. A repeat call
// for a bundle already loaded changes nothing. Each load is a custom session entry, which never reaches the model, so
// a compaction, a resume, or a fork on the same branch keeps the bundle.
//
// Dispatcher mode (dispatch.ts). A model without native mid-conversation tool changes cannot take a tool added
// mid-session, so a bundle loaded in the session is not declared. Its tools stay active, so ctx.executeTool can run them,
// and prepareLoadout's hiddenDeclarations keeps them out of the request and the system prompt. The model reaches them
// through use_tool, and the announcement goes into the result that loaded them. A compaction declares loaded bundles
// as on every other model.
//
// Pi APIs (node_modules/@earendil-works/pi-coding-agent/docs/extensions.md): before_agent_start may call
// pi.setActiveTools() and return a message; session_start and session_compact mark the window; pi.appendEntry() stores
// each load; createToolSearchExtension registers the built-in tool_search as an inactive tool.
import { StringEnum } from "@earendil-works/pi-ai";
import {
  createToolSearchExtension,
  type ExtensionAPI,
  type ExtensionToolContext,
  type ToolDefinition,
  type ToolInfo,
} from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import { loadConfig } from "../_shared/config.ts";
import { registerSettingRows } from "../_shared/settings-page.ts";
import {
  announcement,
  argumentProblems,
  invalidArgumentsMessage,
  prepareUseToolArguments,
  toolArguments,
  unknownToolMessage,
  usesNativeToolChanges,
  USE_TOOL,
  USE_TOOL_DESCRIPTION,
  USE_TOOL_PARAMETERS,
  type UseToolInput,
} from "./dispatch.ts";
import { lazyToolRows } from "./settings.ts";
import { BUNDLES, COMPACTION_BUNDLES, DORMANT_TOOLS, MCP_TOOL_PREFIX, matchBundles, nextActiveSet, toolsFor, type Bundle } from "./triggers.ts";

// nativeToolChanges: off by default. On a model that supports mid-conversation tool changes, Pi declares a new tool
// in a tool_addition block only when the first system message carries the initial tools; otherwise it re-sends the
// whole tool list and the prompt cache is rewritten (spidair#24: 433k tokens on claude-opus-5-5 after a compaction).
// The dispatcher (use_tool) never changes the declared list, so it is the default on every model.
export const DEFAULTS = { enabled: true, nativeToolChanges: false };
export const PROFILE_ENV = "SPIDAIR_PROFILE";
export const TOOL_SEARCH = "tool_search";
export const ENABLE_TOOL = "enable_tools";
export const ENABLE_ENTRY = "lazy-tools.enable";
/** Custom entry for the tools tool_search loaded in dispatcher mode, so a resumed branch keeps them withheld. */
export const DISPATCH_ENTRY = "lazy-tools.dispatch";
/** customType of the message that announces the tools a prompt loaded in dispatcher mode. */
const ANNOUNCE_MESSAGE = "lazy-tools";
/** The proxy tool of the mcp bundle. Its being allowed means the mcp bundle is active. */
const MCP_BUNDLE_TOOL = "mcp";
export interface BranchEntry {
  type: string;
  customType?: string;
  data?: unknown;
}

/** The bundle ids that enable_tools loaded on this branch. */
function loadedOnBranch(entries: readonly BranchEntry[]): Set<string> {
  const ids = new Set<string>();
  for (const entry of entries) {
    if (entry.type !== "custom" || entry.customType !== ENABLE_ENTRY) continue;
    const bundle = (entry.data as { bundle?: unknown } | undefined)?.bundle;
    if (typeof bundle === "string") ids.add(bundle);
  }
  return ids;
}

/** The tool names tool_search loaded on this branch in dispatcher mode. */
function dispatchedOnBranch(entries: readonly BranchEntry[]): Set<string> {
  const names = new Set<string>();
  for (const entry of entries) {
    if (entry.type !== "custom" || entry.customType !== DISPATCH_ENTRY) continue;
    const tools = (entry.data as { tools?: unknown } | undefined)?.tools;
    if (Array.isArray(tools)) for (const name of tools) if (typeof name === "string") names.add(name);
  }
  return names;
}

/** The installed tools of the given bundles: their names, and every mcp__ tool when the mcp bundle is among them. */
function bundleTools(bundles: readonly Bundle[], tools: readonly ToolInfo[]): ToolInfo[] {
  const names = new Set(toolsFor(bundles));
  const mcp = bundles.some((bundle) => bundle.id === MCP_BUNDLE_TOOL);
  return tools.filter((tool) => names.has(tool.name) || (mcp && tool.name.startsWith(MCP_TOOL_PREFIX)));
}

function textOf(content: readonly { type: string; text?: string }[]): string {
  return content.map((part) => (part.type === "text" ? (part.text ?? "") : "")).join("\n").trim();
}

export function install(pi: ExtensionAPI, env: Record<string, string | undefined> = process.env): void {
  // The headless profile never loads this extension (config/profiles.json lists its extensions). The check
  // is a second guard for runs that set the profile by env only.
  if (env[PROFILE_ENV] === "headless") return;

  // The toggle is read at session start. A mid-session change applies from the next session, so the set stays put.
  let enabled = DEFAULTS.enabled;
  let nativeToolChanges = DEFAULTS.nativeToolChanges;
  let saved = DEFAULTS.enabled;
  let window = true;
  let allowed = new Set<string>();
  let loaded = new Set<string>();
  // Set at each window from the model: true when the model has no native tool changes (see dispatch.ts).
  let dispatcher = false;
  // The window that follows a compaction is the one where loaded bundles join the declared tools.
  let afterCompaction = false;
  // Tools use_tool may run in dispatcher mode: the tools of the loaded bundles and of tool_search's loads.
  let dispatched = new Set<string>();

  /**
   * A tool the request leaves out in dispatcher mode: a dispatched tool that is not declared, and every mcp__ tool until
   * the mcp bundle is declared. Pi keeps it active, so use_tool can run it through ctx.executeTool.
   */
  const withheld = (name: string): boolean => {
    if (!dispatcher) return false;
    if (name.startsWith(MCP_TOOL_PREFIX)) return !allowed.has(MCP_BUNDLE_TOOL);
    return dispatched.has(name) && !allowed.has(name);
  };
  /** A tool use_tool may run: dispatched, or an mcp__ tool once the mcp bundle is loaded. */
  const loadable = (name: string): boolean =>
    dispatched.has(name) || (name.startsWith(MCP_TOOL_PREFIX) && loaded.has(MCP_BUNDLE_TOOL));
  /**
   * A tool its package lets only the model call (exposure "model-only": pi-subagents' subagent, so a delegation is
   * always the model's own decision). Pi refuses it in a nested call (ctx.executeTool), so use_tool can never run it:
   * in dispatcher mode such a tool is declared when its bundle loads, instead of being dispatched.
   */
  const modelOnly = (name: string): boolean => pi.getAllTools().some((tool) => tool.name === name && (tool as { exposure?: string }).exposure === "model-only");

  // tool_search loads its matches through the tool set it is given. In dispatcher mode the matches are recorded as
  // dispatched, so they stay withheld, and the result announces them. Only the members tool_search uses are provided.
  const toolSearchHost = {
    getAllTools: () => pi.getAllTools(),
    getActiveTools: () => pi.getActiveTools(),
    setActiveTools(names: string[]) {
      if (dispatcher) {
        const active = new Set(pi.getActiveTools());
        const added = names.filter((name) => !active.has(name));
        if (added.length > 0) {
          for (const name of added) dispatched.add(name);
          pi.appendEntry(DISPATCH_ENTRY, { tools: added });
        }
      }
      pi.setActiveTools(names);
    },
    registerTool(definition: ToolDefinition) {
      pi.registerTool({
        ...definition,
        async execute(toolCallId, params, signal, onUpdate, ctx) {
          const result = await definition.execute(toolCallId, params, signal, onUpdate, ctx);
          const found = (result.details as { loaded?: string[] } | undefined)?.loaded ?? [];
          if (!dispatcher || found.length === 0) return result;
          const tools = pi.getAllTools().filter((tool) => found.includes(tool.name));
          return { content: [{ type: "text" as const, text: announcement(tools) }], details: result.details };
        },
      });
    },
  };
  createToolSearchExtension()(toolSearchHost as unknown as ExtensionAPI);

  // Registered inactive. The window activates it only while the toggle is on, so the off setting declares no extra tool.
  pi.registerTool({
    name: ENABLE_TOOL,
    label: ENABLE_TOOL,
    description:
      "Load a dormant tool bundle for this session (e.g. subagent, web, mcp, vcc_recall, describe_image).",
    parameters: Type.Object({ bundle: StringEnum(BUNDLES.map((b) => b.id), { description: "Bundle to load" }) }),
    defaultActive: false,
    async execute(_toolCallId: string, params: { bundle: string }) {
      const bundle = BUNDLES.find((b) => b.id === params.bundle);
      if (bundle === undefined) throw new Error(`unknown bundle "${params.bundle}"`);
      const tools = pi.getAllTools();
      const installed = new Set(tools.map((tool) => tool.name));
      const names = bundle.tools.filter((name) => installed.has(name));
      if (!loaded.has(bundle.id)) {
        loaded.add(bundle.id);
        pi.appendEntry(ENABLE_ENTRY, { bundle: bundle.id });
      }
      const active = pi.getActiveTools();
      if (dispatcher) {
        // Not declared: the tools become loadable through use_tool, and stay active so use_tool can run them. The
        // bundle's model-only tools are declared instead (one tool-list change), since use_tool cannot run them.
        const direct = names.filter(modelOnly);
        const viaUseTool = names.filter((name) => !direct.includes(name));
        const added = viaUseTool.filter((name) => !dispatched.has(name));
        for (const name of viaUseTool) dispatched.add(name);
        const declared = direct.filter((name) => !allowed.has(name));
        for (const name of direct) allowed.add(name);
        const missing = names.filter((name) => !active.includes(name));
        if (added.length > 0 || missing.length > 0 || declared.length > 0) pi.setActiveTools([...active, ...missing]);
        const announced = bundleTools([bundle], tools).filter((tool) => !direct.includes(tool.name));
        const parts = [];
        if (announced.length > 0) parts.push(announcement(announced));
        if (direct.length > 0) parts.push(`Declared as tools from your next call (call them directly, not through use_tool): ${direct.join(", ")}.`);
        const text = parts.length === 0 ? `No tool of the ${bundle.id} bundle is installed.` : parts.join("\n\n");
        return { content: [{ type: "text" as const, text }], details: { bundle: bundle.id, tools: names } };
      }
      for (const name of names) allowed.add(name);
      const missing = names.filter((name) => !active.includes(name));
      if (missing.length > 0) pi.setActiveTools([...active, ...missing]);
      const text =
        names.length === 0
          ? `No tool of the ${bundle.id} bundle is installed.`
          : `Loaded the ${bundle.id} bundle: ${names.join(", ")}. They are declared from your next call.`;
      return { content: [{ type: "text" as const, text }], details: { bundle: bundle.id, tools: names } };
    },
  });

  // Dispatcher mode only: the one tool a model without native tool changes calls to run a loaded tool. Registered
  // inactive, and declared from the first request of a dispatcher-mode window.
  pi.registerTool({
    name: USE_TOOL,
    label: USE_TOOL,
    description: USE_TOOL_DESCRIPTION,
    parameters: USE_TOOL_PARAMETERS,
    defaultActive: false,
    // Withholds the declarations of the loaded tools that are not declared (see withheld).
    prepareLoadout: (loadout) => ({ hiddenDeclarations: loadout.declared.map((tool) => tool.name).filter(withheld) }),
    prepareArguments: prepareUseToolArguments,
    async execute(_toolCallId, params: UseToolInput, signal, onUpdate, ctx: ExtensionToolContext) {
      const loadedNow = pi.getAllTools().filter((tool) => loadable(tool.name));
      const tool = loadedNow.find((candidate) => candidate.name === params.name);
      if (tool === undefined && modelOnly(params.name)) {
        throw new Error(`${params.name} can only be called directly by you, not through ${USE_TOOL}. Load its bundle with enable_tools, then call ${params.name} by name.`);
      }
      if (tool === undefined) throw new Error(unknownToolMessage(params.name, loadedNow.map((candidate) => candidate.name)));
      const args = toolArguments(params.arguments);
      const problems = argumentProblems(tool.parameters, args);
      if (problems.length > 0) throw new Error(invalidArgumentsMessage(tool, problems));
      // ctx.executeTool runs the tool through the session's hooks and permission checks, as a model-issued call would.
      const outcome = await ctx.executeTool(tool.name, args, { signal, onUpdate });
      if (outcome.isError) throw new Error(textOf(outcome.result.content) || `${tool.name} failed`);
      return outcome.result;
    },
  });

  pi.on("session_start", (_event, ctx) => {
    const cfg = loadConfig("lazyTools", DEFAULTS);
    enabled = cfg.enabled === true;
    nativeToolChanges = cfg.nativeToolChanges === true;
    saved = enabled;
    window = true;
    allowed = new Set();
    afterCompaction = false;
    dispatched = new Set();
    if (!enabled) return;
    // A resumed session restores its recorded tools, and Pi also activates every extension tool the branch never
    // mentioned (pi-vcc's vcc_recall is registered active). Those were never declared, so the first request listed
    // them in the system prompt and the first prompt then removed them: a full cache bust on every restart
    // (docs/CACHE-BUSTS.md F1). Drop the dormant tools the branch did not load before any request is built.
    const branch = ctx?.sessionManager?.getBranch?.() ?? [];
    const loadedIds = loadedOnBranch(branch);
    const kept = new Set([...toolsFor(BUNDLES.filter((b) => loadedIds.has(b.id))), ...dispatchedOnBranch(branch)]);
    const active = pi.getActiveTools();
    // mcp__ tools stay: enable_tools("mcp") cannot re-add them (they are not in a bundle list), and the request filter
    // below already keeps them out of the payload unless the mcp bundle is on.
    const next = active.filter((name) => !DORMANT_TOOLS.includes(name) || kept.has(name));
    if (next.length !== active.length) pi.setActiveTools(next);
  });

  // Compaction rewrites the cached prefix anyway, so it is the one point where the set may shrink again.
  pi.on("session_compact", () => {
    window = true;
    allowed = new Set();
    afterCompaction = true;
  });
  pi.on("before_agent_start", (event, ctx) => {
    if (!enabled) return undefined;
    const dispatch = !(nativeToolChanges && usesNativeToolChanges(ctx.model));
    if (dispatch !== dispatcher) {
      // A model switch changes the cache anyway, so the tool set of the new model is set from this prompt.
      dispatcher = dispatch;
      window = true;
    }
    if (!window) return undefined;
    window = false;
    // In dispatcher mode a loaded bundle is declared only after a compaction; any other window only withholds it.
    const compacted = afterCompaction;
    const declareNow = !dispatcher || compacted;
    afterCompaction = false;
    // The workspace brief appends file names after the user's words. Only the user's own text may activate a tool.
    const prompt = event.messageType === "user" ? event.prompt.split("<workspace>")[0] : "";
    const branch = ctx.sessionManager.getBranch();
    loaded = loadedOnBranch(branch);
    // The summary a compaction writes tells the model to call vcc_recall, so the first request after it declares the
    // bundle: a model that never loads a dormant bundle by itself answered from the summary alone (haiku, compaction
    // benchmark). The compaction rewrites the prefix anyway, so this costs no extra cache write. Recorded for the branch
    // as enable_tools records a load, so a resume keeps it.
    if (compacted) {
      for (const id of COMPACTION_BUNDLES) {
        if (loaded.has(id) || !BUNDLES.some((bundle) => bundle.id === id)) continue;
        loaded.add(id);
        pi.appendEntry(ENABLE_ENTRY, { bundle: id });
      }
    }
    // omp rule: a vision model reads pasted images inline, so the describe bundle is only for text-only models.
    // Activating it mid-session changes the tool list and rewrites the whole prompt cache (about 80k tokens).
    const canSeeImages = ctx.model?.input?.includes("image") === true;
    const usable = canSeeImages ? BUNDLES.filter((b) => b.id !== "describe_image") : BUNDLES;
    const matched = matchBundles(prompt, usable);
    // Dispatcher mode: a bundle the prompt names is loaded for the branch, as enable_tools loads it, so a resume keeps it.
    const named = dispatcher ? matched.filter((bundle) => !loaded.has(bundle.id)) : [];
    for (const bundle of named) {
      loaded.add(bundle.id);
      pi.appendEntry(ENABLE_ENTRY, { bundle: bundle.id });
    }
    const bundles = [...matched, ...usable.filter((b) => loaded.has(b.id))];
    // The set only grows between compactions: a tool that leaves the list rewrites the system prompt and the tool
    // declarations, which re-sends the whole conversation (docs/CACHE-BUSTS.md B1). A compaction also declares what
    // tool_search loaded, because the summary drops its announcement and tool_search does not find an active tool.
    const branchDispatched = dispatchedOnBranch(branch);
    const declared = declareNow ? [...toolsFor(bundles), ...branchDispatched] : [];
    // Model-only tools of the loaded bundles are always declared: use_tool cannot run them (see modelOnly).
    const direct = dispatcher ? toolsFor(bundles).filter(modelOnly) : [];
    allowed = new Set([...allowed, TOOL_SEARCH, ENABLE_TOOL, ...declared, ...direct]);
    let activate = [...allowed];
    if (dispatcher) {
      dispatched = new Set([...branchDispatched, ...toolsFor(bundles)].filter((name) => !direct.includes(name)));
      activate = [...activate, USE_TOOL, ...dispatched];
    }
    // USE_TOOL is removed here when the model has native tool changes, for a model switch from a dispatcher model.
    const active = pi.getActiveTools().filter((name) => name !== USE_TOOL);
    pi.setActiveTools(nextActiveSet(active, activate));
    if (!declareNow && named.length > 0) {
      const tools = bundleTools(named, pi.getAllTools());
      if (tools.length > 0) {
        return { message: { customType: ANNOUNCE_MESSAGE, content: announcement(tools), display: false } };
      }
    }
    return undefined;
  });

  // Last word on the list. Packages re-add their tools in before_agent_start after our hook has run, so the
  // active set alone is not enough. This drops every dormant tool that the session did not activate. The MCP tools
  // of pi-mcp-adapter (mcp__<server>__<tool> and the mcp__<server> proxies) are dormant unless the mcp bundle is on.
  const NATIVE_TOOL_CHANGES_MARKER = "__pi_deferred_placeholder__";
  pi.on("before_provider_request", (event) => {
    if (!enabled) return undefined;
    const payload = event.payload as { tools?: Array<{ name?: string; function?: { name?: string } }> };
    if (!payload || !Array.isArray(payload.tools)) return undefined;
    // Native mid-conversation tool changes (Claude 5.x): Pi declares the first tools plus a hidden placeholder, and
    // sends every later activation or removal as a message appended to the conversation. Rewriting `tools` here
    // would change the cached prefix and re-send the whole conversation (docs/CACHE-BUSTS.md B1), so the active set
    // from before_agent_start is the only control and the payload is left alone.
    if (payload.tools.some((t) => (t.name ?? t.function?.name) === NATIVE_TOOL_CHANGES_MARKER)) return undefined;
    const tools = payload.tools.filter((tool) => {
      const name = tool.name ?? tool.function?.name;
      if (!name) return true;
      if (withheld(name)) return false;
      if (name.startsWith(MCP_TOOL_PREFIX)) return allowed.has(MCP_BUNDLE_TOOL);
      return !DORMANT_TOOLS.includes(name) || allowed.has(name);
    });
    return tools.length === payload.tools.length ? undefined : { ...payload, tools };
  });

  registerSettingRows("lazy-tools", () =>
    lazyToolRows({
      isOn: () => saved,
      setOn: (on) => {
        saved = on;
      },
    }),
  );
}

export default function lazyTools(pi: ExtensionAPI): void {
  install(pi);
}
