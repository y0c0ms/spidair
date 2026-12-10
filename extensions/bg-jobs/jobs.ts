// Background jobs: a command that runs past the foreground wait keeps running here, and the agent goes on working.
// Pure bookkeeping (no Pi imports) so it can be tested: register, output tail, settle, cancel, wait.
export type JobState = "running" | "done" | "failed" | "cancelled" | "timeout";

export interface JobResult {
  text: string;
  isError: boolean;
}

export interface Job {
  id: number;
  command: string;
  startedAt: number;
  endedAt?: number;
  state: JobState;
  output: string;
  result?: JobResult;
  /** File the job's output is written to while it runs (the agent can read it once; it never needs to poll). */
  logPath?: string;
  /** Set when the harness stopped it (the headless wait limit), so the completion message can say why. */
  stoppedBy?: string;
  abort: AbortController;
  done: Promise<Job>;
}

export const OUTPUT_KEEP_CHARS = 200_000;

export function stateOf(r: JobResult, aborted: boolean): JobState {
  if (!r.isError) return "done";
  if (aborted) return "cancelled";
  if (/Command timed out after/i.test(r.text)) return "timeout";
  return "failed";
}

export class JobManager {
  #next = 1;
  #jobs = new Map<number, Job>();
  #listeners = new Set<() => void>();
  private readonly now: () => number;
  constructor(now: () => number = Date.now) {
    this.now = now;
  }

  onChange(fn: () => void): () => void {
    this.#listeners.add(fn);
    return () => this.#listeners.delete(fn);
  }
  #emit() {
    for (const fn of this.#listeners) fn();
  }

  // `run` settles with the command's result; it must not throw (wrap errors into a JobResult).
  start(command: string, abort: AbortController, run: Promise<JobResult>, startedAt = this.now()): Job {
    const id = this.#next++;
    let resolveDone!: (j: Job) => void;
    const done = new Promise<Job>((r) => (resolveDone = r));
    const job: Job = { id, command, startedAt, state: "running", output: "", abort, done };
    this.#jobs.set(id, job);
    // A run that breaks the contract and rejects still ends the job, and a listener that throws never leaves `done`
    // pending (a job.wait would hang until its timeout).
    void run
      .catch((err: unknown): JobResult => ({ text: err instanceof Error ? err.message : String(err), isError: true }))
      .then((result) => {
        job.result = result;
        job.endedAt = this.now();
        job.state = stateOf(result, abort.signal.aborted);
        try {
          this.#emit();
        } finally {
          resolveDone(job);
        }
      });
    this.#emit();
    return job;
  }

  append(id: number, text: string) {
    const job = this.#jobs.get(id);
    if (!job || job.state !== "running") return;
    job.output = (job.output + text).slice(-OUTPUT_KEEP_CHARS);
  }
  // Pi's bash updates carry the whole output so far (a snapshot), not a delta: replace, never append.
  setOutput(id: number, snapshot: string) {
    const job = this.#jobs.get(id);
    if (!job || job.state !== "running") return;
    job.output = snapshot.slice(-OUTPUT_KEEP_CHARS);
  }

