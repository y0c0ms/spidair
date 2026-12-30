import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { createStatusLine, MODEL_STATE_CHANNEL, THINKING_CHANNEL } from "./index.ts";
import { mascotData, tierCells } from "./mascot.ts";
import { visibleWidth } from "@earendil-works/pi-tui";
// The rows the default tier reserves above the frame: micro, or mini until the data has micro.
const defaultRows = () => tierCells(mascotData(), "large", "sextant").rows;
import type { Scheduler } from "./animate.ts";
import { FrameEditor } from "./frame-editor.ts";

type Handler = (event: unknown, ctx: ExtensionContext) => void;

// Virtual clock with a timer queue. advance(ms) runs every timer due within the window, in order.
function fakeClock() {
  let now = 0;
  let nextId = 1;
  const timers: { id: number; at: number; fn: () => void }[] = [];
  const sched: Scheduler = {
    now: () => now,
    setTimer(fn, ms) {
      const id = nextId++;
      timers.push({ id, at: now + ms, fn });
      return id;
    },
    clearTimer(handle) {
      const i = timers.findIndex((t) => t.id === handle);
      if (i >= 0) timers.splice(i, 1);
    },
  };
  const advance = (ms: number) => {
    const end = now + ms;
    for (;;) {
      timers.sort((a, b) => a.at - b.at || a.id - b.id);
      const due = timers[0];
      if (!due || due.at > end) break;
      timers.shift();
      now = due.at;
      due.fn();
    }
    now = end;
  };
  return { sched, advance, pending: () => timers.length };
}

// Theme fake: colour segments become [color:text], bold becomes <b>text</b>.
const theme = {
  fg: (color: string, text: string) => `[${color}:${text}]`,
  bold: (text: string) => `<b>${text}</b>`,
};

const strip = (s: string) => s.replace(/<\/?b>/g, "").replace(/\[\w+:([^\]]*)\]/g, "$1");

const usage = (input: number, output: number, cacheRead: number, cacheWrite: number) => ({
  input,
  output,
  cacheRead,
  cacheWrite,
  totalTokens: input + output + cacheRead + cacheWrite,
  cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
});

// Editor theme fake: the editor only needs a border colour function for its own borders, which the frame replaces.
const editorTheme = { borderColor: (s: string) => s } as unknown as ConstructorParameters<typeof FrameEditor>[1];
const keys = { matches: (data: string, name: string) => data === "\r" && name === "tui.input.submit" };

type Options = {
  welcome?: boolean;
  exec?: (command: string, args: string[]) => Promise<{ code: number; stdout: string }>;
  mode?: string;
  branch?: unknown[];
  // Colour mode of the mascot: truecolor shows it, ascii hides it. Default ascii.
  color?: "truecolor" | "ascii";
  columns?: number;
  rows?: number;
  registry?: { getAll(): unknown[]; getProviderAuthStatus(p: string): { configured: boolean }; getProviderDisplayName(p: string): string; getRegisteredProviderIds(): string[]; getProvider(p: string): undefined; find(): undefined };
};

