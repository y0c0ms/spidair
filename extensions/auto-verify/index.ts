// auto-verify: runs the project's test command after a successful edit of a non-test file, and shapes test output.
// Pi APIs used (node_modules/@earendil-works/pi-coding-agent/docs/extensions.md):
//   session_start ("#### session_start"), ctx.hasUI, ctx.sessionManager.getEntries(): custom entries, as node-guard does.
//   input ("#### input"): the first user message of a session may name the command in backticks.
//   tool_call ("#### tool_call"): an edit call starts. A blocked call never reaches tool_result.
//   tool_execution_end ("#### tool_execution_start / tool_execution_update / tool_execution_end"): an edit call ends,
//     blocked calls included. Used to find the last edit of a batch.
//   tool_result ("#### tool_result"): appends the verify output to the last edit of a batch, and shapes bash output.
//   pi.events: CHANNEL publishes each run. registerSettingRows adds the settings row.
//   pi.appendEntry: keeps the first-message command and the session setting across resume.
import { spawn } from "node:child_process";
import { homedir } from "node:os";
import { checkCommand } from "cc-safety-net/api";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { loadConfig } from "../_shared/config.ts";
import { registerSettingRows } from "../_shared/settings-page.ts";
import { checkCall, describe as describeHit, redactPatterns, type CheckEnv } from "../secret-guard/detect.ts";
import { isTestPath, parseRunner, pickRunner, runnerFromPrompt, type Runner } from "./detect.ts";
import { enabledRow } from "./settings.ts";
import { failedNames, resultCounts, shapeTestOutput } from "./shape.ts";

export const CHANNEL = "spidair:verify";
export const TIMEOUT_MS = 60_000;
export const PASS_LINE = "All tests pass. If the task is complete, reply in one short line and stop.";
const NAMESPACE = "autoVerify";
const PROMPT_ENTRY = "auto-verify-prompt";
const ENABLED_ENTRY = "auto-verify-enabled";
const EDIT_TOOLS: Record<string, true> = { write: true, edit: true };
const MAX_OUTPUT = 1_000_000;

export type AutoVerifyConfig = { enabled: boolean | null; command: string | null };
export const DEFAULTS: AutoVerifyConfig = { enabled: null, command: null };

export interface RunResult {
  status: "exit" | "timeout" | "aborted" | "error";
  exitCode: number | null;
  output: string;
  message?: string;
}

export interface RunOptions {
  cwd: string;
  timeoutMs: number;
  signal?: AbortSignal;
}

export type RunFn = (program: string, args: readonly string[], opts: RunOptions) => Promise<RunResult>;
// Returns why the command must not run, or null when it may.
export type CheckFn = (command: string, cwd: string) => string | null;
export interface AutoVerifyDeps {
  run: RunFn;
  check: CheckFn;
}

