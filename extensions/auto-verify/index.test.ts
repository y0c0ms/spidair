import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { collectRows, type SettingRow } from "../_shared/settings-page.ts";
import { defaultEnabled, CHANNEL, defaultCheck, install, PASS_LINE, runProcess, verdictLine, type CheckFn, type RunOptions, type RunResult } from "./index.ts";

// A tool_result patch from the extension, or undefined when it leaves the result alone.
type ToolResult = { content: { type: string; text: string }[] } | undefined;
type Handler = (event: unknown, ctx: FakeCtx) => unknown;

interface FakeCtx {
  cwd: string;
  hasUI: boolean;
  notes: string[];
  ui: { notify(message: string, type?: string): void };
  sessionManager: { getEntries(): unknown[] };
}

function fakeCtx(hasUI = false, entries: unknown[] = []): FakeCtx {
  const notes: string[] = [];
  return {
    cwd: "/work",
    hasUI,
    notes,
    ui: {
      notify(message) {
        notes.push(message);
      },
    },
    sessionManager: { getEntries: () => entries },
  };
}

// Points the config loader at a temp file. A null config means no file, so the defaults apply.
function useConfig(config: Record<string, unknown> | null): void {
  const dir = mkdtempSync(join(tmpdir(), "auto-verify-cfg-"));
  const file = join(dir, "config.json");
  if (config !== null) writeFileSync(file, JSON.stringify({ autoVerify: config }));
  process.env.SPIDAIR_CONFIG = file;
  delete process.env.SPIDAIR_VERIFY_CMD;
}

interface Harness {
  call(name: string, event: unknown, ctx: FakeCtx): Promise<ToolResult>;
  runs: { program: string; args: readonly string[]; opts: RunOptions }[];
  emitted: { channel: string; data: unknown }[];
  entries: { customType: string; data: unknown }[];
  rows(): SettingRow[];
}

// The fake implements only the methods the extension calls. Pi's type is wider.
function harness(deps: { result?: RunResult; check?: CheckFn } = {}): Harness {
  const handlers = new Map<string, Handler>();
  const listeners = new Map<string, ((out: unknown) => void)[]>();
  const runs: Harness["runs"] = [];
  const emitted: Harness["emitted"] = [];
  const entries: Harness["entries"] = [];
  const pi = {
    on(name: string, fn: Handler) {
      handlers.set(name, fn);
    },
    events: {
      on(channel: string, fn: (out: unknown) => void) {
        listeners.set(channel, [...(listeners.get(channel) ?? []), fn]);
      },
      emit(channel: string, data: unknown) {
        emitted.push({ channel, data });
      },
    },
    appendEntry(customType: string, data: unknown) {
      entries.push({ customType, data });
    },
  };
  const result = deps.result ?? { status: "exit", exitCode: 0, output: "2 passed in 0.01s" };
  install(pi as unknown as ExtensionAPI, {
    run: async (program, args, opts) => {
      runs.push({ program, args: [...args], opts });
      return result;
    },
    check: deps.check ?? (() => null),
  });
  return {
    async call(name, event, ctx) {
      const fn = handlers.get(name);
      // Pi hands back a tool_result patch or undefined. The cast is the boundary to that shape.
      return (fn ? await fn(event, ctx) : undefined) as ToolResult;
    },
    runs,
    emitted,
    entries,
    rows() {
      return collectRows();
    },
  };
}

async function start(h: Harness, ctx: FakeCtx): Promise<void> {
  await h.call("session_start", { reason: "startup" }, ctx);
}

async function prompt(h: Harness, ctx: FakeCtx, text: string): Promise<void> {
  await h.call("input", { text }, ctx);
}

const editInput = (id: string, path: string) => ({ toolName: "edit", toolCallId: id, input: { path } });

async function editStarted(h: Harness, ctx: FakeCtx, id: string, path: string): Promise<void> {
  await h.call("tool_call", editInput(id, path), ctx);
}

