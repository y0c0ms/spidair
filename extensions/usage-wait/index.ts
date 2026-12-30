// usage-wait: a run that ends on the provider's usage limit (a Claude subscription's 5-hour window, a 429 that Pi's own
// retries give up on) waits for the limit to reset and then continues the work by itself, like omp's waitForUsageReset.
// agent_end records the error; agent_settled decides, because Pi may still retry until the run is final.
// The reset is the latest exhausted window the usage provider reports, else a reset time in the error text, else a
// probe after 15 minutes (logic.ts). The wait is one timer; the status line is refreshed once a minute. Any user input
// cancels a pending resume. A resume sends one message that starts a turn; if that turn hits the limit again, the cycle
// repeats, up to MAX_CYCLES resumes in a row. Past the cap (setting maxWaitHours) the extension only reports.
// Away mode reads USAGE_WAIT_CHANNEL so its keep-going reminder waits for the resume (extensions/away). A run without a
// UI (-p) is held in agent_settled until the resume, as bg-jobs holds a run for its jobs.
// Settings: the user settings file, namespace "usage-wait": enabled (/usage-wait on|off), maxWaitHours (default 8).
// Pi APIs: pi.on("agent_end" | "agent_settled" | "input" | "session_start" | "session_shutdown"), pi.sendMessage(..., { triggerTurn }),
// pi.registerCommand, pi.events, ctx.ui.setStatus / notify, ctx.isIdle(), ctx.model.
import type { AssistantMessage } from "@earendil-works/pi-ai";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { loadConfig, saveConfigValue, userConfigPath } from "../_shared/config.ts";
import { defaultAuthPath, fetchProviderUsage, loadAuthStore, resolveConnectedProviders, type UsageWindow } from "../usage/providers.ts";
import { clockTime, DEFAULT_CAP_HOURS, MAX_CYCLES, isUsageLimit, planResume, resumeStatus, type ResumePlan } from "./logic.ts";

export const USAGE_WAIT_MESSAGE = "spidair-usage-wait";
export const USAGE_WAIT_STATUS = "spidair-usage-wait";
export const USAGE_WAIT_CHANNEL = "spidair:usage-wait";
export const USAGE_WAIT_NAMESPACE = "usage-wait";
const STATUS_REFRESH_MS = 60_000;
const RESUME_TEXT =
  "The provider's usage limit has reset. Continue the previous task from where it stopped; do not repeat finished steps.";

export interface UsageWaitOptions {
  now?: () => number;
  /** The usage windows of a provider id. Default: the live usage of the connected provider with that id. */
  usageWindows?: (providerId: string) => Promise<UsageWindow[]>;
}

interface Pending {
  at: number;
  source: ResumePlan["source"];
  timer: ReturnType<typeof setTimeout>;
  ticker?: ReturnType<typeof setInterval>;
  /** Resolves when the wait ends (resume sent, cancelled, or shut down). */
  finish: () => void;
  done: Promise<void>;
}

async function liveUsageWindows(providerId: string): Promise<UsageWindow[]> {
  const provider = resolveConnectedProviders(loadAuthStore(defaultAuthPath())).find((p) => p.id === providerId);
  if (!provider) return [];
  const result = await fetchProviderUsage(provider);
  return result.status === "ok" ? (result.windows ?? []) : [];
}

const errorText = (err: unknown): string => (err instanceof Error ? err.message : String(err));