function setup(options: Options = {}) {
  const clock = fakeClock();
  const handlers = new Map<string, Handler[]>();
  const channels = new Map<string, Set<(data: unknown) => void>>();
  const renders = { count: 0 };
  const tui = {
    terminal: { rows: options.rows ?? 40, columns: options.columns ?? 120 },
    requestRender() {
      renders.count++;
    },
  };
  const pi = {
    on(name: string, handler: Handler) {
      handlers.set(name, [...(handlers.get(name) ?? []), handler]);
    },
    events: {
      on(channel: string, handler: (data: unknown) => void) {
        const set = channels.get(channel) ?? new Set();
        set.add(handler);
        channels.set(channel, set);
        return () => set.delete(handler);
      },
      emit(channel: string, data: unknown) {
        for (const h of channels.get(channel) ?? []) h(data);
      },
    },
    exec: async (command: string, args: string[]) =>
      options.exec ? options.exec(command, args) : { code: 1, stdout: "", stderr: "", killed: false, truncated: false },
    setModel: async () => true,
    entries: [] as { customType: string; data: unknown }[],
    appendEntry(customType: string, data: unknown) {
      this.entries.push({ customType, data });
    },
    commands: new Map<string, { handler(args: string, ctx: unknown): Promise<void> }>(),
    sessionName: undefined as string | undefined,
    setSessionName(n: string) {
      this.sessionName = n;
    },
    getSessionName() {
      return this.sessionName;
    },
    registerCommand(name: string, def: { handler(args: string, ctx: unknown): Promise<void> }) {
      this.commands.set(name, def);
    },
  };
  const handle = createStatusLine(pi as unknown as ExtensionAPI, { scheduler: clock.sched, welcome: options.welcome ?? false, home: "/home/u", env: options.color === "truecolor" ? { COLORTERM: "truecolor" } : {} });
  const notices: string[] = [];

  const branch: unknown[] = options.branch ?? [];
  const state = { tokens: null as number | null, window: 1_000_000 };
  const screen: {
    editor?: FrameEditor;
    footer?: { render(w: number): string[] };
    header?: { render(w: number): string[] };
  } = {};
  const widgets = new Map<string, (tui: unknown, theme: unknown) => { render(w: number): string[] }>();
  const onSubmit = { calls: [] as string[] };
  const customs: unknown[] = [];
  const registry = options.registry ?? {
    getAll: () => [],
    getProviderAuthStatus: () => ({ configured: false }),
    getProviderDisplayName: (p: string) => p,
    getRegisteredProviderIds: () => [],
    getProvider: () => undefined,
    find: () => undefined,
  };
  const ctx = {
    hasUI: true,
    mode: options.mode,
    cwd: "/home/u/ops-folder12",
    model: {
      id: "claude-opus",
      provider: "anthropic",
      reasoning: true,
      cost: { input: 1, output: 1, cacheRead: 0.1, cacheWrite: 1 },
      contextWindow: 1_000_000,
    },
    thinkingLevel: "high",
    modelRegistry: registry,
    sessionManager: { getBranch: () => branch },
    getContextUsage: () => ({ tokens: state.tokens, contextWindow: state.window, percent: null }),
    ui: {
      theme,
      setFooter(factory: (tui: unknown, theme: unknown) => { render(w: number): string[] }) {
        screen.footer = factory(tui, theme);
      },
      setHeader(factory: (tui: unknown, theme: unknown) => { render(w: number): string[] }) {
        screen.header = factory(tui, theme);
      },
      setWorkingVisible(visible: boolean) {
        screen.workingVisible = visible;
      },
      setWidget(key: string, factory: unknown) {
        if (factory === undefined) widgets.delete(key);
        else widgets.set(key, factory as (tui: unknown, theme: unknown) => { render(w: number): string[] });
      },
      setEditorComponent(factory: (tui: unknown, theme: unknown, keybindings: unknown) => FrameEditor) {
        const editor = factory(tui, editorTheme, keys);
        editor.onSubmit = (text: string) => onSubmit.calls.push(text);
        screen.editor = editor;
      },
      notify(message: string) {
        notices.push(message);
      },
      custom(factory: unknown, options: unknown) {
        customs.push({ factory, options });
        return new Promise(() => {});
      },
    },
  } as unknown as ExtensionContext;

  const fire = (name: string, event: unknown) => {
    for (const h of handlers.get(name) ?? []) h(event, ctx);
  };
  const emit = (channel: string, data: unknown) => {
    for (const h of channels.get(channel) ?? []) h(data);
  };
  // The frame: top border, text rows, bottom border. With an empty prompt that is three lines.
  const footerRaw = (width = 120) => screen.editor?.render(width).join("\n") ?? screen.footer?.render(width).join("\n") ?? "";
  const footerText = (width = 120) => strip(footerRaw(width));
  const headerText = (width = 80) => strip(screen.header?.render(width).join("") ?? "");
  // Lets the git refresh promises settle. No timers involved.
  const flush = async () => {
    for (let i = 0; i < 20; i++) await Promise.resolve();
  };
  return { clock, renders, state, branch, fire, emit, screen, footerText, footerRaw, headerText, flush, onSubmit, customs, ctx, commands: pi.commands, widgets, entries: pi.entries, notices, mascot: () => handle.mascotState() };
}

