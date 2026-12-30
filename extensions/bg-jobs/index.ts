// bg-jobs: bash that does not block the agent. A command waits in the foreground up to the threshold (default 30s,
// or at once with background: true), then keeps running as a job; the tool returns, the agent goes on, and the job's
// result arrives as a message when it ends (it starts a turn when the agent is idle, or steers in when it is busy).
// There is no job tool: the backgrounded reply names the output file and `spidair-job cancel <id>`, which this bash
// tool answers itself (no shell). A command that only sleeps to wait for a job is not run (pollGuard). In a run without
// a UI (-p, subagent children) the run does not end while a job runs: agent_settled waits for it (headlessWaitMin, default
// 30) so its result arrives as a new turn instead of being lost when the process exits.
// A one-line bar above the prompt lists the running jobs; /jobs lists them, /jobs cancel <id> stops one.
// The `bash` name is kept, so secret-guard, cc-safety-net and the view-mode rows still apply to it.
// Pi APIs: createBashToolDefinition (core/tools/bash), pi.registerTool (same name overrides the built-in),
// pi.sendMessage(..., { triggerTurn, deliverAs }) (deferred while agent_settled handlers run), pi.registerMessageRenderer,
// ctx.ui.setWidget, session_shutdown.
import { mkdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createBashToolDefinition, type ExtensionAPI, type ExtensionContext } from "@earendil-works/pi-coding-agent";
import { Text, truncateToWidth } from "@earendil-works/pi-tui";
import { Type } from "typebox";
import { loadConfig } from "../_shared/config.ts";
import { backgroundNotice, barText, jobTailLines, completionText, fmtElapsed, JobManager, lastLines, parseJobCommand, pollGuard, type JobResult } from "./jobs.ts";

export const JOB_MESSAGE = "bg-job";
export const JOBS_WIDGET = "spidair-jobs";
export const JOBS_CHANNEL = "spidair:jobs";
export const DEFAULT_THRESHOLD_SEC = 30;
export const DEFAULT_HEADLESS_WAIT_MIN = 30;
export const HEADLESS_STOP = "stopped: the run had no UI and reached the background wait limit";

const textOf = (r: { content?: Array<{ type: string; text?: string }> }) =>
  (r.content ?? []).map((c) => (c.type === "text" ? (c.text ?? "") : "")).join("\n");

const BashParams = Type.Object({
  command: Type.String({ description: "Bash command to execute" }),
  timeout: Type.Optional(Type.Number({ description: "Timeout in seconds (optional, no default timeout). Applies in the background too." })),
  background: Type.Optional(
    Type.Boolean({
      description:
        "Run as a background job right away and return at once. Use for builds, test suites, servers and long waits; its result is sent to you when it ends.",
    }),
  ),
});