async function editFinished(h: Harness, ctx: FakeCtx, id: string, path: string, isError = false): Promise<ToolResult> {
  return h.call("tool_result", { ...editInput(id, path), content: [{ type: "text", text: "Edited" }], isError }, ctx);
}

async function editEnded(h: Harness, ctx: FakeCtx, id: string): Promise<void> {
  await h.call("tool_execution_end", { toolCallId: id, toolName: "edit" }, ctx);
}

function lastText(result: ToolResult): string {
  if (!result) throw new Error("expected a tool_result patch");
  return result.content[result.content.length - 1].text;
}

const LONG_FAILURES = `${"=== FAILURES ===\n___ test_case ___\nE       assert 1 == 2\n".repeat(40)}=== 1 failed in 0.1s ===`;

test("a parallel batch of edits runs once, after the last one, and appends to its result", async () => {
  useConfig(null);
  const h = harness();
  const ctx = fakeCtx();
  await start(h, ctx);
  await prompt(h, ctx, "Fix the robot. Check with `pytest -q`.");
  await editStarted(h, ctx, "a", "robot.py");
  await editStarted(h, ctx, "b", "robot2.py");
  assert.equal(await editFinished(h, ctx, "a", "robot.py"), undefined);
  await editEnded(h, ctx, "a");
  const second = await editFinished(h, ctx, "b", "robot2.py");
  await editEnded(h, ctx, "b");

  assert.equal(h.runs.length, 1);
  assert.equal(h.runs[0].program, "pytest");
  assert.deepEqual(h.runs[0].args, ["-q"]);
  assert.equal(second?.content[0].text, "Edited");
  assert.equal(
    lastText(second),
    `The harness ran the tests automatically after this edit (you did not): 2 pass, 0 fail. No need to run them again unless you change code.\n[auto-verify] pytest -q -> exit 0\n2 passed in 0.01s\n${PASS_LINE}`,
  );
  assert.deepEqual(h.emitted, [{ channel: CHANNEL, data: { ok: true, exitCode: 0, command: "pytest -q" } }]);
});

test("edits to test files never start a run", async () => {
  useConfig(null);
  const h = harness();
  const ctx = fakeCtx();
  await start(h, ctx);
  await prompt(h, ctx, "Check with `pytest -q`.");
  const paths = ["tests/test_robot.py", "robot_test.py", "robot.test.ts", "src/robot.spec.js", "pkg/robot_test.go"];
  for (const [i, path] of paths.entries()) {
    await editStarted(h, ctx, `t${i}`, path);
    assert.equal(await editFinished(h, ctx, `t${i}`, path), undefined, path);
    await editEnded(h, ctx, `t${i}`);
  }
  assert.equal(h.runs.length, 0);
  assert.equal(h.emitted.length, 0);
});

test("a blocked sibling edit does not hold back the verify of the others", async () => {
  useConfig(null);
  const h = harness();
  const ctx = fakeCtx();
  await start(h, ctx);
  await prompt(h, ctx, "Check with `pytest -q`.");
  await editStarted(h, ctx, "a", "robot.py");
  await editStarted(h, ctx, "b", "secret.py");
  await editEnded(h, ctx, "b");
  const result = await editFinished(h, ctx, "a", "robot.py");
  assert.equal(h.runs.length, 1);
  assert.ok(lastText(result).startsWith("The harness ran the tests automatically after this edit (you did not): 2 pass, 0 fail. No need to run them again unless you change code."));
  assert.ok(lastText(result).includes("[auto-verify] pytest -q -> exit 0"));
});

test("the first line of the appended block gives the counts and says not to run the tests again", async () => {
  useConfig(null);
  const h = harness({ result: { status: "exit", exitCode: 0, output: "=== 5 passed, 2 warnings in 0.3s ===" } });
  const ctx = fakeCtx();
  await start(h, ctx);
  await prompt(h, ctx, "Check with `pytest`.");
  await editStarted(h, ctx, "a", "robot.py");
  const first = lastText(await editFinished(h, ctx, "a", "robot.py")).split("\n")[0];
  assert.equal(first, "The harness ran the tests automatically after this edit (you did not): 5 pass, 0 fail. No need to run them again unless you change code.");
});