test("session_start installs a one-line header and the framed prompt editor with no footer frame", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  const header = s.headerText(80);
  assert.ok(header.startsWith("spidair v"), header);
  assert.ok(header.includes("/hotkeys"));
  assert.ok(header.includes("ctrl+p model"));
  assert.ok(header.includes("esc interrupt"));
  assert.ok(!header.includes("█"), "no logo art");
  assert.ok(s.screen.editor instanceof FrameEditor, "the prompt is the framed editor");
  assert.deepEqual(s.screen.footer?.render(120), [], "the separate footer frame is gone");
});

test("an empty session shows the spider welcome, which settles, then a message collapses it to one line", () => {
  const s = setup({ welcome: true });
  s.fire("session_start", { reason: "startup" });
  const early = s.headerText(120);
  assert.ok(early.includes("(●)"), "spider while falling");
  assert.ok(!early.includes("esc interrupt"), "hints not typed yet");
  s.clock.advance(3000);
  const settled = s.headerText(120);
  assert.ok(settled.includes("s p i d a i r"));
  assert.ok(settled.includes("esc interrupt"));
  assert.equal(s.clock.pending() >= 0, true);
  s.branch.push({ type: "message", message: { role: "user", content: "hi" } });
  assert.ok(s.headerText(120).startsWith("spidair v"));
});

test("welcome B: sessions load after the first frame; alt+1 resumes through /resume-recent only while it shows", async () => {
  const dir = mkdtempSync(join(tmpdir(), "status-welcome-"));
  const session = join(dir, "old.jsonl");
  writeFileSync(session, [{ type: "session", id: "x" }, { type: "message", message: { role: "user", content: "old work" } }].map((e) => JSON.stringify(e)).join("\n") + "\n");
  const s = setup({ welcome: true });
  const sm = s.ctx.sessionManager as unknown as Record<string, unknown>;
  sm.getSessionDir = () => dir;
  sm.getSessionFile = () => join(dir, "current.jsonl");
  s.fire("session_start", { reason: "startup" });
  const editor = s.screen.editor!;
  // Before anything is drawn the key is not ours.
  editor.handleInput("\x1b1");
  assert.deepEqual(s.onSubmit.calls, []);
  s.headerText(120);
  for (let i = 0; i < 100 && s.onSubmit.calls.length === 0; i++) {
    await new Promise((r) => setTimeout(r, 10));
    s.headerText(120);
    editor.setText("");
    editor.handleInput("\x1b1");
  }
  assert.deepEqual(s.onSubmit.calls, ["/resume-recent 1"]);
  // alt+2: no second session, so the key passes on.
  editor.handleInput("\x1b2");
  assert.deepEqual(s.onSubmit.calls, ["/resume-recent 1"]);
  let switched: string | undefined;
  await s.commands.get("resume-recent")!.handler("1", { ...s.ctx, switchSession: async (p: string) => ((switched = p), { cancelled: false }) });
  assert.equal(switched, session);
  // Once the session has a message the welcome is gone and alt+1 is not taken.
  s.branch.push({ type: "message", message: { role: "user", content: "hi" } });
  s.headerText(120);
  editor.handleInput("\x1b1");
  assert.deepEqual(s.onSubmit.calls, ["/resume-recent 1"]);
});

test("a narrow terminal keeps the one-line header", () => {
  const s = setup({ welcome: true });
  s.fire("session_start", { reason: "startup" });
  assert.ok(s.headerText(40).startsWith("spidair v"));
});

test("session_start hides Pi's own Working row, the bottom row keeps the spinner", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  assert.equal((s.screen as { workingVisible?: boolean }).workingVisible, false);
});

test("the frame: top border, one text row, bottom border; the status is in the borders", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  const lines = s.footerText(120).split("\n");
  assert.equal(lines.length, 3, s.footerText(120));
  assert.ok(lines[0].startsWith("╭─ "), lines[0]);
  assert.ok(lines[0].includes("claude-opus"), lines[0]);
  assert.ok(lines[2].startsWith("╰─ "), lines[2]);
  assert.ok(lines[2].includes("↑ 0"), lines[2]);
});