export function createBgJobs(pi: ExtensionAPI, opts: { thresholdSec?: number; now?: () => number; logDir?: string; headlessWaitMs?: number } = {}) {
  const cfg = loadConfig("bg-jobs", { thresholdSec: DEFAULT_THRESHOLD_SEC, enabled: true, headlessWaitMin: DEFAULT_HEADLESS_WAIT_MIN });
  if (cfg.enabled === false) return undefined;
  const thresholdMs = Math.max(0, (opts.thresholdSec ?? cfg.thresholdSec) * 1000);
  const now = opts.now ?? Date.now;
  const headlessWaitMs = opts.headlessWaitMs ?? Math.max(0, Number(cfg.headlessWaitMin ?? DEFAULT_HEADLESS_WAIT_MIN)) * 60_000;
  // One folder per process, so parallel runs never share job numbers' files.
  const logDir = opts.logDir ?? join(tmpdir(), "spidair-jobs", String(process.pid));
  const writeLog = (path: string | undefined, text: string) => {
    if (!path) return;
    try {
      writeFileSync(path, text);
    } catch {
      // A missing log only costs the peek; the result still arrives as a message.
    }
  };
  const jobs = new JobManager(now);
  const inner = new Map<string, ReturnType<typeof createBashToolDefinition>>();
  let ctxRef: ExtensionContext | undefined;
  let ticker: ReturnType<typeof setInterval> | undefined;
  let tuiRef: { requestRender(): void } | undefined;
  let barShown = false;

  const bashFor = (cwd: string) => {
    let def = inner.get(cwd);
    if (!def) inner.set(cwd, (def = createBashToolDefinition(cwd)));
    return def;
  };

  const refreshBar = () => {
    const ui = ctxRef?.hasUI ? ctxRef.ui : undefined;
    if (!ui) return;
    const running = jobs.running();
    if (running.length === 0) {
      if (barShown) ui.setWidget(JOBS_WIDGET, undefined);
      barShown = false;
      if (ticker) clearInterval(ticker);
      ticker = undefined;
      return;
    }
    if (barShown) return;
    barShown = true;
    ui.setWidget(
      JOBS_WIDGET,
      (tui, theme) => (tuiRef = tui, {
        render: (width: number) => {
          const running = jobs.running();
          const t = barText(running, now());
          if (!t) return [];
          return [
            truncateToWidth(`${theme.fg("accent", "⚙ ")}${theme.fg("muted", t)}`, width),
            ...jobTailLines(running).map((l) => truncateToWidth(theme.fg("dim", l), width)),
          ];
        },
        invalidate() {},
      }),
      { placement: "aboveEditor" },
    );
    if (!ticker) {
      // The elapsed times tick once a second.
      ticker = setInterval(() => tuiRef?.requestRender(), 1000);
      ticker.unref();
    }
  };
  jobs.onChange(refreshBar);
  // Running-job count for other extensions (away mode waits instead of nudging while a job will report anyway).
  let lastRunning = -1;
  jobs.onChange(() => {
    const n = jobs.running().length;
    if (n === lastRunning) return;
    lastRunning = n;
    pi.events?.emit?.(JOBS_CHANNEL, { running: n });
  });

  const deliver = (id: number) => {
    const job = jobs.get(id);
    if (!job) return;
    const idle = ctxRef?.isIdle?.() ?? true;
    pi.sendMessage(
      { customType: JOB_MESSAGE, content: completionText(job), display: true, details: { id: job.id, state: job.state, command: job.command, ms: (job.endedAt ?? 0) - job.startedAt } },
      idle ? { triggerTurn: true } : { triggerTurn: true, deliverAs: "steer" },
    );
  };

  pi.on("session_start", (_e, ctx) => {
    ctxRef = ctx;
    refreshBar();
  });
  pi.on("session_shutdown", () => {
    jobs.cancelAll();
    if (ticker) clearInterval(ticker);
  });

  // Without a UI (-p, subagent children) the run ends when the agent stops, and the process exits with it: a running
  // job would be lost. Pi awaits agent_settled handlers and defers messages sent meanwhile to a new turn, so waiting
  // here keeps the run open and each job's result (deliver) starts that turn. The wait is bounded; past it the jobs are
  // stopped and the agent is told so in the same message.
  pi.on("agent_settled", async (_e, ctx) => {
    if (ctx?.hasUI) return;
    const running = jobs.running();
    if (running.length === 0) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const limit = new Promise<"limit">((r) => (timer = setTimeout(() => r("limit"), headlessWaitMs)));
    const first = await Promise.race([Promise.race(running.map((j) => j.done)), limit]);
    clearTimeout(timer);
    if (first === "limit") {
      for (const j of jobs.running()) {
        j.stoppedBy = HEADLESS_STOP;
        jobs.cancel(j.id);
      }
      await Promise.all(running.map((j) => j.done));
    }
  });

  const jobCommand = (verb: "list" | "status" | "cancel", id?: number): string => {
    if (verb === "list") {
      const all = jobs.all();
      return all.length ? all.map((j) => `#${j.id} ${j.state} ${fmtElapsed((j.endedAt ?? now()) - j.startedAt)} ${j.command.split("\n")[0]}`).join("\n") : "No jobs.";
    }
    const job = id === undefined ? undefined : jobs.get(id);
    if (!job) return `No job #${id ?? "?"}. spidair-job list shows them.`;
    if (verb === "cancel") return jobs.cancel(job.id) ? `Cancelling job #${job.id}; its result arrives as a message.` : `Job #${job.id} is ${job.state}.`;
    const tail = lastLines(job.result?.text ?? job.output, 20).join("\n");
    const more = job.state === "running" ? "\nStill running; the result arrives as a message by itself." : "";
    return `#${job.id} ${job.state} ${fmtElapsed((job.endedAt ?? now()) - job.startedAt)}\n${tail}${more}`;
  };

  pi.registerTool({
    name: "bash",
    label: "bash",
    description:
      `Execute a bash command in the current working directory. Returns stdout and stderr. A command still running after ${Math.round(thresholdMs / 1000)}s becomes a background job: ` +
      "the call returns, you keep working, and the result is sent to you as a message when it ends. Set background: true to background at once. " +
      "Never wait for a job (no sleep loops); spidair-job status|cancel <id> and spidair-job list are answered by this tool.",
    promptSnippet: "Execute bash commands (long ones run in the background)",
    parameters: BashParams,
    async execute(toolCallId, params, signal, onUpdate, ctx) {
      ctxRef = ctx;
      const say = (text: string) => ({ content: [{ type: "text" as const, text }], details: undefined });
      const jc = parseJobCommand(params.command);
      if (jc) return say(jobCommand(jc.verb, jc.id));
      const guarded = pollGuard(params.command, jobs.running());
      if (guarded) return say(guarded);
      const def = bashFor(ctx.cwd);
      const abort = new AbortController();
      // Esc while the call is in the foreground stops the command, as before.
      const onTurnAbort = () => abort.abort();
      signal?.addEventListener("abort", onTurnAbort, { once: true });
      let backgrounded: number | undefined;
      const startedAt = now();
      const run: Promise<JobResult> = def
        .execute(
          toolCallId,
          { command: params.command, timeout: params.timeout },
          abort.signal,
          (partial) => {
            if (backgrounded === undefined) {
              onUpdate?.(partial);
              return;
            }
            const text = textOf(partial as never);
            jobs.setOutput(backgrounded, text);
            writeLog(jobs.get(backgrounded)?.logPath, text);
          },
          ctx,
        )
        .then((r) => ({ text: textOf(r as never), isError: Boolean((r as { isError?: boolean }).isError) }))
        .catch((err: unknown) => ({ text: err instanceof Error ? err.message : String(err), isError: true }));

      const waitMs = params.background ? 0 : params.timeout ? Math.min(thresholdMs, Math.max(0, params.timeout * 1000 - 1000)) : thresholdMs;
      let timer: ReturnType<typeof setTimeout> | undefined;
      const wait = new Promise<"bg">((r) => (timer = setTimeout(() => r("bg"), waitMs)));
      const first = await Promise.race([run, wait]);
      clearTimeout(timer);
      if (first !== "bg") {
        signal?.removeEventListener("abort", onTurnAbort);
        if (first.isError) throw new Error(first.text);
        return { content: [{ type: "text", text: first.text }], details: undefined };
      }
      // Background it: the turn's Esc no longer reaches it; /jobs cancel or spidair-job cancel does.
      signal?.removeEventListener("abort", onTurnAbort);
      const job = jobs.start(params.command, abort, run, startedAt);
      backgrounded = job.id;
      try {
        mkdirSync(logDir, { recursive: true });
        job.logPath = join(logDir, `${job.id}.log`);
        writeLog(job.logPath, job.output);
      } catch {
        job.logPath = undefined;
      }
      job.done.then((j) => writeLog(j.logPath, j.result?.text ?? j.output)).catch(() => {});
      // sendMessage throws once the session is gone (shutdown cancels running jobs): there is nobody left to tell.
      job.done.then(() => deliver(job.id)).catch(() => {});
      return {
        content: [{ type: "text", text: backgroundNotice(job, now() - startedAt, params.timeout) }],
        details: { job: job.id, backgrounded: true },
      };
    },
  });

  pi.registerMessageRenderer<{ id: number; state: string; command: string; ms: number }>(JOB_MESSAGE, (message, _o, theme) => {
    const d = message.details;
    const glyph = d?.state === "done" ? theme.fg("success", "●") : d?.state === "cancelled" ? theme.fg("warning", "●") : theme.fg("error", "●");
    const tail = lastLines(typeof message.content === "string" ? message.content : "", 3).slice(1);
    const head = `${glyph} ${theme.bold("job")} ${theme.fg("accent", `#${d?.id}`)} ${theme.fg("muted", d?.command?.split("\n")[0] ?? "")}  ${theme.fg("dim", `${d?.state} · ${fmtElapsed(d?.ms ?? 0)}`)}`;
    return new Text([head, ...tail.map((l) => theme.fg("dim", `  ${l}`))].join("\n"), 1, 0);
  });

  pi.registerCommand("jobs", {
    description: "Background jobs: /jobs lists them, /jobs cancel <id> stops one",
    handler: async (args, ctx) => {
      const [verb, id] = args.trim().split(/\s+/);
      if (verb === "cancel" && id) {
        ctx.ui.notify(jobs.cancel(Number(id)) ? `Cancelling job #${id}.` : `No running job #${id}.`, "info");
        return;
      }
      const all = jobs.all();
      ctx.ui.notify(all.length ? all.map((j) => `#${j.id} ${j.state} ${fmtElapsed((j.endedAt ?? now()) - j.startedAt)}  ${j.command.split("\n")[0]}`).join("\n") : "No background jobs.", "info");
    },
  });

  return { jobs };
}

export default function bgJobs(pi: ExtensionAPI): void {
  createBgJobs(pi);
}