test("a failing run's first line names the failing tests with the counts, and never says to skip them", async () => {
  useConfig(null);
  const output = [
    "FAILED tests/test_robot.py::test_name_is_stable - AssertionError",
    "FAILED tests/test_robot.py::test_names_are_unique - assert 1 == 2",
    "=== 2 failed, 3 passed in 0.2s ===",
  ].join("\n");
  const h = harness({ result: { status: "exit", exitCode: 1, output } });
  const ctx = fakeCtx();
  await start(h, ctx);
  await prompt(h, ctx, "Check with `pytest`.");
  await editStarted(h, ctx, "a", "robot.py");
  const first = lastText(await editFinished(h, ctx, "a", "robot.py")).split("\n")[0];
  assert.equal(
    first,
    "The harness ran the tests automatically after this edit (you did not): 3 pass, 2 fail. Failing: tests/test_robot.py::test_name_is_stable, tests/test_robot.py::test_names_are_unique. Fix the failing tests before running them again.",
  );
  assert.doesNotMatch(first, /skip|do not run/i);
});

test("verdictLine: no counts falls back to the exit code, and a long failure list says how many more", () => {
  assert.equal(
    verdictLine("go", { status: "exit", exitCode: 0, output: "ok  \texample.com/x\t0.01s" }, "exit 0"),
    "The harness ran the tests automatically after this edit (you did not): exit 0, all passed. No need to run them again unless you change code.",
  );
  assert.equal(
    verdictLine("go", { status: "exit", exitCode: 1, output: "--- FAIL: TestX (0.00s)" }, "exit 1"),
    "The harness ran the tests automatically after this edit (you did not): exit 1. Failing: TestX. Fix the failing tests before running them again.",
  );
  const many = Array.from({ length: 7 }, (_, i) => `FAILED t.py::test_${i} - x`).join("\n") + "\n=== 7 failed in 1s ===";
  assert.equal(
    verdictLine("pytest", { status: "exit", exitCode: 1, output: many }, "exit 1"),
    "The harness ran the tests automatically after this edit (you did not): 0 pass, 7 fail. Failing: t.py::test_0, t.py::test_1, t.py::test_2, t.py::test_3, t.py::test_4, +2 more. Fix the failing tests before running them again.",
  );
});

test("a command the safety check blocks is skipped without a run or a publish", async () => {
  useConfig({ enabled: true });
  const h = harness({ check: () => "git reset --hard destroys all uncommitted changes" });
  const ctx = fakeCtx(true);
  await start(h, ctx);
  await prompt(h, ctx, "Check with `pytest -q`.");
  await editStarted(h, ctx, "a", "robot.py");
  assert.equal(await editFinished(h, ctx, "a", "robot.py"), undefined);
  await editEnded(h, ctx, "a");
  assert.equal(h.runs.length, 0);
  assert.equal(h.emitted.length, 0);
  assert.ok(ctx.notes.some((n) => n.startsWith("auto-verify skipped:")));
});

test("a failing run publishes ok false and appends the shaped output without the pass line", async () => {
  useConfig(null);
  const h = harness({ result: { status: "exit", exitCode: 1, output: LONG_FAILURES } });
  const ctx = fakeCtx();
  await start(h, ctx);
  await prompt(h, ctx, "Check with `pytest -q`.");
  await editStarted(h, ctx, "a", "robot.py");
  const text = lastText(await editFinished(h, ctx, "a", "robot.py"));
  assert.ok(text.startsWith("The harness ran the tests automatically after this edit (you did not): 0 pass, 1 fail. Fix the failing tests before running them again.\n[auto-verify] pytest -q -> exit 1"));
  assert.doesNotMatch(text, /skip|do not run/i);
  assert.ok(text.includes("=== 1 failed in 0.1s ==="));
  assert.ok(!text.includes(PASS_LINE));
  assert.deepEqual(h.emitted, [{ channel: CHANNEL, data: { ok: false, exitCode: 1, command: "pytest -q" } }]);
});