export function createUsageWait(pi: ExtensionAPI, opts: UsageWaitOptions = {}) {
  const cfg = loadConfig(USAGE_WAIT_NAMESPACE, { enabled: true, maxWaitHours: DEFAULT_CAP_HOURS });
  let enabled = cfg.enabled !== false;
  const configuredHours = Number(cfg.maxWaitHours);
  const capHours = Number.isFinite(configuredHours) ? Math.max(0, configuredHours) : DEFAULT_CAP_HOURS;
  const now = opts.now ?? (() => Date.now());
  const windowsOf = opts.usageWindows ?? liveUsageWindows;
  let ctxRef: ExtensionContext | undefined;
  // The error text of the run that just ended on a usage limit. agent_settled decides and then clears it.
  let limitText: string | undefined;
  let pending: Pending | undefined;
  // Resumes sent in a row, and when the row's first limit was seen: the cap counts the total wait from there.
  let resumes = 0;
  let since: number | undefined;
  // Bumped by every user input, so a decision that waited on the network does not schedule after one.
  let inputs = 0;

  // Away mode waits instead of nudging while a resume is pending or a run is about to be resumed.
  const publish = () => pi.events?.emit?.(USAGE_WAIT_CHANNEL, { waiting: limitText !== undefined || pending !== undefined });
  const showStatus = () => {
    if (!ctxRef?.hasUI) return;
    ctxRef.ui.setStatus(USAGE_WAIT_STATUS, pending ? resumeStatus(pending.at, now()) : undefined);
  };
  const notify = (text: string, type: "info" | "warning" | "error" = "info") => {
    if (ctxRef?.hasUI) ctxRef.ui.notify(text, type);
  };
  const resetEpisode = () => {
    resumes = 0;
    since = undefined;
  };
  // Clears the timers and releases a headless wait. No UI, no publish: safe at shutdown.
  const drop = () => {
    if (!pending) return;
    clearTimeout(pending.timer);
    clearInterval(pending.ticker);
    pending.finish();
    pending = undefined;
  };
  const clearPending = () => {
    drop();
    showStatus();
    publish();
  };
  const cancel = (note: string): boolean => {
    if (!pending) return false;
    resetEpisode();
    clearPending();
    notify(note);
    return true;
  };
  const giveUp = (why: string) => {
    resetEpisode();
    notify(`usage-wait: not resuming, ${why}. Continue by hand.`, "warning");
  };

  // The timer fires: send the resume if the agent is idle. A busy agent already has work going; nothing is sent.
  const fire = () => {
    const idle = ctxRef?.isIdle?.() ?? true;
    if (idle) {
      resumes += 1;
      pi.sendMessage({ customType: USAGE_WAIT_MESSAGE, content: RESUME_TEXT, display: true }, { triggerTurn: true });
    }
    clearPending();
    if (!idle) notify("usage-wait: the agent is busy, so no resume was sent");
  };

  // Returns the wait's end, for a run without a UI to hold on to.
  const schedule = (plan: ResumePlan): Promise<void> => {
    let finish!: () => void;
    const done = new Promise<void>((resolve) => (finish = resolve));
    pending = { at: plan.at, source: plan.source, timer: setTimeout(fire, Math.max(0, plan.at - now())), finish, done };
    pending.ticker = setInterval(showStatus, STATUS_REFRESH_MS);
    pending.ticker.unref?.();
    showStatus();
    publish();
    return done;
  };

  // The run ended on a limit and Pi gave up on it: find the reset, then wait or report.
  const decide = async (text: string, ctx: ExtensionContext): Promise<void> => {
    if (pending) clearPending();
    const start = (since ??= now());
    if (resumes >= MAX_CYCLES) {
      giveUp(`the limit was hit again after ${MAX_CYCLES} resumes`);
      return;
    }
    const epoch = inputs;
    const windows = await windowsOf(ctx.model?.provider ?? "").catch(() => [] as UsageWindow[]);
    if (inputs !== epoch) return;
    const plan = planResume({ windows, errorText: text, now: now(), resumes });
    if (plan.at - start > capHours * 3_600_000) {
      giveUp(`the reset is at ${clockTime(plan.at)}, past the ${capHours} h wait cap`);
      return;
    }
    const done = schedule(plan);
    // Without a UI the process would end with this run: hold the run until the resume, as bg-jobs holds a run for its jobs.
    if (!ctx.hasUI) await done;
  };

  pi.on("session_start", (_event, ctx) => {
    ctxRef = ctx;
  });

  pi.on("session_shutdown", () => {
    drop();
  });

  pi.on("agent_end", (event, ctx) => {
    ctxRef = ctx;
    const last = event.messages.filter((m): m is AssistantMessage => m.role === "assistant").at(-1);
    limitText = enabled && last && isUsageLimit(last, ctx.model?.contextWindow ?? 0) ? (last.errorMessage ?? "") : undefined;
    publish();
  });

  pi.on("agent_settled", async (event, ctx) => {
    ctxRef = ctx;
    const text = limitText;
    try {
      if (text === undefined) {
        if (!pending) resetEpisode();
      } else if (!event.aborted) {
        await decide(text, ctx);
      }
    } finally {
      limitText = undefined;
      publish();
    }
  });

  // The user typed something: they are back, and a pending resume is dropped (noted once, by cancel).
  pi.on("input", (event, ctx) => {
    ctxRef = ctx;
    if (event.source === "extension") return undefined;
    inputs += 1;
    cancel("usage-wait: the pending resume was cancelled because you sent a message.");
    return undefined;
  });

  const describe = (): string => {
    if (!enabled) return "Usage wait is off: a usage limit ends the run as before. /usage-wait on turns it back on.";
    if (pending) return `Usage wait is on: ${resumeStatus(pending.at, now())}, reset from the ${pending.source}. /usage-wait cancel drops it.`;
    return `Usage wait is on, nothing pending. A run that ends on a usage limit waits for the reset and resumes (up to ${MAX_CYCLES} resumes; past ${capHours} h it only reports).`;
  };

  pi.registerCommand("usage-wait", {
    description: "Usage limit: /usage-wait shows the state; off | on save the preference; cancel drops a pending resume",
    handler: async (args, ctx) => {
      ctxRef = ctx;
      const a = args.trim();
      if (a === "" || a === "status") {
        ctx.ui.notify(describe(), "info");
        return;
      }
      if (a === "cancel") {
        if (!cancel("usage-wait: the pending resume is dropped.")) ctx.ui.notify("No usage-limit resume is pending.", "info");
        return;
      }
      if (a !== "on" && a !== "off") {
        ctx.ui.notify(`usage-wait: "${a}" is not an option: use on, off, cancel or status`, "error");
        return;
      }
      try {
        saveConfigValue(USAGE_WAIT_NAMESPACE, "enabled", a === "on", userConfigPath());
      } catch (err) {
        ctx.ui.notify(`usage-wait not saved: ${errorText(err)}`, "error");
        return;
      }
      enabled = a === "on";
      if (!enabled) cancel("usage-wait: the pending resume is dropped (usage wait is off).");
      ctx.ui.notify(describe(), "info");
    },
  });

}

export default function usageWait(pi: ExtensionAPI): void {
  createUsageWait(pi);
}
