// herdr reporting helpers. No Pi imports here, so tests can load this file directly.
// herdr contract: ~/projects/herdr-build/docs/next/website/src/content/docs/add-herdr-support.mdx
import { spawn, type ChildProcess } from "node:child_process";
import { mkdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export type AgentState = "idle" | "working" | "blocked";

export interface HerdrEnv {
  bin: string;
  pane: string;
}

// Returns undefined outside herdr. Every herdr feature is a no-op in that case.
export function herdrEnv(env: NodeJS.ProcessEnv = process.env): HerdrEnv | undefined {
  if (env.HERDR_ENV !== "1") return undefined;
  const bin = env.HERDR_BIN_PATH;
  const pane = env.HERDR_PANE_ID;
  if (!bin || !pane) return undefined;
  return { bin, pane };
}

// Strictly increasing millisecond sequence numbers for --seq.
export function makeSeq(now: () => number = Date.now): () => number {
  let last = 0;
  return () => {
    last = Math.max(now(), last + 1);
    return last;
  };
}

// Single-line text for titles, messages and tokens. Control characters are removed.
export function clean(text: string, max: number): string {
  const flat = text.replace(/[\x00-\x1f\x7f]+/g, " ").replace(/\s+/g, " ").trim();
  return flat.length > max ? flat.slice(0, max - 1) + "…" : flat;
}

// Resume argv after `--`. Returns undefined when a rule of the herdr contract would be broken:
// plain command name, no apostrophe or control character, at most 64 args.
// Pi resumes by id with `--session <id>`. `--resume` opens the session picker instead.
export function resumeArgv(sessionId: string, model?: string): string[] | undefined {
  const argv = ["spidair", "--session", sessionId];
  if (model) argv.push("--model", model);
  if (argv.length > 64) return undefined;
  for (const a of argv) {
    if (a.includes("'") || /[\x00-\x1f\x7f]/.test(a)) return undefined;
  }
  return argv;
}

export function stateArgs(
  pane: string,
  state: AgentState,
  seq: number,
  message?: string,
  resume?: string[],
): string[] {
  const args = ["pane", "report-agent", pane, "--source", "spidair", "--agent", "spidair", "--state", state, "--seq", String(seq)];
  if (message) args.push("--message", clean(message, 80));
  if (resume) args.push("--", ...resume);
  return args;
}

// Pane files: herdr keeps a reported session only for its built-in agents (pi, omp, claude, ...), so a
// spidair pane started without `--session` (a bare start, then /resume) names no session to anyone.
// sesync's bridge reads <state>/spidair/herdr-panes/<pane>.json instead, and trusts one only while
// `pid` is alive, runs spidair and has HERDR_PANE_ID=<pane> in its environment.
// The directory is $XDG_STATE_HOME/spidair/herdr-panes, else $HOME/.local/state/spidair/herdr-panes.
// Undefined when the environment has neither (tests), so nothing is written.
export function paneDirFor(env: NodeJS.ProcessEnv): string | undefined {
  if (env.XDG_STATE_HOME) return join(env.XDG_STATE_HOME, "spidair", "herdr-panes");
  if (env.HOME) return join(env.HOME, ".local", "state", "spidair", "herdr-panes");
  return undefined;
}

// One file per pane. Characters outside [A-Za-z0-9._-] become "_" (herdr ids look like "w5:p1M").
export function paneFileName(pane: string): string {
  return pane.replace(/[^A-Za-z0-9._-]/g, "_") + ".json";
}

export interface PaneRecord {
  pane: string;
  pid: number;
  sessionId: string;
  sessionFile?: string;
}

// Atomic replace (write a temp file, then rename), so the bridge never reads half a record. Errors are ignored.
export function writePaneFile(dir: string, rec: PaneRecord): void {
  try {
    mkdirSync(dir, { recursive: true });
    const path = join(dir, paneFileName(rec.pane));
    const tmp = `${path}.${rec.pid}.tmp`;
    writeFileSync(tmp, JSON.stringify(rec) + "\n");
    renameSync(tmp, path);
  } catch {
    // Best effort: the phone loses this pane, nothing else depends on the file.
  }
}

export function removePaneFile(dir: string, pane: string): void {
  try {
    rmSync(join(dir, paneFileName(pane)), { force: true });
  } catch {
    // Ignored, as for writing.
  }
}

export function releaseArgs(pane: string, seq: number): string[] {
  return ["pane", "release-agent", pane, "--source", "spidair", "--agent", "spidair", "--seq", String(seq)];
}

export interface MetadataInput {
  pane: string;
  seq: number;
  title?: string;
  displayAgent: string;
  ctxPct?: number;
  cachePct?: number;
}

export function metadataArgs(m: MetadataInput): string[] {
  const args = ["pane", "report-metadata", m.pane, "--source", "user:spidair", "--agent", "spidair"];
  if (m.title) args.push("--title", clean(m.title, 60));
  args.push("--display-agent", clean(m.displayAgent, 80));
  if (m.ctxPct !== undefined) args.push("--token", `ctx=${m.ctxPct}%`);
  if (m.cachePct !== undefined) args.push("--token", `cache=${m.cachePct}%`);
  args.push("--ttl-ms", "600000", "--seq", String(m.seq));
  return args;
}

// One herdr command at a time per lane. While one runs, only the latest queued args are kept.
// Each command is killed after timeoutMs. Failures are ignored.
export class Lane {
  private readonly bin: string;
  private readonly timeoutMs: number;
  private busy = false;
  private pending: string[] | undefined = undefined;
  private waiters: Array<() => void> = [];

  constructor(bin: string, timeoutMs: number) {
    this.bin = bin;
    this.timeoutMs = timeoutMs;
  }

  send(args: string[]): void {
    this.pending = args;
    if (!this.busy) this.flush();
  }

  // Resolves when nothing is running or queued, or after maxMs.
  drain(maxMs: number): Promise<void> {
    if (!this.busy && !this.pending) return Promise.resolve();
    const { promise, resolve } = Promise.withResolvers<void>();
    const timer = setTimeout(resolve, maxMs);
    // Referenced on purpose: the caller awaits this, so the timer must keep the process alive.
    this.waiters.push(() => {
      clearTimeout(timer);
      resolve();
    });
    return promise;
  }

  private idle(): void {
    this.busy = false;
    const waiters = this.waiters;
    this.waiters = [];
    for (const w of waiters) w();
  }

  private flush(): void {
    const args = this.pending;
    if (!args) {
      this.idle();
      return;
    }
    this.pending = undefined;
    this.busy = true;
    let child: ChildProcess;
    try {
      child = spawn(this.bin, args, { stdio: "ignore" });
    } catch {
      this.flush();
      return;
    }
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      this.flush();
    };
    const timer = setTimeout(() => {
      try {
        child.kill("SIGKILL");
      } catch {
        // already gone
      }
      finish();
    }, this.timeoutMs);
    timer.unref?.();
    child.on("error", finish);
    child.on("exit", finish);
    child.unref();
  }
}