test("the one-line fallback is used outside the TUI: one line, no frame, the same items", () => {
  const s = setup({ mode: "rpc" });
  s.fire("session_start", { reason: "startup" });
  assert.equal(s.screen.editor, undefined, "no custom editor outside the TUI");
  const line = s.footerText(120).split("\n");
  assert.equal(line.length, 1);
  assert.ok(!line[0].includes("╭"), line[0]);
  assert.ok(line[0].includes("claude-opus ◕ high"), line[0]);
  assert.ok(line[0].includes("↑ 0"), line[0]);
});

test("idle harness: nothing animates, so no timers and no redraws", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  s.footerText(120);
  assert.equal(s.clock.pending(), 0);
  s.clock.advance(5000);
  assert.equal(s.renders.count, 0);
  assert.equal(s.clock.pending(), 0);
});

test("working: one ticker at 8 frames per second, stops on agent_end", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  s.fire("agent_start", {});
  assert.equal(s.clock.pending(), 1);
  s.clock.advance(1000);
  // 8 timer frames plus one event redraw from agent_start. Redraws stop once the text stops changing.
  assert.ok(s.renders.count >= 6 && s.renders.count <= 9, `renders ${s.renders.count}`);
  assert.ok(s.footerText(120).includes("1s"), s.footerText(120));

  s.fire("agent_end", {});
  s.clock.advance(4000);
  // The success hold (3 s) has expired and the ticker is stopped. Only the sleep countdown (10 min) is left.
  assert.equal(s.clock.pending(), 1);
  const settled = s.renders.count;
  s.clock.advance(5000);
  assert.equal(s.renders.count, settled, "no redraws after the turn ended");
});

test("numbers count up over about 300 ms instead of jumping", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  s.fire("message_start", { message: { role: "assistant", usage: usage(0, 0, 0, 0) } });
  s.fire("message_end", { message: { role: "assistant", usage: usage(1000, 0, 0, 0) } });
  assert.ok(s.footerText(120).includes("↑ 0 "), s.footerText(120));
  s.clock.advance(150);
  assert.ok(s.footerText(120).includes("↑ 875"), s.footerText(120));
  s.clock.advance(200);
  assert.ok(s.footerText(120).includes("↑ 1k"), s.footerText(120));
});

test("loading state pulses bold on and off every 600 ms and keeps the ticker alive", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  s.emit(MODEL_STATE_CHANNEL, { state: "loading", detail: "llama" });
  assert.equal(s.clock.pending(), 1);
  assert.ok(s.footerRaw(120).includes("<b>[warning:loading: llama]</b>"), s.footerRaw(120));
  s.clock.advance(600);
  assert.ok(!s.footerRaw(120).includes("<b>[warning:loading"), s.footerRaw(120));
  s.clock.advance(600);
  assert.ok(s.footerRaw(120).includes("<b>[warning:loading: llama]</b>"));
});

test("model state from the bus shows the state glyph and text in the top border", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  s.emit(MODEL_STATE_CHANNEL, { state: "swapping", detail: "gemma" });
  assert.ok(s.footerText(120).split("\n")[0].includes("⇄ swapping: gemma"), s.footerText(120));
  s.emit(MODEL_STATE_CHANNEL, { state: "nonsense" });
  assert.ok(s.footerText(120).includes("⇄ swapping: gemma"));
});

test("thinking tokens show only while the channel says active", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  s.emit(THINKING_CHANNEL, { tokens: 3200, active: true });
  s.clock.advance(400);
  assert.ok(s.footerText(120).includes("✦ 3.2k"), s.footerText(120));
  s.emit(THINKING_CHANNEL, { tokens: 3200, active: false });
  s.clock.advance(400);
  assert.ok(!s.footerText(120).includes("✦"), s.footerText(120));
});

test("git branch and dirty count come from pi.exec and show in the top border", async () => {
  const s = setup({
    exec: async (_command, args) => {
      if (args[0] === "rev-parse") return { code: 0, stdout: "main\n" };
      return { code: 0, stdout: " M a.ts\n?? b.ts\n" };
    },
  });
  s.fire("session_start", { reason: "startup" });
  await s.flush();
  assert.ok(s.footerText(120).split("\n")[0].includes("⑂ main ?2"), s.footerText(120));
});

