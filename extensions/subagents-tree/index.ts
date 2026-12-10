// Swarm Side Rail + Session Leads-Mode extension (/swarm, /subagents-tree, /leads, set_swarm_mode).
// Renders a docked right-side Hybrid Rail with:
// - Tree rows from the swarm watcher's run dirs (same state per node: glyph, since-last-change timer, tokens)
// - / filter bar + top hierarchy tree locked to user's treeSplitPct
// - Horizontal divider (-/+ or drag) & vertical width (</> or drag) persisted in spidair.config.json
// - Expanding live selected-agent session transcript below with independent scroll
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { randomUUID } from "node:crypto";
import type { ExtensionAPI, ExtensionCommandContext, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import { loadConfig } from "../_shared/config.ts";
import { newScanCache, type ScanCache } from "../swarm-watch/model.ts";
import { asyncRunsRoot, clampRailWidthPct, clampTreeSplitPct, DEFAULT_LAYOUT, scanRailNodes, type RailLayoutConfig } from "./model.ts";

const RPC_REQUEST = "subagents:rpc:v1:request";
const RPC_REPLY_PREFIX = "subagents:rpc:v1:reply:";
const SWARM_COUNT_CHANNEL = "spidair:swarm-count";
const RPC_TIMEOUT_MS = 5000;
const POLL_MS = 1500;
const SLIDE_STEPS = 6;
const SLIDE_FRAME_MS = 30;
export const MODE_ENTRY = "subagents-tree.mode";
export const CONFIG_NS = "subagents-tree";

export const SWARM_MODE_HINT =
  "Subagent topology for this session is configurable via set_swarm_mode (leadsMode: false = Simple 3-layer Me->Manager->Devs; true = Leads 4-layer Me->Manager->Leads->Devs). If the user asks to work with leads while leadsMode is off, ask to confirm enabling Leads mode for this session via ask_user_question before calling set_swarm_mode; when leads are no longer needed and the user wants to simplify, switch leadsMode back to false.";

/** One status RPC. Resolves with the reply data, or undefined when pi-subagents does not answer. */
export function requestStatus(pi: ExtensionAPI): Promise<unknown> {
  const requestId = randomUUID();
  const replied = Promise.withResolvers<unknown>();
  const off = pi.events.on(`${RPC_REPLY_PREFIX}${requestId}`, (reply: unknown) => {
    off?.();
    const ok = reply !== null && typeof reply === "object" && "success" in reply && reply.success === true;
    replied.resolve(ok && "data" in reply ? reply.data : undefined);
  });
  const timer = setTimeout(() => replied.resolve(undefined), RPC_TIMEOUT_MS);
  timer.unref?.();
  pi.events.emit(RPC_REQUEST, { version: 1, requestId, method: "status" });
  return replied.promise.finally(() => clearTimeout(timer));
}

function readBranchLeadsMode(ctx: ExtensionContext): boolean {
  try {
    const branch = ctx.sessionManager.getBranch() as Array<{ type?: string; customType?: string; data?: unknown }>;
    for (let i = branch.length - 1; i >= 0; i--) {
      const e = branch[i];
      if (e.type === "custom" && e.customType === MODE_ENTRY) {
        const val = (e.data as { leadsMode?: unknown } | undefined)?.leadsMode;
        if (typeof val === "boolean") return val;
      }
    }
  } catch {
    // ignore when sessionManager is unavailable in lightweight test harnesses
  }
  return false;
}

export function uiPrefsPath(env: Record<string, string | undefined> = process.env): string {
  const dir = env.SPIDAIR_CODING_AGENT_DIR || env.PI_CODING_AGENT_DIR || join(homedir(), ".config", "spidair", "agent");
  return join(dir, "ui-prefs.json");
}

export function loadRailLayout(prefsFile = uiPrefsPath()): RailLayoutConfig {
  try {
    if (existsSync(prefsFile)) {
      const parsed = JSON.parse(readFileSync(prefsFile, "utf8")) as Record<string, unknown>;
      const ns = parsed?.[CONFIG_NS] as Record<string, unknown> | undefined;
      if (ns && typeof ns === "object") {
        return {
          railWidthPct: clampRailWidthPct(Number(ns.railWidthPct)),
          treeSplitPct: clampTreeSplitPct(Number(ns.treeSplitPct)),
        };
      }
    }
  } catch {
    // fall back to bundled config defaults
  }
  const raw = loadConfig(CONFIG_NS, { ...DEFAULT_LAYOUT });
  return {
    railWidthPct: clampRailWidthPct(Number(raw.railWidthPct)),
    treeSplitPct: clampTreeSplitPct(Number(raw.treeSplitPct)),
  };
}

export function saveRailLayout(layout: RailLayoutConfig, prefsFile = uiPrefsPath()): void {
  let existing: Record<string, unknown> = {};
  try {
    if (existsSync(prefsFile)) {
      const parsed = JSON.parse(readFileSync(prefsFile, "utf8"));
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) existing = parsed as Record<string, unknown>;
    }
  } catch {
    // start fresh if corrupted
  }
  const next = {
    ...existing,
    [CONFIG_NS]: {
      railWidthPct: clampRailWidthPct(layout.railWidthPct),
      treeSplitPct: clampTreeSplitPct(layout.treeSplitPct),
    },
  };
  mkdirSync(dirname(prefsFile), { recursive: true });
  writeFileSync(prefsFile, `${JSON.stringify(next, null, 2)}\n`, "utf8");
}

