// Speech queue. One utterance (one sentence) at a time, in order. While a sentence plays, the next one is generated,
// so at most one Piper process runs at a time. stop() ends the current sentence, drops the queue and kills the child
// processes through the abort signal. Process spawning and playback are injected, so tests use fakes.
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, rmSync } from "node:fs";
import { basename, join } from "node:path";
import { cacheKey, type WavCache } from "./cache.ts";
import { finishArgs, pipeFlags, stage1Args, type Label, type Params } from "./table.ts";

export interface Utterance {
  text: string;
  label: Label;
  params: Params;
}

export interface RunResult {
  code: number | null;
  stderr: string;
}

export interface RunOptions {
  input?: string;
  env: NodeJS.ProcessEnv;
  signal: AbortSignal;
}

// Runs one process and resolves with its exit code. Rejects on spawn errors and on abort.
export type Runner = (argv: string[], options: RunOptions) => Promise<RunResult>;
// Plays one wav file to the end. Rejects on failure and on abort.
export type Player = (file: string, signal: AbortSignal) => Promise<void>;

export interface SpeakerOptions {
  // argv up to the Piper binary, for example ["taskset", "-c", "0-3", "nice", "-n", "10", "/path/piper"].
  piper: string[];
  // The .onnx voice file.
  model: string;
  cache: WavCache;
  tmpDir: string;
  // sox binary, or null. Without it the post effects are never planned (see table.ts planSentence).
  sox: string | null;
  run: Runner;
  play: Player;
  env?: NodeJS.ProcessEnv;
  log?: (message: string) => void;
}

export interface SpeakerStats {
  spoken: number;
  failed: number;
  cacheHits: number;
  generated: number;
}

export function spawnRunner(argv: string[], options: RunOptions): Promise<RunResult> {
  const { promise, resolve, reject } = Promise.withResolvers<RunResult>();
  const [bin, ...args] = argv;
  const child = spawn(bin, args, { env: options.env, stdio: ["pipe", "ignore", "pipe"], signal: options.signal });
  let stderr = "";
  child.stderr?.on("data", (chunk: Buffer) => {
    if (stderr.length < 4000) stderr += chunk.toString("utf8");
  });
  child.on("error", reject);
  child.on("close", (code) => resolve({ code, stderr }));
  child.stdin?.on("error", () => {});
  child.stdin?.end(options.input ?? "");
  return promise;
}

// A player that runs `argv` with the file appended. Resolves on exit code 0.
export function spawnPlayer(argv: (file: string) => string[]): Player {
  return (file, signal) => {
    const { promise, resolve, reject } = Promise.withResolvers<void>();
    const [bin, ...args] = argv(file);
    const child = spawn(bin, args, { stdio: "ignore", signal });
    child.on("error", reject);
    child.on("close", (code) => (code === 0 ? resolve() : reject(new Error(`player exited with ${code}`))));
    return promise;
  };
}

// The CPU wrapper for Piper: pinned to the given CPUs when taskset exists, and niced when nice exists.
export function cpuPrefix(cpus: string, has: (name: string) => boolean): string[] {
  const out: string[] = [];
  if (cpus !== "" && has("taskset")) out.push("taskset", "-c", cpus);
  if (has("nice")) out.push("nice", "-n", "10");
  return out;
}

export class Speaker {
  readonly stats: SpeakerStats = { spoken: 0, failed: 0, cacheHits: 0, generated: 0 };
  private readonly opts: SpeakerOptions;
  private queue: Utterance[] = [];
  private controller: AbortController | null = null;
  private running: Promise<void> | null = null;
  private seq = 0;

  constructor(opts: SpeakerOptions) {
    this.opts = opts;
    mkdirSync(opts.tmpDir, { recursive: true });
  }

  get pending(): number {
    return this.queue.length;
  }

  get busy(): boolean {
    return this.running !== null;
  }

  enqueue(utterances: readonly Utterance[]): void {
    this.queue.push(...utterances);
    if (this.running === null) this.start();
  }

