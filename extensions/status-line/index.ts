// Status line: the status sits in the prompt frame (frame-editor.ts). The mascot is a widget above it (mascot.ts).
// The header is one line. Mechanisms: ctx.ui.setEditorComponent with a CustomEditor (docs/extensions.md "Custom
// Editor"), ctx.ui.setHeader (examples/extensions/custom-header.ts), ctx.ui.setWidget with placement aboveEditor.
// Outside the TUI a one-line footer is used.
// Counters come from message_start, message_update and message_end (docs/extensions.md).
// Run timer: agent_start and agent_end. Branch totals: session_start and session_tree.
// Branch and dirty count: pi.exec("git", ...), refreshed on session_start and agent_end. Never awaited by render.
// Model state: pi.events channel spidair:model-state. Thinking tokens: pi.events channel spidair:thinking.
// Mascot state: agent events, ui_prompt_start/end (docs/extensions.md "Lifecycle"), tool_execution_end for errors,
// and the spidair:swarm channel. Swarm count: spidair:swarm-count ({total, running, blocked}).
// Settings: this file's rows are registered on the settings page channel (_shared/settings-page.ts). The session
// values are stored with pi.appendEntry and restored from the branch. The config keys are only the defaults.
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join } from "node:path";
import type { AssistantMessage } from "@earendil-works/pi-ai";
import type { ExtensionAPI, ExtensionCommandContext, ExtensionContext, Theme, ThemeColor } from "@earendil-works/pi-coding-agent";
import { VERSION } from "@earendil-works/pi-coding-agent";
import { truncateToWidth } from "@earendil-works/pi-tui";
import { loadConfig } from "../_shared/config.ts";
import { registerSettingRows, type SettingRow } from "../_shared/settings-page.ts";
import {
  newTween,
  pulseOn,
  realScheduler,
  retarget,
  spinnerIndex,
  tweenActive,
  tweenValue,
  createTicker,
  FRAME_INTERVAL_MS,
  type Scheduler,
  type Ticker,
  type Tween,
} from "./animate.ts";
import {
  computeTiming,
  fallbackLine,
  headerLine,
  parseModelState,
  parseSwarmCount,
  parseThinking,
  isLocalProvider,
  renderFooter,
  scrollHintColumns,
  type FooterInput,
  type Git,
  type Line,
  type LatestUsage,
  type ModelState,
  type Timing,
  type Totals,
} from "./format.ts";
import {
  typeLayout,
  welcomeLayout,
  welcomeLines,
  RESUME_SLOTS,
  WELCOME_MIN_COLS,
  type WelcomeData,
  type WelcomeInfo,
  type WelcomeLayout,
} from "./welcome.ts";
import { INTRO_MS, SCENE, sceneLines } from "./spider.ts";
import { autoGlyphs as autoGlyphsFor, BOOT } from "./boot.ts";
import { FrameEditor, type SlashCommand } from "./frame-editor.ts";
import { defaultIconMode, glyphsFor, parseIconMode, type Glyphs } from "./icons.ts";
import { openSlashPanel } from "../model-panels/panels.ts";
import { openSettingsPage } from "../model-panels/settings-overlay.ts";
import {
  MascotPlayer,
  mascotData,
  mascotVisible,
  perchedLines,
  pickState,
  resolveTier,
  tierIds,
  type MascotState,
} from "./mascot.ts";
import {
  DEFAULT_STATUS,
  SESSION_ENTRY,
  mascotDefaultsFromConfig,
  statusEntry,
  statusFromConfig,
  statusFromEntry,
  type MascotDefaults,
  type StatusSettings,
} from "./status-session.ts";
import { resolveRender, type RenderOptions } from "../../assets/mascot/render.ts";

export const MODEL_STATE_CHANNEL = "spidair:model-state";
export const THINKING_CHANNEL = "spidair:thinking";
export const SWARM_CHANNEL = "spidair:swarm";
export const SWARM_COUNT_CHANNEL = "spidair:swarm-count";
export const NAMESPACE = "status-line";
// alt+1..3 on the welcome screen run this command, which has the command context switchSession needs.
export const RESUME_RECENT_COMMAND = "resume-recent";
const MASCOT_WIDGET = "spidair-mascot";
// The answer finished without errors: success shows this long, then the mascot rests.
export const SUCCESS_MS = 3000;
// No prompt or run for this long: the mascot sleeps.
export const SLEEP_MS = 10 * 60_000;
// The juggling clip plays until this long after the last change in the prompt, then the mascot rests.
export const TYPING_QUIET_MS = 2000;

type Usage = AssistantMessage["usage"];
type TweenKey = "in" | "out" | "cost" | "ctxTokens" | "ctxPct" | "think";
type Ui = { tui: { requestRender(): void; terminal: { columns: number; rows: number } } };

function zeroTotals(): Totals {
  return { input: 0, output: 0, cost: 0 };
}

function addUsage(totals: Totals, usage: Usage): void {
  totals.input += usage.input;
  totals.output += usage.output;
  totals.cost += usage.cost?.total ?? 0;
}

// Working directory with the home directory shown as ~.
function cwdLabel(cwd: string, home: string): string {
  return home && cwd.startsWith(home) ? `~${cwd.slice(home.length)}` : cwd;
}

export interface StatusLineOptions {
  scheduler?: Scheduler;
  home?: string;
  // Environment for the colour depth and NO_COLOR. Defaults to process.env.
  env?: Record<string, string | undefined>;
  // The animated spider welcome while the session is empty. Default true; false gives the one-line header only.
  welcome?: boolean;
}