  get(id: number): Job | undefined {
    return this.#jobs.get(id);
  }
  running(): Job[] {
    return [...this.#jobs.values()].filter((j) => j.state === "running");
  }
  all(): Job[] {
    return [...this.#jobs.values()];
  }

  cancel(id: number): boolean {
    const job = this.#jobs.get(id);
    if (!job || job.state !== "running") return false;
    job.abort.abort();
    return true;
  }
  cancelAll() {
    for (const j of this.running()) j.abort.abort();
  }

  // Resolves with the job when it ends, or undefined after timeoutMs / on abort.
  async wait(id: number, timeoutMs: number, signal?: AbortSignal): Promise<Job | undefined> {
    const job = this.#jobs.get(id);
    if (!job) return undefined;
    if (job.state !== "running") return job;
    if (signal?.aborted) return undefined;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const t = new Promise<undefined>((r) => (timer = setTimeout(() => r(undefined), timeoutMs)));
    const a = new Promise<undefined>((r) => signal?.addEventListener("abort", () => r(undefined), { once: true }));
    try {
      return await Promise.race([job.done, t, a]);
    } finally {
      clearTimeout(timer);
    }
  }
}

export function lastLines(text: string, n: number): string[] {
  return text.split("\n").filter((l) => l.trim() !== "").slice(-n);
}

export function fmtElapsed(ms: number): string {
  const s = Math.floor(ms / 1000);
  return s < 60 ? `${s}s` : `${Math.floor(s / 60)}m${String(s % 60).padStart(2, "0")}s`;
}

const short = (cmd: string, n = 40) => {
  const line = cmd.split("\n")[0].trim();
  return line.length > n ? `${line.slice(0, n - 1)}…` : line;
};

// One line for the bar above the prompt: "⚙ 2 commands running in the background · #3 npm test 1m12s · …".
export function barText(jobs: readonly Job[], now: number, max = 3): string | undefined {
  if (jobs.length === 0) return undefined;
  const parts = jobs.slice(0, max).map((j) => `#${j.id} ${short(j.command)} ${fmtElapsed(now - j.startedAt)}`);
  const more = jobs.length > max ? ` · +${jobs.length - max}` : "";
  return `${jobs.length} command${jobs.length === 1 ? "" : "s"} running in the background · ${parts.join(" · ")}${more}`;
}

// One line per running job under the bar: its newest output line, so a long command visibly makes progress.
export function jobTailLines(jobs: readonly Job[], max = 3): string[] {
  return jobs.slice(0, max).map((j) => {
    const last = lastLines(j.output, 1)[0];
    return `  #${j.id} ${last ? last.trim().slice(0, 200) : "(no output yet)"}`;
  });
}

// What the agent is told when a job ends (the follow-up message).
export function completionText(job: Job, tailLines = 40): string {
  const took = fmtElapsed((job.endedAt ?? job.startedAt) - job.startedAt);
  const why = job.stoppedBy ? ` (${job.stoppedBy})` : "";
  const head = `Background job #${job.id} ${job.state === "done" ? "finished" : job.state}${why} after ${took}: ${short(job.command, 80)}`;
  const body = job.result?.text ?? job.output;
  const lines = body.split("\n");
  const tail = lines.length > tailLines ? [`[last ${tailLines} of ${lines.length} lines]`, ...lines.slice(-tailLines)] : lines;
  return `${head}\n${tail.join("\n")}`;
}

export function backgroundNotice(job: Job, afterMs: number, timeoutSec: number | undefined): string {
  const deadline = timeoutSec ? ` It is still killed after ${timeoutSec}s in total.` : "";
  const log = job.logPath ? ` Output so far: ${job.logPath}.` : "";
  return (
    `Moved to background as job #${job.id} after ${fmtElapsed(afterMs)}; it keeps running.${deadline}${log} ` +
    "Its result arrives as a message by itself when it ends: do not poll (no sleep, tail or ps loops). Do other independent work, " +
    `or end your reply. To stop it: spidair-job cancel ${job.id}`
  );
}

// spidair-job <list|status|cancel> [id]: handled by the bash tool itself, never by a shell. Undefined when the command is
// anything else.
export function parseJobCommand(command: string): { verb: "list" | "status" | "cancel"; id?: number } | undefined {
  const m = /^\s*spidair-job\s+(list|status|cancel)(?:\s+#?(\d+))?\s*$/.exec(command);
  if (!m) return undefined;
  return { verb: m[1] as "list" | "status" | "cancel", id: m[2] === undefined ? undefined : Number(m[2]) };
}

// A command that only waits for a running job (a sleep, alone or chained with tail/cat of its log or ps) spends a
// whole request on nothing: the result arrives by itself. Returns the reply to give instead, or undefined to run it.
export function pollGuard(command: string, running: readonly Job[]): string | undefined {
  if (running.length === 0) return undefined;
  const parts = command.split(/&&|;|\|\||\n/).map((p) => p.trim()).filter(Boolean);
  if (parts.length === 0) return undefined;
  const logs = running.map((j) => j.logPath).filter((p): p is string => Boolean(p));
  const isSleep = (p: string) => /^sleep\s+[\d.]+[smh]?$/.test(p);
  const isPeek = (p: string) => /^(tail|cat|less|head|wc)\b/.test(p) && logs.some((l) => p.includes(l));
  const isPs = (p: string) => /^(ps|pgrep|jobs)\b/.test(p);
  if (!parts.every((p) => isSleep(p) || isPeek(p) || isPs(p))) return undefined;
  // One look at the log is a fair status check; it is the waiting (a sleep, alone or before a peek) that wastes requests.
  if (!parts.some(isSleep)) return undefined;
  const ids = running.map((j) => `#${j.id}`).join(", ");
  return (
    `Not run: job ${ids} is still running, and its result arrives as a message by itself when it ends. ` +
    "Waiting or peeking costs a full request each time. Do other independent work, or end your reply."
  );
}