  // Ends the sentence that plays, drops the queue, and kills the Piper and player processes.
  stop(): void {
    this.queue = [];
    this.controller?.abort();
  }

  // Resolves when nothing is queued and nothing plays.
  async drain(): Promise<void> {
    while (this.running !== null) await this.running;
  }

  private start(): void {
    const controller = new AbortController();
    this.controller = controller;
    this.running = this.loop(controller.signal).finally(() => {
      if (this.controller === controller) this.controller = null;
      this.running = null;
      if (this.queue.length > 0) this.start();
    });
  }

  private async loop(signal: AbortSignal): Promise<void> {
    let next = this.takeNext(signal);
    while (next !== null) {
      const file = await next;
      next = null;
      if (signal.aborted) return;
      next = this.takeNext(signal);
      if (file !== null) await this.playOne(file, signal);
      if (signal.aborted) return;
    }
  }

  private takeNext(signal: AbortSignal): Promise<string | null> | null {
    const utterance = this.queue.shift();
    return utterance === undefined ? null : this.prepare(utterance, signal);
  }

  private async playOne(file: string, signal: AbortSignal): Promise<void> {
    try {
      await this.opts.play(file, signal);
      this.stats.spoken++;
    } catch (err) {
      if (signal.aborted) return;
      this.stats.failed++;
      this.opts.log?.(`voice: playback failed: ${(err as Error).message}`);
    }
  }

  // Resolves to the cached wav path, or null when this sentence could not be made. Never rejects.
  private async prepare(utterance: Utterance, signal: AbortSignal): Promise<string | null> {
    if (signal.aborted) return null;
    const key = cacheKey(utterance.text, basename(this.opts.model), utterance.params);
    const cached = this.opts.cache.get(key);
    if (cached !== null) {
      this.stats.cacheHits++;
      return cached;
    }
    const id = `${key}-${++this.seq}`;
    const scratch: string[] = [];
    const tmp = (name: string): string => {
      const path = join(this.opts.tmpDir, `${id}.${name}.wav`);
      scratch.push(path);
      return path;
    };
    try {
      const raw = tmp("raw");
      const argv = [...this.opts.piper, "-m", this.opts.model, "-f", raw, ...pipeFlags(utterance.params)];
      const result = await this.opts.run(argv, { input: `${utterance.text}\n`, env: this.env(), signal });
      if (signal.aborted) return null;
      if (result.code !== 0 || !existsSync(raw)) throw new Error(`piper exited with ${result.code}: ${result.stderr.slice(-200)}`);
      const finished = this.opts.sox === null ? raw : await this.applyEffects(raw, tmp, utterance.params, signal);
      this.stats.generated++;
      return this.opts.cache.put(key, finished);
    } catch (err) {
      if (!signal.aborted) {
        this.stats.failed++;
        this.opts.log?.(`voice: could not make speech: ${(err as Error).message}`);
      }
      return null;
    } finally {
      for (const path of scratch) rmSync(path, { force: true });
    }
  }

  // Stage 1 (pitch, tempo), then the last pass (gain and the end fade). Returns the final file. Every pass is a sox run.
  private async applyEffects(raw: string, tmp: (name: string) => string, params: Params, signal: AbortSignal): Promise<string> {
    let current = raw;
    const first = stage1Args(params);
    if (first.length > 0) {
      const mid = tmp("mid");
      await this.sox([raw, mid, ...first], signal);
      current = mid;
    }
    const fx = tmp("fx");
    await this.sox([current, fx, ...finishArgs(params)], signal);
    return fx;
  }

  // One sox run with -q. Rejects on a non-zero exit, and on abort.
  private async sox(args: string[], signal: AbortSignal): Promise<void> {
    const sox = this.opts.sox;
    if (sox === null) throw new Error("sox is not installed");
    const result = await this.opts.run([sox, "-q", ...args], { env: this.env(), signal });
    if (result.code !== 0) throw new Error(`sox exited with ${result.code}: ${result.stderr.slice(-200)}`);
  }

  private env(): NodeJS.ProcessEnv {
    return { ...process.env, ...this.opts.env };
  }
}