test("a directory that is not a git repository shows no branch", async () => {
  const s = setup({ exec: async () => ({ code: 128, stdout: "" }) });
  s.fire("session_start", { reason: "startup" });
  await s.flush();
  assert.ok(!s.footerText(120).includes("⑂"));
});

test("config status-line.icons = ascii switches every glyph to ASCII", () => {
  const dir = mkdtempSync(join(tmpdir(), "status-line-"));
  const file = join(dir, "config.json");
  writeFileSync(file, JSON.stringify({ "status-line": { icons: "ascii" } }));
  const previous = process.env.SPIDAIR_CONFIG;
  process.env.SPIDAIR_CONFIG = file;
  try {
    const s = setup();
    s.fire("session_start", { reason: "startup" });
    const text = s.footerText(120);
    assert.ok(text.startsWith("+- "), text);
    assert.match(text.replace(/\x1b_pi:[^\x07]*\x07/g, ""), /^[\x20-\x7e\n]*$/);
  } finally {
    if (previous === undefined) delete process.env.SPIDAIR_CONFIG;
    else process.env.SPIDAIR_CONFIG = previous;
  }
});

test("after session_shutdown the ticker is stopped and the bus is no longer listened to", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  s.fire("agent_start", {});
  assert.equal(s.clock.pending(), 1);
  s.fire("session_shutdown", { reason: "quit" });
  assert.equal(s.clock.pending(), 0);
  s.emit(MODEL_STATE_CHANNEL, { state: "busy" });
  s.clock.advance(2000);
  assert.equal(s.clock.pending(), 0);
  assert.ok(!s.footerText(120).includes("busy"));
});

test("a blocked call adds nothing to the status line: no guard marker, no flash", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  s.emit("spidair:secret-mode", { mode: "block" });
  s.emit("spidair:secret-block", { rule: "aws-access-key" });
  s.clock.advance(1000);
  const text = s.footerText(120);
  assert.ok(!text.includes("guard"), text);
  assert.ok(!text.includes("secret"), text);
  assert.equal(s.clock.pending(), 0, "no flash timer");
});

test("/model at the prompt opens the models panel and does not run the built-in command", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  s.screen.editor?.setText("/model");
  s.screen.editor?.handleInput("\r");
  assert.equal(s.customs.length, 1, "the panel opened as an overlay");
  assert.deepEqual((s.customs[0] as { options: { overlay: boolean } }).options.overlay, true);
  assert.deepEqual(s.onSubmit.calls, [], "the built-in /model handler was not called");
  assert.equal(s.screen.editor?.getText(), "");
});

test("/login at the prompt opens the login panel", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  s.screen.editor?.setText("/login");
  s.screen.editor?.handleInput("\r");
  assert.equal(s.customs.length, 1);
  assert.deepEqual(s.onSubmit.calls, []);
});

test("an ordinary prompt is submitted as before", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  s.screen.editor?.setText("hello there");
  s.screen.editor?.handleInput("\r");
  assert.equal(s.customs.length, 0);
  assert.deepEqual(s.onSubmit.calls, ["hello there"]);
});

// Juggling: the user types in the prompt. The clock is fake, so the 2 s quiet period and the 10 min sleep are exact.
const typeInto = (s: ReturnType<typeof setup>, text: string) => {
  for (const ch of text) s.screen.editor?.handleInput(ch);
};

test("typing in the prompt plays juggling from the first change, and rests 2 s after the last change", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  assert.equal(s.mascot(), "idle");
  typeInto(s, "h");
  assert.equal(s.mascot(), "juggling");
  s.clock.advance(1500);
  typeInto(s, "i");
  s.clock.advance(1500);
  assert.equal(s.mascot(), "juggling", "a later change restarts the quiet period");
  s.clock.advance(600);
  assert.equal(s.mascot(), "idle", "2 s after the last change the clip exits to idle");
});

test("submit and cursor moves do not start juggling, and a burst of keys keeps one timer", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  typeInto(s, "a".repeat(40));
  assert.equal(s.clock.pending(), 1, "one quiet-period timer for the whole burst");
  s.clock.advance(2100);
  assert.equal(s.mascot(), "idle");
  s.screen.editor?.handleInput("\x1b[D");
  assert.equal(s.mascot(), "idle", "a cursor move changes no text");
  s.screen.editor?.handleInput("\r");
  assert.equal(s.mascot(), "idle", "submit clears the text but is not typing");
});