test("a run killed at the timeout publishes exit code null and says so", async () => {
  useConfig(null);
  const h = harness({ result: { status: "timeout", exitCode: null, output: "" } });
  const ctx = fakeCtx();
  await start(h, ctx);
  await prompt(h, ctx, "Check with `npm test`.");
  await editStarted(h, ctx, "a", "robot.js");
  assert.equal(
    lastText(await editFinished(h, ctx, "a", "robot.js")),
    "Tests did not finish after this edit (killed after 60 s).\n[auto-verify] npm test -> killed after 60 s",
  );
  assert.deepEqual(h.emitted, [{ channel: CHANNEL, data: { ok: false, exitCode: null, command: "npm test" } }]);
});

test("without a runner nothing runs, however many edits happen", async () => {
  useConfig(null);
  const h = harness();
  const ctx = fakeCtx();
  await start(h, ctx);
  await prompt(h, ctx, "Clean up with `rm -rf build`.");
  await editStarted(h, ctx, "a", "robot.py");
  assert.equal(await editFinished(h, ctx, "a", "robot.py"), undefined);
  assert.equal(h.runs.length, 0);
  assert.equal(h.emitted.length, 0);
});

test("a bash result of a known runner is shaped, and an unknown runner or a compound command is left unchanged", async () => {
  useConfig(null);
  const h = harness();
  const ctx = fakeCtx();
  await start(h, ctx);
  const bash = (command: string) => ({
    toolName: "bash",
    toolCallId: command,
    input: { command },
    content: [{ type: "text", text: LONG_FAILURES }],
  });
  const shaped = await h.call("tool_result", bash("pytest -q"), ctx);
  assert.ok(shaped);
  assert.ok(shaped.content[0].text.length <= 1500);
  assert.ok(shaped.content[0].text.endsWith("=== 1 failed in 0.1s ==="));
  assert.equal(await h.call("tool_result", bash("make test"), ctx), undefined);
  assert.equal(await h.call("tool_result", bash("pytest -q | tail"), ctx), undefined);
});

test("headless defaults on, interactive defaults off, and the config file overrides both", async () => {
  useConfig(null);
  let h = harness();
  await start(h, fakeCtx(false));
  assert.equal(h.rows()[0].value(), true);

  useConfig(null);
  h = harness();
  await start(h, fakeCtx(true));
  assert.equal(h.rows()[0].value(), false);

  useConfig({ enabled: false });
  h = harness();
  await start(h, fakeCtx(false));
  assert.equal(h.rows()[0].value(), false);

  useConfig({ enabled: true });
  h = harness();
  await start(h, fakeCtx(true));
  assert.equal(h.rows()[0].value(), true);
});

test("the settings row flips the session value and saves a session entry", async () => {
  useConfig(null);
  const h = harness();
  await start(h, fakeCtx(false));
  const row = h.rows()[0];
  assert.equal(row.id, "autoVerify.enabled");
  assert.equal(row.kind, "toggle");
  assert.deepEqual(row.save, { namespace: "autoVerify", key: "enabled" });
  row.set(false);
  assert.equal(row.value(), false);
  assert.deepEqual(h.entries, [{ customType: "auto-verify-enabled", data: { enabled: false } }]);
});

test("only the first user message names the command", async () => {
  useConfig({ enabled: true });
  const h = harness();
  const ctx = fakeCtx(true);
  await start(h, ctx);
  await prompt(h, ctx, "Use `npm test` to check.");
  await prompt(h, ctx, "Actually use `pytest -q`.");
  await editStarted(h, ctx, "a", "robot.js");
  await editFinished(h, ctx, "a", "robot.js");
  assert.equal(h.runs[0].program, "npm");
  assert.deepEqual(h.runs[0].args, ["test"]);
});