// Runs a program with no shell. On timeout or abort the whole process group is killed, not only the direct child.
export function runProcess(program: string, args: readonly string[], opts: RunOptions): Promise<RunResult> {
  const { promise, resolve } = Promise.withResolvers<RunResult>();
  if (opts.signal?.aborted) {
    resolve({ status: "aborted", exitCode: null, output: "" });
    return promise;
  }
  const child = spawn(program, [...args], { cwd: opts.cwd, shell: false, detached: process.platform !== "win32", windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
  let output = "";
  let settled = false;
  const add = (chunk: Buffer) => {
    if (output.length < MAX_OUTPUT) output += chunk.toString("utf8");
  };
  child.stdout?.on("data", add);
  child.stderr?.on("data", add);
  const killGroup = () => {
    if (child.pid === undefined) return;
    try {
      // Windows has no process groups: taskkill /T ends the child's tree.
      if (process.platform === "win32") spawn("taskkill", ["/F", "/T", "/PID", String(child.pid)], { stdio: "ignore", windowsHide: true }).unref();
      else process.kill(-child.pid, "SIGKILL");
    } catch {
      // The group has already exited.
    }
  };
  const finish = (result: RunResult) => {
    if (settled) return;
    settled = true;
    clearTimeout(timer);
    opts.signal?.removeEventListener("abort", onAbort);
    resolve(result);
  };
  const onAbort = () => {
    killGroup();
    finish({ status: "aborted", exitCode: null, output });
  };
  const timer = setTimeout(() => {
    killGroup();
    finish({ status: "timeout", exitCode: null, output });
  }, opts.timeoutMs);
  opts.signal?.addEventListener("abort", onAbort, { once: true });
  child.on("error", (err) => finish({ status: "error", exitCode: null, output, message: err.message }));
  child.on("close", (code) => finish({ status: "exit", exitCode: code, output }));
  return promise;
}

// The same pre-call checks the bash tool gets: cc-safety-net, then the secret-guard token and shell rules.
// The known-value registry is private to secret-guard, so only its pattern rules run here.
export const defaultCheck: CheckFn = (command, cwd) => {
  const verdict = checkCommand({ command, cwd });
  if (verdict.kind === "deny") return verdict.reason;
  const env: CheckEnv = {
    cwd,
    home: homedir(),
    sensitiveGlobs: [],
    extraNames: new Set(),
    knownNames: new Set(),
    findKnown: () => undefined,
  };
  const hit = checkCall("bash", { command }, env);
  return hit === null ? null : describeHit(hit);
};

interface Session {
  enabled: boolean;
  cfg: AutoVerifyConfig;
  promptScanned: boolean;
  promptRunner: Runner | null;
  // Edit calls that started and have not finished.
  open: Set<string>;
  // A successful edit that has not been verified yet.
  dirty: boolean;
}

// Headless runs verify by default. Interactive runs wait until the owner turns it on. "Headless" is the launcher's
// profile (SPIDAIR_PROFILE=headless), not the absence of a UI: RPC mode has a UI (extension dialogs go over RPC), so
// hasUI alone left verification off in every RPC-driven headless run (the suite benchmark, scripted runs).
export function defaultEnabled(hasUI: boolean, env: Record<string, string | undefined> = process.env): boolean {
  return env.SPIDAIR_PROFILE === "headless" || !hasUI;
}

function newSession(cfg: AutoVerifyConfig, hasUI: boolean): Session {
  return { enabled: cfg.enabled ?? defaultEnabled(hasUI), cfg, promptScanned: false, promptRunner: null, open: new Set(), dirty: false };
}

function field(data: unknown, key: string): unknown {
  return typeof data === "object" && data !== null ? (data as Record<string, unknown>)[key] : undefined;
}

const MAX_NAMES_IN_VERDICT = 5;

// The first line of the appended block. The tests already ran, so it says so and says not to run them again unless the
// code changed. A failure names the failing tests and never tells the model to skip them.
export function verdictLine(family: Runner["family"], result: RunResult, status: string): string {
  if (result.status !== "exit") return `Tests did not finish after this edit (${status}).`;
  const names = failedNames(family, result.output);
  const shown = names.slice(0, MAX_NAMES_IN_VERDICT).join(", ") + (names.length > MAX_NAMES_IN_VERDICT ? `, +${names.length - MAX_NAMES_IN_VERDICT} more` : "");
  const which = names.length > 0 ? ` Failing: ${shown}.` : "";
  const counts = resultCounts(family, result.output);
  if (result.exitCode === 0) {
    const tally = counts ? `${counts.pass} pass, ${counts.fail} fail` : "exit 0, all passed";
    return `The harness ran the tests automatically after this edit (you did not): ${tally}. No need to run them again unless you change code.`;
  }
  const tally = counts ? `${counts.pass} pass, ${counts.fail} fail` : `exit ${result.exitCode}`;
  return `The harness ran the tests automatically after this edit (you did not): ${tally}.${which} Fix the failing tests before running them again.`;
}

export function install(pi: ExtensionAPI, deps: Partial<AutoVerifyDeps> = {}): void {
  const run = deps.run ?? runProcess;
  const check = deps.check ?? defaultCheck;
  let s = newSession(DEFAULTS, false);

  async function verify(ctx: ExtensionContext): Promise<string | null> {
    const runner = pickRunner(s.cfg.command, process.env.SPIDAIR_VERIFY_CMD, s.promptRunner);
    if (!runner) return null;
    const reason = check(runner.command, ctx.cwd);
    if (reason !== null) {
      if (ctx.hasUI) ctx.ui.notify(`auto-verify skipped: ${reason}`, "warning");
      return null;
    }
    const result = await run(runner.program, runner.args, { cwd: ctx.cwd, timeoutMs: TIMEOUT_MS, signal: ctx.signal });
    pi.events.emit(CHANNEL, { ok: result.exitCode === 0, exitCode: result.exitCode, command: runner.command });
    const status =
      result.status === "timeout"
        ? `killed after ${TIMEOUT_MS / 1000} s`
        : result.status === "aborted"
          ? "aborted"
          : result.status === "error"
            ? `failed to start: ${result.message}`
            : `exit ${result.exitCode}`;
    const body = shapeTestOutput(runner.family, redactPatterns(result.output.trim(), () => {}));
    const lines = [verdictLine(runner.family, result, status), `[auto-verify] ${runner.command} -> ${status}`];
    if (body !== "") lines.push(body);
    if (result.exitCode === 0) lines.push(PASS_LINE);
    return lines.join("\n");
  }

  registerSettingRows("auto-verify", () => [
      enabledRow(
        () => s.enabled,
        (value) => {
          s.enabled = value;
          pi.appendEntry(ENABLED_ENTRY, { enabled: value });
        },
      ),
  ]);

  pi.on("session_start", (_event, ctx) => {
    s = newSession(loadConfig(NAMESPACE, DEFAULTS), ctx.hasUI);
    for (const entry of ctx.sessionManager.getEntries()) {
      if (entry.type !== "custom") continue;
      if (entry.customType === PROMPT_ENTRY) {
        const command = field(entry.data, "command");
        s.promptScanned = true;
        s.promptRunner = typeof command === "string" ? parseRunner(command) : null;
      } else if (entry.customType === ENABLED_ENTRY) {
        const enabled = field(entry.data, "enabled");
        if (typeof enabled === "boolean") s.enabled = enabled;
      }
    }
  });

  // Only the first user message of a session may name the command.
  pi.on("input", (event) => {
    if (s.promptScanned) return undefined;
    s.promptScanned = true;
    s.promptRunner = runnerFromPrompt(event.text);
    pi.appendEntry(PROMPT_ENTRY, { command: s.promptRunner?.command ?? null });
    return undefined;
  });

  pi.on("tool_call", (event) => {
    if (!s.enabled || EDIT_TOOLS[event.toolName] !== true) return undefined;
    const path = field(event.input, "path");
    if (typeof path === "string" && !isTestPath(path)) s.open.add(event.toolCallId);
    return undefined;
  });

  pi.on("tool_execution_end", (event) => {
    s.open.delete(event.toolCallId);
    return undefined;
  });

  pi.on("tool_result", async (event, ctx) => {
    if (!s.enabled) return undefined;
    if (event.toolName === "bash") {
      const command = field(event.input, "command");
      const runner = typeof command === "string" ? parseRunner(command) : null;
      if (!runner) return undefined;
      let original = "";
      for (const block of event.content) {
        if (block.type !== "text") return undefined;
        original += (original === "" ? "" : "\n") + block.text;
      }
      const shaped = shapeTestOutput(runner.family, original);
      return shaped === original ? undefined : { content: [{ type: "text" as const, text: shaped }] };
    }
    if (EDIT_TOOLS[event.toolName] !== true || !s.open.has(event.toolCallId)) return undefined;
    if (!event.isError) s.dirty = true;
    // Sibling edits of the same batch are still open. The last one to finish verifies for all of them.
    if (!s.dirty || s.open.size > 1) return undefined;
    s.dirty = false;
    const text = await verify(ctx);
    return text === null ? undefined : { content: [...event.content, { type: "text" as const, text }] };
  });
}

export default function (pi: ExtensionAPI): void {
  install(pi);
}