test("while the agent works the laptop stays, and typing does not flip it", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  s.fire("agent_start", {});
  assert.equal(s.mascot(), "typing");
  typeInto(s, "x");
  assert.equal(s.mascot(), "typing");
  s.fire("agent_end", {});
  assert.equal(s.mascot(), "juggling", "after the run the user's typing plays on the success flash");
});

test("error and blocked win over juggling; juggling returns when the prompt dialog ends", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  typeInto(s, "x");
  s.fire("ui_prompt_start", {});
  assert.equal(s.mascot(), "blocked");
  s.fire("ui_prompt_end", {});
  assert.equal(s.mascot(), "juggling");
});

test("a read tool call in progress shows reading, ends with the call; other tools do not", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  s.fire("agent_start", {});
  s.fire("tool_execution_start", { toolCallId: "t1", toolName: "bash" });
  assert.equal(s.mascot(), "typing");
  s.fire("tool_execution_start", { toolCallId: "r1", toolName: "read" });
  typeInto(s, "x");
  assert.equal(s.mascot(), "reading", "reading beats the laptop and juggling");
  s.fire("tool_execution_end", { toolCallId: "r1", toolName: "read", isError: false });
  assert.equal(s.mascot(), "typing");
});

test("typing after a long rest wakes the mascot; it sleeps again 10 min after the typing stops", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  s.fire("agent_start", {});
  s.fire("agent_end", {});
  s.clock.advance(5 * 60_000);
  typeInto(s, "x");
  assert.equal(s.mascot(), "juggling");
  s.clock.advance(2000);
  assert.equal(s.mascot(), "idle");
  s.clock.advance(10 * 60_000 - 1);
  assert.equal(s.mascot(), "idle");
  s.clock.advance(1);
  assert.equal(s.mascot(), "sleeping");
});

test("no timer is pending once the prompt is quiet and the mascot is idle, except the sleep timer", () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  typeInto(s, "abc");
  s.clock.advance(2100);
  assert.equal(s.clock.pending(), 1, "only the sleep timer is left");
});

// The idle clip holds one pose for 3.2 s. The ticker used to wake 8 times a second through it to compare text that
// could not have changed; it now sleeps to the next frame the mascot can draw (capped at a second).
test("an idle mascot ticks at its own frame pace, not at the frame rate", () => {
  // The mascot is off in this repo's config, so the session turns it on the way the settings page does.
  const s = setup({ color: "truecolor", branch: [{ type: "custom", customType: "spidair.status-line", data: { mascot: true } }] });
  const armMs: number[] = [];
  const setTimer = s.clock.sched.setTimer;
  s.clock.sched.setTimer = (fn, ms) => {
    armMs.push(ms);
    return setTimer(fn, ms);
  };
  s.fire("session_start", { reason: "startup" });
  s.clock.advance(2000);
  const before = armMs.length;
  s.clock.advance(10_000);
  // The idle clip changes 7 times per 4.04 s loop, with one 3.2 s hold: about 2.5 wakes/s instead of the 8/s frame rate.
  const perSecond = (armMs.length - before) / 10;
  assert.ok(perSecond <= 3, `timer wakes per idle second: ${perSecond} (${armMs.join(",")})`);
  assert.ok(armMs.includes(1000), "a held pose waits, up to the one-second cap, instead of the frame interval");
});

test("/rename takes the whole rest of the line as the name, quotes optional; no argument shows the current name", async () => {
  const s = setup();
  s.fire("session_start", { reason: "startup" });
  const rename = s.commands.get("rename");
  assert.ok(rename);
  const pi = (s as unknown as { ctx: { ui: unknown } }).ctx;
  await rename.handler("xyz", pi);
  await rename.handler("  This is a name still  ", pi);
  await rename.handler('"quoted name"', pi);
  await rename.handler("", pi);
  assert.ok(s.notices.some((n) => n.includes("Session renamed: This is a name still")), s.notices.join("|"));
  assert.ok(s.notices.some((n) => n.includes("Session renamed: quoted name")));
  assert.ok(s.notices.some((n) => n.includes("Session name: quoted name")));
});