test("a resumed session restores the command and the setting from its entries", async () => {
  useConfig(null);
  const h = harness();
  const ctx = fakeCtx(true, [
    { type: "custom", customType: "auto-verify-prompt", data: { command: "go test ./..." } },
    { type: "custom", customType: "auto-verify-enabled", data: { enabled: true } },
  ]);
  await start(h, ctx);
  await editStarted(h, ctx, "a", "robot.go");
  await editFinished(h, ctx, "a", "robot.go");
  assert.equal(h.runs[0].program, "go");
  assert.deepEqual(h.runs[0].args, ["test", "./..."]);
});

test("SPIDAIR_VERIFY_CMD is used when the setting is empty, and an unparsable setting disables the run", async () => {
  useConfig({ command: "" });
  process.env.SPIDAIR_VERIFY_CMD = "go test ./...";
  let h = harness();
  let ctx = fakeCtx();
  await start(h, ctx);
  await prompt(h, ctx, "Check with `pytest -q`.");
  await editStarted(h, ctx, "a", "robot.go");
  await editFinished(h, ctx, "a", "robot.go");
  assert.equal(h.runs[0].program, "go");

  useConfig({ command: "rm -rf ." });
  process.env.SPIDAIR_VERIFY_CMD = "go test ./...";
  h = harness();
  ctx = fakeCtx();
  await start(h, ctx);
  await prompt(h, ctx, "Check with `pytest -q`.");
  await editStarted(h, ctx, "a", "robot.go");
  await editFinished(h, ctx, "a", "robot.go");
  assert.equal(h.runs.length, 0);
  delete process.env.SPIDAIR_VERIFY_CMD;
});

test("the default check denies a destructive command and allows a runner", () => {
  assert.equal(defaultCheck("pytest -q", process.cwd()), null);
  assert.notEqual(defaultCheck("git reset --hard", process.cwd()), null);
});

test("runProcess passes arguments without a shell", async () => {
  const result = await runProcess(process.execPath, ["-e", "console.log(process.argv[1])", "$HOME"], { cwd: "/tmp", timeoutMs: 10_000 });
  assert.equal(result.status, "exit");
  assert.equal(result.exitCode, 0);
  assert.equal(result.output.trim(), "$HOME");
});

// True while the OS still has the process. A zombie counts as gone.
function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
  } catch {
    return false;
  }
  try {
    const state = readFileSync(`/proc/${pid}/stat`, "utf8").split(") ")[1]?.[0];
    return state !== "Z";
  } catch {
    return false;
  }
}

test("a timeout kills the whole process group, not only the direct child", async () => {
  const dir = mkdtempSync(join(tmpdir(), "auto-verify-"));
  const pidFile = join(dir, "pid");
  const script = [
    'const { spawn } = require("node:child_process");',
    'const { writeFileSync } = require("node:fs");',
    'const grand = spawn(process.execPath, ["-e", "setInterval(() => {}, 1000)"], { stdio: "ignore" });',
    `writeFileSync(${JSON.stringify(pidFile)}, String(grand.pid));`,
    "setInterval(() => {}, 1000);",
  ].join("\n");
  const result = await runProcess(process.execPath, ["-e", script], { cwd: dir, timeoutMs: 2000 });
  assert.equal(result.status, "timeout");
  assert.equal(result.exitCode, null);
  const pid = Number(readFileSync(pidFile, "utf8"));
  assert.ok(pid > 0);
  // This waits on a real OS process exit, which a fake timer cannot stand in for.
  for (let i = 0; i < 40 && alive(pid); i++) await new Promise((r) => setTimeout(r, 50));
  assert.equal(alive(pid), false);
});

test("defaultEnabled: the headless profile verifies even with a UI (RPC mode); interactive with a UI does not; no UI does", () => {
  assert.equal(defaultEnabled(true, { SPIDAIR_PROFILE: "headless" }), true);
  assert.equal(defaultEnabled(true, { SPIDAIR_PROFILE: "interactive" }), false);
  assert.equal(defaultEnabled(true, {}), false);
  assert.equal(defaultEnabled(false, {}), true);
});