export function createStatusLine(pi: ExtensionAPI, options: StatusLineOptions = {}): { mascotState(): MascotState } {
  const sched = options.scheduler ?? realScheduler;
  const home = options.home ?? homedir();
  const env = (): Record<string, string | undefined> => options.env ?? process.env;

  const st = {
    totals: zeroTotals(),
    // Input and output of the current or last run: from the prompt until the final answer, zeroed by the next prompt.
    run: zeroTotals(),
    committed: undefined as Usage | undefined,
    inFlight: undefined as Usage | undefined,
    timing: undefined as Timing | undefined,
    streamStart: undefined as number | undefined,
    firstToken: undefined as number | undefined,
    modelState: undefined as ModelState | undefined,
    thinking: undefined as { tokens: number; active: boolean } | undefined,
    working: false,
    runStart: undefined as number | undefined,
    lastRunMs: undefined as number | undefined,
    errored: false,
    success: false,
    sleeping: false,
    typing: false,
    readCalls: new Set<string>(),
    blocked: false,
    thinkingPhase: false,
    swarm: false,
    swarmCount: undefined as { total: number; blocked: number } | undefined,
    git: { dirty: 0 } as Git,
  };
  const tweens: Partial<Record<TweenKey, Tween>> = {};
  let glyphs: Glyphs = glyphsFor("unicode");
  // The session settings (restored from the branch, changed on the settings page) and the config defaults.
  let status: StatusSettings = DEFAULT_STATUS;
  let defaults: StatusSettings = DEFAULT_STATUS;
  // The mascot tier and glyph mode are fixed defaults from the config (advanced keys, not in the UI).
  let mascotDefaults: MascotDefaults = { tier: "nano-tall", mode: "sextant" };
  let player: MascotPlayer | undefined;
  let playerKey = "";
  let widgetShown = false;
  let widgetShownKey = "";
  // The context of the latest event. Contexts from older sessions must not be used.
  let current: ExtensionContext | undefined;
  let ui: Ui | undefined;
  let ticker: Ticker | undefined;
  let framed = true;
  let unsubscribes: Array<() => void> = [];
  let timers: { success?: unknown; sleep?: unknown; typing?: unknown } = {};
  let lastText = "";
  let lastWidth = 100;
  let gitBusy = false;
  // Welcome screen B data (welcome-data.ts), read once per session after the first welcome frame is drawn.
  let welcomeData: WelcomeData = {};
  let welcomeGen = 0;
  let welcomeLoading = false;
  let welcomeVisible = false;
  // Usage on the welcome is at most WELCOME_USAGE_MAX_AGE old: drawing the welcome fetches when the cache is older,
  // and while it stays on screen a timer redraws it every period, which checks again. Off the welcome, only /usage
  // fetches.
  // Per-frame session queries. getBranch() and getContextUsage() walk the whole session (37k entries: ~9 ms a
  // frame together in a long session, measured with /perf prof), and the frame borders and the header ran them on
  // every frame, keypresses included. "Has messages" only goes from false to true within a session (reset on
  // session_start and session_tree; while false the branch is short, so checking it each frame is cheap); the
  // context usage is kept 500 ms and dropped at each message end.
  let hasMessages = false;
  const sessionHasMessages = (): boolean => {
    if (hasMessages) return true;
    hasMessages = current?.sessionManager.getBranch().some((e) => e.type === "message") ?? false;
    return hasMessages;
  };
  let usageMemo: { at: number; value: ReturnType<ExtensionContext["getContextUsage"]> } | undefined;
  const contextUsage = (ctx: ExtensionContext) => {
    const now = Date.now();
    if (!usageMemo || now - usageMemo.at > 500) usageMemo = { at: now, value: ctx.getContextUsage() };
    return usageMemo.value;
  };
  const resetSessionMemos = () => {
    hasMessages = false;
    usageMemo = undefined;
  };
  // ctrl+c (patch-pi ctrl-c): the first press keeps the prompt and shows QUIT_HINT until quitArmedUntil; the second
  // saves the prompt as this session's draft (drafts/<session file name>.txt in the agent dir) and quits. The draft
  // is put back in the prompt when the session starts again, then deleted.
  let quitArmedUntil = 0;
  const draftPath = (sessionFile: string | undefined): string | undefined => {
    if (!sessionFile) return undefined;
    const e = env();
    const dir = e.SPIDAIR_AGENT_DIR || join(homedir(), ".config", "spidair", "agent");
    return join(dir, "drafts", `${basename(sessionFile).replace(/\.jsonl$/, "")}.txt`);
  };
  (globalThis as { __spidairCtrlC?: unknown }).__spidairCtrlC = {
    armed: (until: number) => {
      quitArmedUntil = until;
      kick();
      const t = setTimeout(() => kick(), Math.max(0, until - Date.now()) + 20);
      t.unref?.();
    },
    quitting: (text: string) => {
      try {
        const file = draftPath(current?.sessionManager.getSessionFile?.());
        if (!file) return;
        if (text.trim()) {
          mkdirSync(dirname(file), { recursive: true });
          writeFileSync(file, text, "utf8");
        } else rmSync(file, { force: true });
      } catch {}
    },
  };
  const restoreDraft = (ctx: ExtensionContext) => {
    try {
      const file = draftPath(ctx.sessionManager.getSessionFile?.());
      if (!file || !existsSync(file)) return;
      const text = readFileSync(file, "utf8");
      if (text && !ctx.ui.getEditorText?.().trim()) ctx.ui.setEditorText?.(text);
      rmSync(file, { force: true });
    } catch {}
  };
  const WELCOME_USAGE_MAX_AGE = 5 * 60_000;
  let usageCheckedAt = 0;
  let usageFetching = false;
  let usageTimer: ReturnType<typeof setTimeout> | undefined;

  // Display value of a number. It moves toward the target over 300 ms and is retargeted only when the target changes.
  const display = (key: TweenKey, target: number, now: number): number => {
    const next = retarget(tweens[key] ?? newTween(target), target, now);
    tweens[key] = next;
    return tweenValue(next, now);
  };

  const anyTweenActive = (now: number): boolean =>
    Object.values(tweens).some((t) => t !== undefined && tweenActive(t, now));

  const pulsing = (): boolean => st.modelState?.state === "loading" || st.modelState?.state === "blocked";

  // The render options of the mascot: its fixed glyph mode, and the colour depth from the environment.
  const renderOpts = (): RenderOptions => resolveRender({ mascotMode: mascotDefaults.mode }, env());

  // The mascot is shown only when it is visible, and then it animates with the ticker.
  const mascotShown = (): boolean => {
    const t = ui?.tui.terminal;
    if (!t) return false;
    return mascotVisible(status.mascot, renderOpts(), t.columns, t.rows);
  };

  // How long until the visible text can change: undefined when nothing moves, which stops the ticker. A spinner, a
  // pulse and a tween move at the frame rate. The mascot only moves when its clip advances: its idle pose holds for
  // 3.2 s, and the ticker used to run 8 times a second through that (and through a held rest pose forever).
  const MASCOT_HOLD_CAP_MS = 1000;
  const nextFrameMs = (now: number): number | undefined => {
    if (st.working || pulsing() || anyTweenActive(now)) return FRAME_INTERVAL_MS;
    if (!framed || !mascotShown()) return undefined;
    return player === undefined ? MASCOT_HOLD_CAP_MS : player.nextChangeMs(now, MASCOT_HOLD_CAP_MS);
  };

  const buildInput = (ctx: ExtensionContext, now: number): FooterInput => {
    // Tokens are per run (the last prompt); cost stays the session total.
    const run = { ...st.run };
    if (st.inFlight) addUsage(run, st.inFlight);
    const totals = { input: run.input, output: run.output, cost: st.totals.cost + (st.inFlight?.cost?.total ?? 0) };
    const latestUsage = st.inFlight ?? st.committed;
    const latest: LatestUsage | undefined = latestUsage
      ? { input: latestUsage.input, cacheRead: latestUsage.cacheRead, cacheWrite: latestUsage.cacheWrite }
      : undefined;
    const usage = contextUsage(ctx);
    const model = ctx.model;
    const window = usage?.contextWindow || model?.contextWindow || 0;
    const tokens = usage?.tokens ?? null;
    const rawPercent = tokens === null || !(window > 0) ? null : (tokens / window) * 100;
    const timing: Timing | undefined = st.inFlight
      ? computeTiming({ startMs: st.streamStart, firstTokenMs: st.firstToken, endMs: now, outputTokens: 0 })
      : st.timing;
    const working =
      st.working && st.runStart !== undefined
        ? { frame: spinnerIndex(now - st.runStart, glyphs.spinner.length), elapsedMs: now - st.runStart }
        : undefined;
    return {
      model: model?.id ?? "",
      thinking: model?.reasoning ? ctx.thinkingLevel : undefined,
      scrolledUp: framed && (globalThis as { __spidairScrolledUp?: boolean }).__spidairScrolledUp === true,
      quitArmed: framed && Date.now() < quitArmedUntil,
      cwdLabel: cwdLabel(ctx.cwd, home),
      git: st.git,
      working,
      lastRunMs: st.lastRunMs,
      elapsed: status.elapsed,
      state: st.modelState,
      pulse: pulseOn(now),
      totals: {
        input: display("in", totals.input, now),
        output: display("out", totals.output, now),
        cost: display("cost", totals.cost, now),
      },
      local: isLocalProvider(model?.provider),
      latest,
      context: {
        tokens: tokens === null ? null : display("ctxTokens", tokens, now),
        window,
        percent: rawPercent === null ? null : display("ctxPct", rawPercent, now),
      },
      contextWarnPct: status.contextWarnPct,
      timing,
      thinkingTokens: st.thinking?.active ? display("think", st.thinking.tokens, now) : undefined,
      showTtft: status.showTtft,
      swarm: st.swarmCount,
    };
  };

  const themeNow = (): Theme | undefined => current?.ui.theme;

  const themed = (theme: Theme, line: Line): string =>
    line
      .map((seg) => {
        const s = theme.fg(seg.color as ThemeColor, seg.text);
        return seg.bold ? theme.bold(s) : s;
      })
      .join("");

  // The current mascot state from the flags above. Priority is in pickState.
  const mascotState = (): MascotState =>
    pickState({
      blocked: st.blocked,
      error: st.errored,
      swarm: st.swarm,
      thinking: st.thinkingPhase,
      reading: st.readCalls.size > 0,
      working: st.working,
      juggling: st.typing,
      success: st.success,
      sleeping: st.sleeping,
    });

  // The tier id drawn: the configured id when the data has it, else the default tier.
  const tierKey = (): string | undefined => resolveTier(mascotData(), mascotDefaults.tier);

  // The mascot lines for the frame at `now`, or undefined when it is hidden.
  const mascotArt = (now: number): string[] | undefined => {
    if (!mascotShown()) return undefined;
    const tier = tierKey();
    if (tier === undefined) return undefined;
    const data = mascotData();
    const opts = renderOpts();
    const key = `${tier}:${opts.mode}:${opts.color ?? ""}`;
    if (player === undefined || playerKey !== key) {
      player = new MascotPlayer(data, tier, opts);
      playerKey = key;
    }
    player.setState(mascotState());
    return player.lines(now);
  };

  // The mascot widget reserves exactly the rows of its tier in its mode (cellSize), and sits right aligned.
  const syncMascotWidget = () => {
    if (!current || !ui) return;
    const want = framed && mascotShown();
    const key = want ? `${mascotDefaults.tier}:${renderOpts().mode}` : "";
    if (want === widgetShown && key === widgetShownKey) return;
    widgetShown = want;
    widgetShownKey = key;
    current.ui.setWidget(
      MASCOT_WIDGET,
      want
        ? () => ({
            render: (width: number) => {
              const art = mascotArt(sched.now());
              const tier = tierKey();
              if (art === undefined || tier === undefined) return [];
              return perchedLines(art, width);
            },
            invalidate() {},
          })
        : undefined,
    );
  };

  // The two frame borders for the current state. Also advances the tween targets.
  const paintFrame = (now: number, width: number): [string, string] | undefined => {
    const theme = themeNow();
    if (!current || !theme) return undefined;
    const [top, bottom] = renderFooter(buildInput(current, now), width, glyphs);
    return [themed(theme, top), themed(theme, bottom)];
  };

  // The one-line footer, used outside the TUI.
  const paintFallback = (now: number, width: number): string => {
    const theme = themeNow();
    if (!current || !theme) return "";
    return themed(theme, fallbackLine(buildInput(current, now), width, glyphs));
  };

  // The text whose change means a redraw. With the mascot on, its lines are part of it, so a redraw happens
  // only when the mascot frame or the status changes.
  const statusText = (now: number): string => {
    if (!framed) return paintFallback(now, lastWidth);
    syncMascotWidget();
    const pair = paintFrame(now, lastWidth)?.join("\n") ?? "";
    const art = mascotArt(now);
    return art === undefined ? pair : `${pair}\n${art.join("\n")}`;
  };

  // Redraws only when the visible text changed. Starts the ticker when something moves.
  const kick = () => {
    if (!ui || !current) return;
    const now = sched.now();
    const text = statusText(now);
    if (text !== lastText) {
      lastText = text;
      ui.tui.requestRender();
    }
    const next = nextFrameMs(now);
    if (next !== undefined) ticker?.start(next);
  };

  // Called by the ticker. Returns how long to wait for the next frame, or undefined when nothing moves (which stops it).
  const tick = (): number | undefined => {
    if (!ui || !current) return undefined;
    const now = sched.now();
    const text = statusText(now);
    if (text !== lastText) {
      lastText = text;
      ui.tui.requestRender();
    }
    return nextFrameMs(now);
  };

  const resetFromBranch = (ctx: ExtensionContext) => {
    st.totals = zeroTotals();
    st.run = zeroTotals();
    st.committed = undefined;
    st.inFlight = undefined;
    st.timing = undefined;
    st.streamStart = undefined;
    st.firstToken = undefined;
    for (const entry of ctx.sessionManager.getBranch()) {
      if (entry.type === "message" && entry.message.role === "user") st.run = zeroTotals();
      if (entry.type !== "message" || entry.message.role !== "assistant") continue;
      const usage = (entry.message as AssistantMessage).usage;
      addUsage(st.totals, usage);
      addUsage(st.run, usage);
      st.committed = usage;
    }
  };

  // The session settings of this session: the defaults, then every valid entry on the branch in order.
  const restoreStatus = (ctx: ExtensionContext): StatusSettings => {
    let found = defaults;
    for (const entry of ctx.sessionManager.getBranch()) {
      if (entry.type !== "custom" || entry.customType !== SESSION_ENTRY) continue;
      found = statusFromEntry(entry.data, found) ?? found;
    }
    return found;
  };

  // A session change: stored with pi.appendEntry, applied at once. The settings page calls this through the rows.
  const setStatus = (patch: Partial<StatusSettings>) => {
    status = { ...status, ...patch };
    pi.appendEntry(SESSION_ENTRY, statusEntry(status));
    kick();
  };

  const refreshGit = async (cwd: string) => {
    if (gitBusy) return;
    gitBusy = true;
    try {
      const head = await pi.exec("git", ["rev-parse", "--abbrev-ref", "HEAD"], { cwd, timeout: 2000 });
      if (head.code !== 0) {
        st.git = { dirty: 0 };
      } else {
        // --no-optional-locks: a read-only status must not take .git/index.lock, or a commit at the same moment fails
        // with "Unable to create index.lock" (and a status killed by the timeout leaves the lock behind).
        const dirtyOut = await pi.exec("git", ["--no-optional-locks", "status", "--porcelain"], { cwd, timeout: 2000 });
        const dirty = dirtyOut.code === 0 ? dirtyOut.stdout.split("\n").filter((l) => l.trim() !== "").length : 0;
        st.git = { branch: head.stdout.trim(), dirty };
      }
    } catch {
      st.git = { dirty: 0 };
    } finally {
      gitBusy = false;
      kick();
    }
  };

  const clearTimers = () => {
    if (timers.success !== undefined) sched.clearTimer(timers.success);
    if (timers.sleep !== undefined) sched.clearTimer(timers.sleep);
    if (timers.typing !== undefined) sched.clearTimer(timers.typing);
    timers = {};
    st.typing = false;
    st.readCalls.clear();
  };

  const stop = () => {
    widgetShown = false;
    widgetShownKey = "";
    ticker?.stop();
    ticker = undefined;
    for (const off of unsubscribes) off();
    unsubscribes = [];
    clearTimers();
    ui = undefined;
    lastText = "";
  };

  // A new run or a prompt wakes the mascot and cancels the sleep timer.
  const wake = () => {
    st.sleeping = false;
    if (timers.sleep !== undefined) sched.clearTimer(timers.sleep);
    timers.sleep = undefined;
  };

  // The sleep timer: the mascot sleeps SLEEP_MS after the last run or the last typing. One timer is pending at most.
  const armSleep = () => {
    if (timers.sleep !== undefined) sched.clearTimer(timers.sleep);
    timers.sleep = sched.setTimer(() => {
      timers.sleep = undefined;
      st.sleeping = true;
      kick();
    }, SLEEP_MS);
  };

  // A change of the prompt text (a key or a paste). The juggling clip starts at the first change. Each later change
  // restarts the quiet period, and the clip ends TYPING_QUIET_MS after the last one. No timer runs between bursts.
  const typed = () => {
    if (!st.typing) {
      st.typing = true;
      wake();
      kick();
    }
    if (timers.typing !== undefined) sched.clearTimer(timers.typing);
    timers.typing = sched.setTimer(() => {
      timers.typing = undefined;
      st.typing = false;
      if (!st.working) armSleep();
      kick();
    }, TYPING_QUIET_MS);
  };

  // Enter on /model, /login or /settings, and ctrl+l, open the panel or the page. The hand-over to Pi's own handler
  // goes through builtInSubmit, so it is not caught again by the frame.
  const openPanel = (command: SlashCommand, editor: FrameEditor): boolean => {
    if (!current?.hasUI) return false;
    const ctx = current;
    // A panel that throws (a broken config file, a failed fetch) is reported, not left as an unhandled rejection.
    const failed = (err: unknown) => ctx.ui.notify(`/${command.name}: ${err instanceof Error ? err.message : String(err)}`, "error");
    if (command.name === "settings") {
      openSettingsPage(pi, ctx, () => editor.builtInSubmit?.("/settings")).catch(failed);
      return true;
    }
    openSlashPanel(pi, ctx, command, (text) => editor.builtInSubmit?.(text)).catch(failed);
    return true;
  };

  // The rows this extension owns on the settings page. They read and change the live session state.
  const statusRows = (): SettingRow[] => [
    {
      id: "status.mascot",
      group: "Mascot",
      label: "Mascot",
      kind: "toggle",
      help: "Shows the spidair mascot above the prompt. Hidden in ascii terminals and under 90 columns or 30 rows.",
      value: () => status.mascot,
      set: (v) => setStatus({ mascot: v === true }),
      save: { namespace: NAMESPACE, key: "mascot" },
    },
    {
      id: "status.contextWarnPct",
      group: "Status line",
      label: "Context warning from",
      kind: "number",
      min: 1,
      max: 100,
      step: 5,
      help: "The frame shows ctx NN% in the top border once the context passes this percentage.",
      value: () => status.contextWarnPct,
      set: (v) => setStatus({ contextWarnPct: typeof v === "number" ? v : status.contextWarnPct }),
      save: { namespace: NAMESPACE, key: "contextWarnPct" },
    },
    {
      id: "status.showTtft",
      group: "Status line",
      label: "Time to first token",
      kind: "toggle",
      help: "Adds ◷ time to first token to the bottom border after each answer.",
      value: () => status.showTtft,
      set: (v) => setStatus({ showTtft: v === true }),
      save: { namespace: NAMESPACE, key: "showTtft" },
    },
    {
      id: "status.elapsed",
      group: "Status line",
      label: "Elapsed timer",
      kind: "toggle",
      help: "Shows the run timer while the agent works and the last answer's duration after it stops.",
      value: () => status.elapsed,
      set: (v) => setStatus({ elapsed: v === true }),
      save: { namespace: NAMESPACE, key: "elapsed" },
    },
  ];

  // This extension's rows are registered once, at load time. session_start does not touch them.
  registerSettingRows("status-line", statusRows);

  // The welcome screen's Resume column: /resume-recent N (alt+N while the welcome shows) opens the Nth session.
  // /rename <name>: the whole rest of the line is the name, spaces kept inside, trimmed at the ends (Pi's /name
  // does the same; /rename is the name people type). No argument: show the current name.
  pi.registerCommand("rename", {
    description: "Rename this session: /rename <name> (the whole rest of the line)",
    handler: async (args: string, ctx: ExtensionCommandContext) => {
      const name = args.trim().replace(/^(["'])(.*)\1$/s, "$2").trim();
      if (!name) {
        ctx.ui.notify(`Session name: ${pi.getSessionName() ?? "(none)"}. Usage: /rename <name>`, "info");
        return;
      }
      pi.setSessionName(name);
      ctx.ui.notify(`Session renamed: ${name}`, "info");
    },
  });

  pi.registerCommand("perf", {
    description: "Measure render time and keypress delay for N seconds (default 15): /perf [seconds] [prof]",
    handler: async (args: string, ctx: ExtensionCommandContext) => {
      const secs = Math.min(120, Math.max(3, Number.parseInt(args.trim(), 10) || 15));
      const { measure, summarize, cpuProfile } = await import("./perf.ts");
      // "prof": also a CPU profile of this process for the same window (SPIDAIR_PERF_PROF_DIR, else the temp dir).
      if (/\bprof\b/.test(args)) {
        const { tmpdir } = await import("node:os");
        const { join } = await import("node:path");
        const file = join(env().SPIDAIR_PERF_PROF_DIR || tmpdir(), `spidair-perf-${Date.now()}.cpuprofile`);
        void cpuProfile(secs * 1000, file).then((f) => ctx.ui.notify(`perf profile: ${f}`, "info"), (e) => ctx.ui.notify(`perf profile failed: ${e}`, "warning"));
      }
      const ok = ui ? measure(ui.tui, secs * 1000, (s) => ctx.ui.notify(`perf (${secs}s)\n${summarize(s)}`, "info")) : false;
      ctx.ui.notify(ok ? `Measuring for ${secs}s: type normally in the prompt.` : "perf: no TUI to measure (RPC or print mode).", ok ? "info" : "warning");
    },
  });

  pi.registerCommand(RESUME_RECENT_COMMAND, {
    description: "Resume one of the recent sessions of this folder shown on the welcome screen (1-3)",
    handler: async (args: string, ctx: ExtensionCommandContext) => {
      const n = Number.parseInt(args.trim(), 10);
      let sessions = welcomeData.sessions;
      if (!sessions) {
        const { readRecentSessions } = await import("./welcome-data.ts");
        sessions = (await readRecentSessions(ctx.sessionManager.getSessionDir(), { exclude: ctx.sessionManager.getSessionFile() })).sessions;
      }
      const target = Number.isInteger(n) ? sessions[n - 1] : undefined;
      if (!target) {
        const list = sessions.map((s, i) => `${i + 1}  ${s.title}`).join("\n");
        ctx.ui.notify(list ? `Usage: /${RESUME_RECENT_COMMAND} N\n${list}` : "No earlier sessions in this folder.", "info");
        return;
      }
      // The ctx is stale after the switch; nothing runs after it.
      await ctx.switchSession(target.path);
    },
  });

  // Fills welcomeData without blocking: file reads are async, and it starts after the first frame is on screen.
  const loadWelcome = (ctx: ExtensionContext, redraw: () => void) => {
    if (welcomeLoading) return;
    welcomeLoading = true;
    const gen = welcomeGen;
    const set = (patch: Partial<WelcomeData>) => {
      if (gen !== welcomeGen) return;
      welcomeData = { ...welcomeData, ...patch };
      redraw();
    };
    setTimeout(() => {
      void (async () => {
        const data = await import("./welcome-data.ts");
        const { defaultAuthPath, defaultUsageCachePath } = await import("../usage/providers.ts");
        const e = env();
        try {
          set({ usage: data.readWelcomeUsage({ cachePath: defaultUsageCachePath(e), authPath: defaultAuthPath(e), env: e }) });
        } catch {
          set({ usage: { providers: [] } });
        }
        let dir: string | undefined;
        let file: string | undefined;
        try {
          dir = ctx.sessionManager.getSessionDir();
          file = ctx.sessionManager.getSessionFile();
        } catch {}
        const recent = dir ? await data.readRecentSessions(dir, { exclude: file }).catch(() => undefined) : undefined;
        set({ sessions: recent?.sessions ?? [], todo: recent?.todo ?? null });
      })().catch(() => {});
    }, 0);
  };

  // Called on every welcome frame; cheap until the period has passed.
  const refreshWelcomeUsage = (redraw: () => void) => {
    const now = Date.now();
    if (usageFetching || now - usageCheckedAt < WELCOME_USAGE_MAX_AGE) return;
    usageCheckedAt = now;
    usageFetching = true;
    const gen = welcomeGen;
    void (async () => {
      const data = await import("./welcome-data.ts");
      const p = await import("../usage/providers.ts");
      const e = env();
      const opts = { cachePath: p.defaultUsageCachePath(e), authPath: p.defaultAuthPath(e), env: e };
      const before = data.readWelcomeUsage(opts);
      if (before.fetchedAt === undefined || Date.now() - before.fetchedAt >= WELCOME_USAGE_MAX_AGE) {
        await p.fetchAllConnectedUsage(p.loadAuthStore(opts.authPath), e, fetch, opts.cachePath);
      }
      if (gen === welcomeGen) {
        welcomeData = { ...welcomeData, usage: data.readWelcomeUsage(opts) };
        redraw();
      }
    })()
      .catch(() => {})
      .finally(() => {
        usageFetching = false;
        clearTimeout(usageTimer);
        usageTimer = setTimeout(() => {
          if (welcomeVisible) redraw();
        }, WELCOME_USAGE_MAX_AGE);
        usageTimer.unref?.();
      });
  };

  // Loads the defaults and restores this session's settings. Runs on start, resume, fork and tree changes.
  let welcomeGlyphs: "half" | "quadrant" | "sextant" = "quadrant";
  const applySession = (ctx: ExtensionContext) => {
    const cfg = loadConfig(NAMESPACE, {
      icons: defaultIconMode(),
      contextWarnPct: DEFAULT_STATUS.contextWarnPct,
      showTtft: DEFAULT_STATUS.showTtft,
      mascot: DEFAULT_STATUS.mascot,
      elapsed: DEFAULT_STATUS.elapsed,
      mascotSize: "nano-tall",
      mascotMode: "sextant",
      // Glyphs for the welcome spider. Quadrants render in every common terminal font; sextants need a font with
      // the Symbols for Legacy Computing block (WezTerm, Kitty, recent Cascadia), and give the most detail.
      welcomeGlyphs: "auto",
    });
    welcomeGlyphs = cfg.welcomeGlyphs === "sextant" || cfg.welcomeGlyphs === "half" || cfg.welcomeGlyphs === "quadrant" ? cfg.welcomeGlyphs : autoGlyphsFor(env());
    glyphs = glyphsFor(parseIconMode(cfg.icons));
    defaults = statusFromConfig(cfg);
    mascotDefaults = mascotDefaultsFromConfig(cfg, tierIds(mascotData()));
    status = restoreStatus(ctx);
  };

  pi.on("session_start", (_event, ctx) => {
    stop();
    current = ctx;
    resetSessionMemos();
    welcomeGen++;
    welcomeData = {};
    welcomeLoading = false;
    welcomeVisible = false;
    // A new welcome (new session, /new, resume of an empty one) checks usage again; the cache age still gates the fetch.
    usageCheckedAt = 0;
    // Pi's own "Working" row sits above the frame. The bottom row already shows the spinner and time, so hide it.
    ctx.ui.setWorkingVisible(false);
    applySession(ctx);
    resetFromBranch(ctx);
    ticker = createTicker(tick, sched);
    unsubscribes.push(
      pi.events.on(MODEL_STATE_CHANNEL, (data) => {
        const parsed = parseModelState(data);
        if (parsed === undefined) return;
        st.modelState = parsed;
        kick();
      }),
      pi.events.on(THINKING_CHANNEL, (data) => {
        const parsed = parseThinking(data);
        if (parsed === undefined) return;
        st.thinking = parsed;
        kick();
      }),
      pi.events.on(SWARM_CHANNEL, (data) => {
        const waiting = typeof data === "object" && data !== null && "waiting" in data && data.waiting === true;
        st.swarm = waiting;
        kick();
      }),
      pi.events.on(SWARM_COUNT_CHANNEL, (data) => {
        const parsed = parseSwarmCount(data);
        if (parsed === undefined) return;
        st.swarmCount = { total: parsed.total, blocked: parsed.blocked };
        kick();
      }),
    );
    void refreshGit(ctx.cwd);
    if (!ctx.hasUI) return;
    ctx.ui.setHeader((tui, theme) => {
      // The spider welcome shows only while the session has no messages; it animates once, then stays static.
      // The clock starts at the first frame actually drawn: Pi draws the header only once startup finishes, and a
      // clock started at registration would have the drop half over before anything is on screen.
      let started: number | undefined;
      // The first frames come while Pi is still finishing startup (a ~250ms gap after the first one), so the drop
      // waits WELCOME_HOLD_MS before it starts, and every frame of it lands on a steady 30 fps.
      const elapsed = () => (started === undefined ? 0 : Math.max(0, sched.now() - started - welcomeHold(env())));
      let timer: unknown;
      let info: WelcomeInfo | undefined;
      // The intro runs at 50ms frames; then the spider idles (π glint, leg taps) at 120ms frames while the session
      // is still empty. The timer stops for good once the first message is in.
      const tick = () => {
        timer = undefined;
        if (!welcome(tui.terminal.columns)) return;
        tui.requestRender();
        // ~30 fps for the intro so the drop is smooth, then ~8 fps for the idle glint and taps.
        timer = sched.setTimer(tick, elapsed() < INTRO_MS ? 33 : 120);
      };
      const welcome = (width: number) =>
        options.welcome !== false &&
        width >= WELCOME_MIN_COLS && !sessionHasMessages();
      if (welcome(tui.terminal.columns)) timer = sched.setTimer(tick, 33);
      // The static layout changes only with the width, the data or the minute (ages, resets), not every frame.
      let layoutKey = "";
      let layout: WelcomeLayout | undefined;
      return {
        render: (width: number) => {
          welcomeVisible = welcome(width);
          if (!welcomeVisible) return [themed(theme, headerLine(VERSION, width, glyphs.dot))];
          info ??= welcomeInfo(current);
          started ??= sched.now();
          // The first frame goes out with the header only; the sections are read after it.
          if (current) loadWelcome(current, () => tui.requestRender());
          refreshWelcomeUsage(() => tui.requestRender());
          const t = elapsed();
          const r = renderOpts();
          const glyph = r.mode === "ascii" ? "ascii" : welcomeGlyphs;
          if (glyph === "ascii") return welcomeLines(t, width, info, glyphs.dot).map((l) => themed(theme, l));
          const art = sceneLines(t, glyph, r.color ?? "truecolor");
          const now = Date.now();
          const d = welcomeData;
          const key = `${width}:${welcomeGen}:${d.sessions !== undefined}:${d.todo !== undefined}:${d.usage?.fetchedAt ?? d.usage !== undefined}:${Math.floor(now / 60_000)}`;
          if (key !== layoutKey || !layout) {
            layoutKey = key;
            layout = welcomeLayout(width, info, d, now, glyphs.dot);
          }
          const typed = typeLayout(layout, t);
          const withText = width >= SCENE.cols + 1 + typed.gap + 20;
          const blank = " ".repeat(SCENE.cols);
          const rows = Math.max(art.length, withText ? typed.side.length : 0);
          const lines: string[] = [];
          for (let i = 0; i < rows; i++) {
            const side = withText ? typed.side[i] : undefined;
            const right = side && side.length > 0 ? `${" ".repeat(typed.gap)}${themed(theme, side)}` : "";
            lines.push(truncateToWidth(` ${art[i] ?? blank}${right}`, width));
          }
          for (const row of typed.below) lines.push(truncateToWidth(themed(theme, row), width));
          return lines;
        },
        invalidate() {},
        dispose() {
          if (timer !== undefined) sched.clearTimer(timer);
        },
      };
    });
    framed = (ctx.mode ?? "tui") === "tui";
    if (framed) {
      // The jump-to-latest hint goes on the frame's top border, not as Pi's pill over the transcript (patch-pi scroll-hint).
      (globalThis as { __spidairScrollHint?: string }).__spidairScrollHint = "status";
      // The status is in the prompt frame, so the built-in footer is replaced by an empty one.
      ctx.ui.setFooter(() => ({ render: () => [], invalidate() {} }));
      ctx.ui.setEditorComponent((tui, theme, keybindings) => {
        ui = { tui };
        return new FrameEditor(tui, theme, keybindings, {
          side: themeNow()?.fg("border", glyphs.frameSide) ?? glyphs.frameSide,
          borders: (width) => {
            lastWidth = width;
            const pair = paintFrame(sched.now(), width) ?? ["", ""];
            lastText = pair.join("\n");
            return pair;
          },
          slash: openPanel,
          edited: typed,
          models: (editor) => {
            openPanel({ name: "model", arg: "" }, editor);
          },
          // alt+1..3 resume a session from the welcome's Resume column, only while the welcome shows.
          // A click on the "↓ new below · ctrl+end" hint jumps to the end, as ctrl+end and Pi's pill do.
          topBorderClick: (x, width) => {
            if ((globalThis as { __spidairScrolledUp?: boolean }).__spidairScrolledUp !== true) return false;
            const span = scrollHintColumns(width);
            if (!span || x < span[0] || x >= span[1]) return false;
            const t = ui?.tui as { scrollToBottom?: () => void } | undefined;
            if (typeof t?.scrollToBottom !== "function") return false;
            t.scrollToBottom();
            return true;
          },
          altDigit: (n, editor) => {
            if (!welcomeVisible || n > RESUME_SLOTS || !welcomeData.sessions?.[n - 1]) return false;
            if (sessionHasMessages()) return false;
            editor.builtInSubmit?.(`/${RESUME_RECENT_COMMAND} ${n}`);
            return true;
          },
        });
      });
    } else {
      ctx.ui.setFooter((tui) => {
        ui = { tui };
        return {
          render: (width: number) => {
            lastWidth = width;
            const line = paintFallback(sched.now(), width);
            lastText = line;
            return [line];
          },
          invalidate() {},
          dispose() {
            if (ui?.tui === tui) ui = undefined;
          },
        };
      });
    }
    // A prompt saved by a double ctrl+c in this session goes back into the editor.
    if (framed) restoreDraft(ctx);
    // The TUI renders the new prompt or footer right after the factory, so no redraw is requested here.
    if (ui && current) {
      const now = sched.now();
      lastText = statusText(now);
      const next = nextFrameMs(now);
      if (next !== undefined) ticker?.start(next);
    }
  });

  // The branch changed (a fork, or a move in the tree): the settings and the totals follow the new branch.
  pi.on("session_tree", (_event, ctx) => {
    current = ctx;
    resetSessionMemos();
    applySession(ctx);
    resetFromBranch(ctx);
    kick();
  });

  pi.on("session_shutdown", () => stop());

  pi.on("agent_start", (_event, ctx) => {
    current = ctx;
    wake();
    st.working = true;
    st.run = zeroTotals();
    st.runStart = sched.now();
    st.errored = false;
    st.success = false;
    st.thinkingPhase = false;
    if (timers.success !== undefined) sched.clearTimer(timers.success);
    timers.success = undefined;
    kick();
  });

  pi.on("agent_end", (_event, ctx) => {
    current = ctx;
    st.working = false;
    st.readCalls.clear();
    st.thinkingPhase = false;
    st.lastRunMs = st.runStart === undefined ? undefined : sched.now() - st.runStart;
    st.runStart = undefined;
    if (!st.errored) {
      st.success = true;
      timers.success = sched.setTimer(() => {
        st.success = false;
        kick();
      }, SUCCESS_MS);
    }
    armSleep();
    void refreshGit(ctx.cwd);
    kick();
  });

  // ui_prompt_start / ui_prompt_end: an extension dialog waits for the user.
  pi.on("ui_prompt_start", (_event, ctx) => {
    current = ctx;
    st.blocked = true;
    kick();
  });
  pi.on("ui_prompt_end", (_event, ctx) => {
    current = ctx;
    st.blocked = false;
    kick();
  });

  // A failed tool call shows the error mascot until the next run. A read in progress shows the reading mascot.
  pi.on("tool_execution_start", (event, ctx) => {
    current = ctx;
    if (event.toolName === "read") {
      st.readCalls.add(event.toolCallId);
      kick();
    }
  });
  pi.on("tool_execution_end", (event, ctx) => {
    current = ctx;
    st.readCalls.delete(event.toolCallId);
    if (event.isError) st.errored = true;
    kick();
  });

  // Pi emits message_start only after the provider starts streaming, so the request time is taken earlier.
  // before_provider_request fires just before the request is sent (extensions.md, Events).
  let requestStart: number | undefined;
  pi.on("before_provider_request", () => {
    requestStart = sched.now();
  });

  pi.on("message_start", (event, ctx) => {
    current = ctx;
    if (event.message.role !== "assistant") return;
    st.inFlight = (event.message as AssistantMessage).usage;
    st.streamStart = requestStart ?? sched.now();
    requestStart = undefined;
    st.firstToken = undefined;
    kick();
  });

  pi.on("message_update", (event, ctx) => {
    current = ctx;
    if (event.message.role !== "assistant") return;
    st.inFlight = (event.message as AssistantMessage).usage;
    const type = event.assistantMessageEvent.type;
    if (st.firstToken === undefined && type.endsWith("_delta")) {
      st.firstToken = sched.now();
    }
    // A thinking block shows the thinking mascot; visible text ends it.
    if (type.startsWith("thinking")) st.thinkingPhase = true;
    if (type.startsWith("text")) st.thinkingPhase = false;
    kick();
  });

  pi.on("message_end", (event, ctx) => {
    current = ctx;
    usageMemo = undefined;
    hasMessages = true;
    if (event.message.role !== "assistant") return;
    const message = event.message as AssistantMessage;
    const usage = message.usage;
    addUsage(st.totals, usage);
    addUsage(st.run, usage);
    st.committed = usage;
    st.inFlight = undefined;
    st.timing = computeTiming({
      startMs: st.streamStart,
      firstTokenMs: st.firstToken,
      endMs: sched.now(),
      outputTokens: usage.output,
    });
    st.streamStart = undefined;
    st.firstToken = undefined;
    if (message.stopReason === "error") st.errored = true;
    kick();
  });

  pi.on("model_select", (_event, ctx) => {
    current = ctx;
    kick();
  });

  pi.on("thinking_level_select", (_event, ctx) => {
    current = ctx;
    kick();
  });
  return { mascotState };
}

export default function (pi: ExtensionAPI) {
  createStatusLine(pi);
}


// Facts for the welcome header: extensions come from the launcher's -e arguments, context files from the prompt.
function welcomeInfo(ctx: ExtensionContext | undefined): WelcomeInfo {
  const extensions = process.argv.filter((a) => a === "-e" || a === "--extension").length;
  // Files the launcher appends (config/AGENTS.md) count too, as Pi's own [Context] listing does.
  let contextFiles = process.argv.filter((a) => a === "--append-system-prompt").length;
  try {
    contextFiles += (ctx?.getSystemPrompt().match(/<project_instructions path=/g) ?? []).length;
  } catch {}
  return { version: VERSION, model: ctx?.model?.id, extensions, contextFiles };
}

export { autoGlyphs as autoWelcomeGlyphs } from "./boot.ts";

// The first frames arrive while Pi is still finishing startup, so the drop waits this long before it starts.
export const WELCOME_HOLD_MS = 300;

// After the boot animation (the spider climbs out with the session), the welcome spider waits for the climb to end and
// then drops back in, so there is only ever one spider on screen.
function welcomeHold(env: Record<string, string | undefined>): number {
  return env.SPIDAIR_BOOT_FILE ? WELCOME_HOLD_MS + BOOT.climbMs : WELCOME_HOLD_MS;
}