export default function subagentsTree(pi: ExtensionAPI): void {
  let leadsMode = false;
  let layout: RailLayoutConfig = loadRailLayout();
  let closeActiveRail: ((opts?: { animate?: boolean }) => void) | undefined;
  let railOpenedByAuto = false;
  let lastCtx: ExtensionContext | undefined;
  let dismissedForWave = false;
  let openingAuto = false;

  const setLeadsMode = (next: boolean) => {
    leadsMode = next;
    try {
      pi.appendEntry(MODE_ENTRY, { leadsMode });
    } catch {
      // ignore if outside active session
    }
  };

  pi.on("session_start", (_event, ctx) => {
    lastCtx = ctx;
    leadsMode = readBranchLeadsMode(ctx);
    layout = loadRailLayout();
    dismissedForWave = false;
  });

  pi.on("session_shutdown", () => {
    closeActiveRail?.();
  });

  pi.on("before_agent_start", (event, ctx) => {
    lastCtx = ctx;
    // A prompt section, never a returned systemPrompt (docs/CACHE-BUSTS.md C6). A mode change becomes an appended
    // section update instead of a rewritten head.
    const options = event.systemPromptOptions;
    if (!options?.sections) return undefined;
    const modeLine = `Current session swarm mode: ${leadsMode ? "Leads ON (4 layers)" : "Simple (3 layers, no leads)"}.`;
    options.sections.swarm = `${SWARM_MODE_HINT}\n${modeLine}`;
    return undefined;
  });

  // Auto-open with smooth slide-in when subagents start; auto slide-out when all finish.
  pi.events.on(SWARM_COUNT_CHANNEL, (payload: unknown) => {
    const counts = payload as { total?: number; running?: number } | null;
    const running = typeof counts?.running === "number" ? counts.running : 0;
    if (running <= 0) {
      dismissedForWave = false;
      if (closeActiveRail && railOpenedByAuto) {
        closeActiveRail({ animate: true });
      }
      return;
    }
    if (closeActiveRail || dismissedForWave || openingAuto || !lastCtx?.hasUI) return;
    openingAuto = true;
    void openRail("", lastCtx, { animateSlideIn: true, fromAuto: true }).finally(() => {
      openingAuto = false;
    });
  });

  pi.registerTool({
    name: "set_swarm_mode",
    label: "set_swarm_mode",
    description:
      "Switch subagent hierarchy mode for the current session: leadsMode=true enables 4-layer Me->Manager->Leads->Devs; leadsMode=false switches to Simple 3-layer Me->Manager->Devs.",
    parameters: Type.Object({
      leadsMode: Type.Boolean({ description: "True to enable Leads mode (4 layers), false for Simple mode (3 layers)" }),
    }),
    async execute(_toolCallId: string, params: { leadsMode: boolean }, _signal, _onUpdate, ctx) {
      setLeadsMode(params.leadsMode);
      const label = params.leadsMode
        ? "Leads mode ON (4 layers: Me → Manager → Leads → Devs)"
        : "Simple mode ON (3 layers: Me → Manager → Devs)";
      ctx.ui?.notify(`Session swarm mode updated: ${label}`, "info");
      return {
        content: [{ type: "text" as const, text: `Swarm mode set for this session: ${label}.` }],
        details: { leadsMode: params.leadsMode },
      };
    },
  });

  async function openRail(
    args: string,
    ctx: ExtensionContext,
    opts: { animateSlideIn?: boolean; fromAuto?: boolean } = {},
  ): Promise<void> {
    lastCtx = ctx;
    const trimmed = args.trim().toLowerCase();

    if (trimmed === "counts") {
      const data = await requestStatus(pi);
      if (data === undefined) {
        ctx.ui.notify("pi-subagents did not answer, so the tree is unknown", "warning");
        return;
      }
      const snapshot = data !== null && typeof data === "object" && "asyncSnapshot" in data ? data.asyncSnapshot : undefined;
      const { formatTreeCounts, treeCounts } = await import("../subagents-bridge/tree.ts");
      ctx.ui.notify(formatTreeCounts(treeCounts(snapshot)), "info");
      return;
    }

    // Running /swarm while already open toggles it closed cleanly.
    if (closeActiveRail) {
      if (!opts.fromAuto) dismissedForWave = true;
      closeActiveRail();
      return;
    }

    if (!ctx.hasUI || typeof ctx.ui.custom !== "function") {
      const { formatTreeCounts, treeCounts } = await import("../subagents-bridge/tree.ts");
      const data = await requestStatus(pi);
      const snapshot = data !== null && typeof data === "object" && "asyncSnapshot" in data ? data.asyncSnapshot : undefined;
      ctx.ui.notify(formatTreeCounts(treeCounts(snapshot)), "info");
      return;
    }

    const { SwarmRailComponent } = await import("./rail.ts");
    // The rail reads the run dirs itself (no RPC round trip), so it works while pi-subagents is busy or absent.
    const runsRoot = asyncRunsRoot();
    const watchCache: ScanCache = newScanCache();
    const railRows = () => scanRailNodes(runsRoot, watchCache, { leadsMode, managerModel: ctx.model?.id ?? "" });
    layout = loadRailLayout();
    let timer: ReturnType<typeof setInterval> | undefined;
    let slideTimer: ReturnType<typeof setInterval> | undefined;
    const PROMPT_RESERVE_ROWS = 5;
    const targetWidthPct = layout.railWidthPct;
    let activeWidthPct = opts.animateSlideIn ? 6 : targetWidthPct;
    const overlayOpts = {
      anchor: "top-right" as const,
      width: `${activeWidthPct}%` as `${number}%`,
      minWidth: opts.animateSlideIn ? 6 : 28,
      maxHeight: undefined as number | undefined,
      margin: { top: 0, right: 0, bottom: PROMPT_RESERVE_ROWS, left: 0 },
      nonCapturing: true,
    };

    // Do NOT await ctx.ui.custom: keep the rail docked non-blocking so the user can chat freely.
    void ctx.ui.custom<void>(
      (tui, theme, _kb, done) => {
        type Renderable = {
          render: (width: number) => readonly string[];
          invalidate?: () => void;
          children?: Renderable[];
        };
        const tuiAny = tui as unknown as {
          children?: Renderable[];
          terminal?: { rows?: number; columns?: number };
          setFocus?: (c: unknown) => void;
          focusComponent?: unknown;
        };
        const preFocus = tuiAny.focusComponent;

        // Locate the transcript documentContainer + bottom dock in both fullscreen (altScreen) and inline modes:
        // - Fullscreen: tui.children = [VStack([ScrollView(documentContainer), dock])]
        // - Inline:     tui.children = [documentContainer, pending, status, editor, footer]
        const first = tuiAny.children?.[0];
        const isFullscreenVStack =
          first !== undefined &&
          Array.isArray(first.children) &&
          first.children.length === 2 &&
          Array.isArray(first.children[0]?.children) &&
          first.children[0].children.length === 1;
        const docChild: Renderable | undefined = isFullscreenVStack ? first.children![0].children![0] : first;
        const dockChildren: Renderable[] = isFullscreenVStack
          ? [first.children![1]]
          : (tuiAny.children?.slice(1) ?? []);

        const origDocRender = docChild ? docChild.render.bind(docChild) : undefined;
        // The dock is the widgets above the prompt (todo, job line, …) then the prompt frame. The rail reserves only
        // the prompt and below, so its divider runs down to the prompt's top border and meets it at a right angle;
        // the widgets above the prompt are narrowed to the main column like the transcript, so the rail does not
        // cover them. The prompt is the dock part holding the focused editor; not found: the whole dock as before.
        const dockParts: Renderable[] =
          dockChildren.length === 1 && Array.isArray(dockChildren[0]?.children) ? dockChildren[0].children! : dockChildren;
        const holds = (c: Renderable | undefined, target: unknown, depth = 0): boolean =>
          c !== undefined && (c === target || (depth < 12 && (c.children ?? []).some((x) => holds(x, target, depth + 1))));
        const promptIdx = preFocus ? dockParts.findIndex((c) => holds(c, preFocus)) : -1;
        const reserveParts = promptIdx >= 0 ? dockParts.slice(promptIdx) : dockChildren;
        const aboveParts = promptIdx > 0 ? dockParts.slice(0, promptIdx) : [];
        const aboveOrig = aboveParts.map((c) => c.render.bind(c));
        const syncBounds = () => {
          const rows = tuiAny.terminal?.rows ?? process.stdout?.rows ?? 32;
          const cols = tuiAny.terminal?.columns ?? process.stdout?.columns ?? 120;
          let bottomRows = PROMPT_RESERVE_ROWS;
          if (reserveParts.length > 0) {
            let measured = 0;
            for (const c of reserveParts) {
              try {
                measured += c.render(cols).length;
              } catch {
                // ignore
              }
            }
            if (measured >= 3 && measured < rows - 8) bottomRows = measured;
          }
          overlayOpts.margin = { top: 0, right: 0, bottom: bottomRows, left: 0 };
          overlayOpts.maxHeight = Math.max(12, rows - bottomRows);
          comp.setBottomReserve(bottomRows);
        };

        if (docChild && origDocRender) {
          docChild.render = (termWidth: number) => {
            const minCols = opts.animateSlideIn && activeWidthPct < targetWidthPct ? 6 : 28;
            const railCols = Math.max(minCols, Math.round((termWidth * activeWidthPct) / 100));
            const mainWidth = Math.max(40, termWidth - railCols);
            return origDocRender(mainWidth);
          };
          docChild.invalidate?.();
        }
        aboveParts.forEach((c, i) => {
          c.render = (termWidth: number) => {
            const railCols = Math.max(28, Math.round((termWidth * activeWidthPct) / 100));
            return aboveOrig[i](Math.max(40, termWidth - railCols));
          };
          c.invalidate?.();
        });

        let closed = false;
        let closingAnim = false;
        const finishClose = () => {
          if (closed) return;
          closed = true;
          if (timer) clearInterval(timer);
          if (slideTimer) clearInterval(slideTimer);
          if (docChild && origDocRender) {
            docChild.render = origDocRender;
            docChild.invalidate?.();
          }
          aboveParts.forEach((c, i) => {
            c.render = aboveOrig[i];
            c.invalidate?.();
          });
          closeActiveRail = undefined;
          railOpenedByAuto = false;
          done(undefined);
          tui.requestRender();
        };
        const cleanup = (closeOpts?: { animate?: boolean }) => {
          if (closed || closingAnim) return;
          if (!closeOpts?.animate || activeWidthPct <= 6) {
            finishClose();
            return;
          }
          closingAnim = true;
          if (slideTimer) clearInterval(slideTimer);
          const startPct = activeWidthPct;
          let step = 0;
          overlayOpts.minWidth = 4;
          slideTimer = setInterval(() => {
            if (closed) return;
            step += 1;
            const t = Math.min(1, step / SLIDE_STEPS);
            const eased = t * t * t;
            activeWidthPct = Math.max(4, Math.round(startPct - (startPct - 4) * eased));
            overlayOpts.width = `${activeWidthPct}%`;
            if (t >= 1) {
              finishClose();
              return;
            }
            docChild?.invalidate?.();
            tui.requestRender();
          }, SLIDE_FRAME_MS);
          slideTimer.unref?.();
        };
        closeActiveRail = cleanup;
        railOpenedByAuto = Boolean(opts.fromAuto);

        const comp = new SwarmRailComponent(
          railRows(),
          leadsMode,
          layout,
          {
            onClose: () => {
              dismissedForWave = true;
              cleanup();
            },
            onLayoutPreview: (next) => {
              layout = next;
              activeWidthPct = next.railWidthPct;
              overlayOpts.width = `${activeWidthPct}%`;
              overlayOpts.minWidth = 28;
              syncBounds();
              docChild?.invalidate?.();
              tui.requestRender();
            },
            onSaveLayout: (next) => {
              layout = next;
              activeWidthPct = next.railWidthPct;
              overlayOpts.width = `${activeWidthPct}%`;
              overlayOpts.minWidth = 28;
              saveRailLayout(next);
              syncBounds();
              docChild?.invalidate?.();
              tui.requestRender();
            },
            onToggleLeads: () => {
              setLeadsMode(!leadsMode);
              comp.update(railRows(), leadsMode);
            },
            onUnfocus: () => {
              if (preFocus && typeof tuiAny.setFocus === "function") {
                tuiAny.setFocus(preFocus);
              }
            },
          },
          tui,
          theme,
        );

        syncBounds();

        // Smooth cubic ease-out slide-in from 6% to saved railWidthPct.
        if (opts.animateSlideIn && targetWidthPct > 6) {
          let step = 0;
          slideTimer = setInterval(() => {
            if (closed) return;
            step += 1;
            const t = Math.min(1, step / SLIDE_STEPS);
            const eased = 1 - Math.pow(1 - t, 3);
            activeWidthPct = Math.round(6 + (targetWidthPct - 6) * eased);
            overlayOpts.width = `${activeWidthPct}%`;
            if (t >= 1) {
              activeWidthPct = targetWidthPct;
              overlayOpts.width = `${targetWidthPct}%`;
              overlayOpts.minWidth = 28;
              clearInterval(slideTimer);
              slideTimer = undefined;
            }
            docChild?.invalidate?.();
            tui.requestRender();
          }, SLIDE_FRAME_MS);
          slideTimer.unref?.();
        }

        timer = setInterval(() => {
          if (closed) return;
          syncBounds();
          comp.update(railRows(), leadsMode);
        }, POLL_MS);
        timer.unref?.();

        return comp;
      },
      {
        overlay: true,
        overlayOptions: overlayOpts,
      },
    );
  }

  pi.registerCommand("subagents-tree", {
    description: "Open the right-hand subagent tree & live transcript rail (pass 'counts' for 1-line summary)",
    handler: openRail,
  });

  pi.registerCommand("swarm", {
    description: "Open the right-hand subagent tree & live transcript rail",
    handler: openRail,
  });

  pi.registerCommand("leads", {
    description: "Toggle Leads mode for this session (/leads on | /leads off)",
    handler: async (args: string, ctx: ExtensionCommandContext) => {
      const a = args.trim().toLowerCase();
      const next = a === "on" || a === "true" ? true : a === "off" || a === "false" ? false : !leadsMode;
      setLeadsMode(next);
      ctx.ui.notify(
        next
          ? "Session mode: Leads ON (4 layers: Me → Manager → Leads → Devs)"
          : "Session mode: Simple (3 layers: Me → Manager → Devs)",
        "info",
      );
    },
  });
}
