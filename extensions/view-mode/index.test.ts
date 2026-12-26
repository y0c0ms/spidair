import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { visibleWidth } from "@earendil-works/pi-tui";
import { createViewMode, VIEW_CHANNEL, VIEW_ENTRY, VIEW_SHORTCUT } from "./index.ts";

type Entry = { type: string; customType?: string; data?: unknown };
type Render = { render(width: number): readonly string[] };
type ToolRenderer = {
  renderCall(args: unknown, theme: unknown): Render;
  renderResult(result: unknown, options: { expanded: boolean; isPartial: boolean }, theme: unknown, ctx: unknown): Render;
};
type Resolver = (tool: string, next: () => unknown) => unknown;
type CommandOptions = {
  handler: (args: string, ctx: unknown) => Promise<void>;
  getArgumentCompletions?: (prefix: string) => unknown;
};

// Theme fake: colour tones become [tone]text, bold becomes <b>text</b>.
const theme = {
  fg: (tone: string, text: string) => `[${tone}]${text}`,
  bold: (text: string) => `<b>${text}</b>`,
  bg: (color: string, text: string) => `{${color}:${text}}`,
};
const strip = (s: string) => s.replace(/<\/?b>/g, "").replace(/\[\w+\]/g, "");
// Text pads every line to the width, so trailing spaces are dropped before comparing.
const lines = (component: Render) => [...component.render(200)].map((line) => line.trimEnd());
const keyHint = (_key: string, description: string) => `ctrl+o ${description}`;

// Fake pi and ctx. The branch array stands for the session entries that getBranch returns.
function rig(branch: Entry[] = []) {
  const handlers = new Map<string, (event: unknown, ctx: unknown) => void>();
  const shortcuts = new Map<string, { handler: (ctx: unknown) => Promise<void> }>();
  const commands = new Map<string, CommandOptions>();
  const published: Array<{ channel: string; data: unknown }> = [];
  const transforms: string[][] = [];
  const state = {
    resolver: undefined as Resolver | undefined,
    transformer: undefined as ((markdown: string) => string) | undefined,
    labels: [] as Array<string | undefined>,
    notes: [] as Array<[string, string]>,
    expanded: false,
    toggles: [] as boolean[],
  };
  const pi = {
    getThinkingLevel: () => "medium",
    on(name: string, handler: (event: unknown, ctx: unknown) => void) {
      handlers.set(name, handler);
    },
    registerToolRenderer(resolver: Resolver) {
      state.resolver = resolver;
    },
    registerMarkdownTransformer(transformer: (markdown: string) => string, options?: { messageTypes?: string[] }) {
      state.transformer = transformer;
      transforms.push([...(options?.messageTypes ?? [])]);
    },
    registerShortcut(key: string, options: { handler: (ctx: unknown) => Promise<void> }) {
      shortcuts.set(key, options);
    },
    registerCommand(name: string, options: CommandOptions) {
      commands.set(name, options);
    },
    appendEntry(customType: string, data: unknown) {
      branch.push({ type: "custom", customType, data });
    },
    events: {
      emit(channel: string, data: unknown) {
        published.push({ channel, data });
      },
      on() {
        return () => {};
      },
    },
  };
  const ctx = {
    ui: {
      notify(message: string, type: string) {
        state.notes.push([message, type]);
      },
      setHiddenThinkingLabel(label?: string) {
        state.labels.push(label);
      },
      getToolsExpanded: () => state.expanded,
      setToolsExpanded(value: boolean) {
        state.toggles.push(value);
        state.expanded = value;
      },
    },
    sessionManager: { getBranch: () => branch },
  };
  const api = createViewMode(pi as unknown as ExtensionAPI);
  const start = () => handlers.get("session_start")?.({ reason: "startup" }, ctx as unknown as ExtensionContext);
  const shortcut = (key = VIEW_SHORTCUT) => shortcuts.get(key)?.handler(ctx);
  const command = (args: string) => commands.get("view")?.handler(args, ctx);
  const renderer = (tool: string) => state.resolver?.(tool, () => "PI_BUILTIN") as ToolRenderer;
  return { api, state, published, transforms, shortcuts, commands, branch, start, shortcut, command, renderer, pi };
}

// Runs fn with SPIDAIR_CONFIG pointing at a temp config file. The file is absent when config is undefined.
async function withConfig(config: unknown, fn: () => Promise<void>) {
  const dir = mkdtempSync(join(tmpdir(), "view-mode-"));
  const file = join(dir, "config.json");
  if (config !== undefined) writeFileSync(file, JSON.stringify(config));
  const previous = process.env.SPIDAIR_CONFIG;
  process.env.SPIDAIR_CONFIG = file;
  try {
    await fn();
  } finally {
    if (previous === undefined) delete process.env.SPIDAIR_CONFIG;
    else process.env.SPIDAIR_CONFIG = previous;
  }
}

test("starts in work by default, sets the thinking label and publishes the mode", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    assert.equal(r.api.getMode(), "work");
    assert.deepEqual(r.state.labels, [""]);
    assert.deepEqual(r.published.at(-1), { channel: VIEW_CHANNEL, data: { mode: "work" } });
    assert.equal(r.transforms.at(-1)?.join(","), "user,assistant-thinking");
  });
});

test("view-mode.default sets the start mode, and an invalid value falls back to work", async () => {
  await withConfig({ "view-mode": { default: "quiet" } }, async () => {
    const r = rig();
    r.start();
    assert.equal(r.api.getMode(), "quiet");
  });
  await withConfig({ "view-mode": { default: "loud" } }, async () => {
    const r = rig();
    r.start();
    assert.equal(r.api.getMode(), "work");
  });
});

test("the shortcut is ctrl+alt+v and cycles quiet, work, full, quiet, saving and notifying each change", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    assert.ok(r.shortcuts.has("ctrl+alt+v"));
    await r.shortcut();
    assert.equal(r.api.getMode(), "full");
    assert.equal(r.state.labels.at(-1), undefined, "full restores Pi's default hidden label");
    assert.deepEqual(r.state.notes.at(-1), ["View: full", "info"]);
    assert.deepEqual(r.branch.at(-1), { type: "custom", customType: VIEW_ENTRY, data: { mode: "full" } });
    await r.shortcut();
    assert.equal(r.api.getMode(), "quiet");
    await r.shortcut();
    assert.equal(r.api.getMode(), "work");
    assert.deepEqual(
      r.published.map((p) => (p.data as { mode: string }).mode),
      ["work", "full", "quiet", "work"],
    );
    assert.equal(r.state.notes.length, 3);
  });
});

test("/view sets a named mode, cycles with no argument, and rejects unknown names", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    await r.command("quiet");
    assert.equal(r.api.getMode(), "quiet");
    await r.command("");
    assert.equal(r.api.getMode(), "work");
    await r.command("loud");
    assert.equal(r.api.getMode(), "work", "unknown name keeps the mode");
    assert.deepEqual(r.state.notes.at(-1), ['Unknown view "loud". Use quiet, work or full.', "error"]);
    await r.command("full");
    assert.equal(r.api.getMode(), "full");
  });
});

test("/view completes mode names from a prefix", () => {
  const r = rig();
  const completions = r.commands.get("view")?.getArgumentCompletions?.("q");
  assert.deepEqual(completions, [{ value: "quiet", label: "quiet" }]);
  assert.equal(r.commands.get("view")?.getArgumentCompletions?.("x"), null);
});

test("the mode persists as a session entry and a new instance restores it from the branch", async () => {
  await withConfig({ "view-mode": { default: "work" } }, async () => {
    const first = rig();
    first.start();
    await first.command("full");
    const second = rig(first.branch);
    second.start();
    assert.equal(second.api.getMode(), "full");
    assert.deepEqual(second.published.at(-1), { channel: VIEW_CHANNEL, data: { mode: "full" } });
  });
});

test("restore uses the latest saved mode on the branch, over the config default", async () => {
  const branch: Entry[] = [
    { type: "custom", customType: VIEW_ENTRY, data: { mode: "full" } },
    { type: "message" },
    { type: "custom", customType: "other", data: { mode: "work" } },
    { type: "custom", customType: VIEW_ENTRY, data: { mode: "quiet" } },
    { type: "custom", customType: VIEW_ENTRY, data: { mode: "bogus" } },
  ];
  await withConfig({ "view-mode": { default: "full" } }, async () => {
    const r = rig(branch);
    r.start();
    assert.equal(r.api.getMode(), "quiet");
  });
});

test("a session with no saved entry starts from the config default", async () => {
  await withConfig({ "view-mode": { default: "quiet" } }, async () => {
    const r = rig([{ type: "message" }]);
    r.start();
    assert.equal(r.api.getMode(), "quiet");
    assert.equal(r.state.labels.at(-1), "");
  });
});

// The context Pi passes a renderer: the row state that a call and its result share, and what the renderer reads.
const rowCtx = (over: Record<string, unknown> = {}) => ({
  state: {},
  executionStarted: false,
  outputPad: 0,
  isError: false,
  keyHint,
  invalidate() {},
  ...over,
});
const ok = (text: string) => ({ content: [{ type: "text", text }], details: undefined });
const done = { expanded: false, isPartial: false };
// No tags, so the widths are the real cells.
const plainTheme = { fg: (_tone: string, text: string) => text, bold: (text: string) => text };
const SUBAGENT_SGR = "\x1b[38;2;143;127;227m";
const squash = (value: string) => value.replace(/\s+/g, "");
// The call rows of a tool, without the blank line that starts each call.
const shown = (component: Render) => lines(component).filter((line) => line !== "");

test("every tool gets the renderer with the self shell, so Pi's boxed fill is not drawn", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    for (const tool of ["read", "bash", "edit", "write", "subagent", "mcp__files__list", "some_unknown"]) {
      const renderer = r.renderer(tool) as ToolRenderer & { renderShell?: string };
      assert.equal(renderer.renderShell, "self", tool);
      assert.equal(typeof renderer.renderCall, "function", tool);
      assert.equal(typeof renderer.renderResult, "function", tool);
    }
  });
});

test("the call header is a glyph, the bold name, then every argument as key=value", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    const out = shown(r.renderer("bash").renderCall({ command: "npm test", timeout: 30 }, theme, rowCtx()));
    // bash is a card: the header sits in the top border.
    assert.equal(out.length, 1);
    assert.match(strip(out[0]), /^\s*╭─ ● bash {2}\$ npm test ─+╮$/);
    // A one-line tool (grep) is the plain header.
    assert.deepEqual(shown(r.renderer("grep").renderCall({ pattern: "x" }, theme, rowCtx())).map(strip), ['● grep  "x"']);
  });
});

test("the glyph takes its colour from the state: dim while running, green when done, red on error", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    const bash = r.renderer("bash");
    const args = { command: "x" };
    const ctx = rowCtx();
    // The card border takes the state colour too: accent running, success done, error failed.
    assert.match(shown(bash.renderCall(args, theme, ctx))[0], /^\s*\[accent\]╭─ \[dim\]●/);
    bash.renderResult(ok("done"), done, theme, ctx);
    assert.match(shown(bash.renderCall(args, theme, ctx))[0], /^\s*\[success\]╭─ \[success\]●/);

    const bad = rowCtx({ isError: true });
    bash.renderResult({ content: [{ type: "text", text: "boom" }], details: undefined }, done, theme, bad);
    assert.match(shown(bash.renderCall(args, theme, bad))[0], /\[error\]╭─ \[error\]●/);

    const subagent = r.renderer("subagent");
    assert.match(strip(shown(subagent.renderCall({ agent: "a", task: "t" }, theme, rowCtx()))[0]), /^▸ a  t$/);
  });
});

test("quiet hides failed tool calls and results completely", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    await r.command("quiet");
    const bad = { content: [{ type: "text", text: "trace\nCommand exited with code 1" }], details: undefined };
    assert.deepEqual(lines(r.renderer("bash").renderCall({ command: "exit 1" }, theme, rowCtx())), []);
    assert.deepEqual(lines(r.renderer("bash").renderResult(bad, done, theme, rowCtx({ isError: true }))), []);
  });
});

test("work: a one-line tool's result is dim, indented, first 2 + last 2 lines; a read shows nothing until ctrl+o", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    const out = lines(r.renderer("grep").renderResult(ok("a\nb\nc\nd\ne\nf\ng"), done, theme, rowCtx()));
    assert.ok(out[0].startsWith("[dim]  a"), out[0]);
    assert.deepEqual(out.map(strip), ["  a", "  b", "  ┄ 3 lines hidden · ctrl+o to expand ┄", "  f", "  g"]);
    assert.deepEqual(lines(r.renderer("read").renderResult(ok("a\nb"), done, theme, rowCtx())), []);
    assert.deepEqual(lines(r.renderer("read").renderResult(ok("a\nb"), { ...done, expanded: true }, theme, rowCtx())).map(strip), ["  a", "  b"]);
  });
});

test("quiet hides tool call headers, subagent calls, edit diffs, and passing results completely", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    await r.command("quiet");
    const bash = r.renderer("bash");
    const ctx = rowCtx();
    assert.deepEqual(lines(bash.renderCall({ command: "npm test" }, theme, ctx)), []);
    assert.deepEqual(lines(bash.renderResult(ok("all green"), done, theme, ctx)), []);
    assert.deepEqual(lines(r.renderer("subagent").renderCall({ agent: "scout", task: "x" }, theme, rowCtx())), []);
    const diffRes = { content: [{ type: "text", text: "Applied" }], details: { diff: " 1 keep\n-2 a\n+2 b" } };
    assert.deepEqual(lines(r.renderer("edit").renderResult(diffRes, done, theme, rowCtx({ args: { path: "a.ts" } }))), []);
  });
});

test("full: edit shows its header only, the diff comes with the result", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    await r.command("full");
    const out = shown(r.renderer("edit").renderCall({ path: "a.ts", oldText: "a = 1", newText: "a = 2" }, theme, rowCtx()));
    assert.deepEqual(out.map(strip), ['● edit  a.ts']);
  });
});

test("an edit result is the diff view: the header with the counts, side by side at 200 columns, bars on the changed line", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    const result = { content: [{ type: "text", text: "Applied" }], details: { diff: " 1 keep\n-2 a = 1\n+2 a = 2\n 3 end" } };
    const out = lines(r.renderer("edit").renderResult(result, done, theme, rowCtx({ args: { path: "a.ts" } })));
    assert.equal(strip(out[0]), "a.ts  diff +1 -1");
    assert.equal(out.length, 4);
    assert.ok(out[2].includes(" │ "), out[2]);
    assert.ok(out[2].includes("[toolDiffRemoved]▌"), out[2]);
    assert.ok(out[2].includes("[toolDiffAdded]▌"), out[2]);
    assert.ok(out[2].includes("{searchMatchBg:1}") && out[2].includes("{searchMatchBg:2}"), out[2]);
  });
});

test("full: a 5000-line bash result is a card with its first and last 8 lines and the hidden count", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    await r.command("full");
    const text = Array.from({ length: 5000 }, (_, i) => `row ${i + 1}`).join("\n");
    const out = lines(r.renderer("bash").renderResult({ content: [{ type: "text", text }], details: undefined }, done, theme, rowCtx())).map(strip);
    assert.equal(out.length, 8 + 1 + 8 + 1);
    assert.match(out[0], /^\s*│ row 1\s+│$/);
    assert.match(out[8], /4984 lines hidden/);
    assert.match(out[16], /│ row 5000\s+│$/);
    assert.match(out[17], /^\s*╰─+╯$/);
  });
});

test("a long task argument is wrapped in full at 60, 80 and 120 columns when expanded (ctrl+o)", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    const task = Array.from({ length: 30 }, (_, i) => `word${i}`).join(" ");
    const spawn = r.renderer("subagent");
    for (const width of [60, 80, 120]) {
      const component = spawn.renderCall({ name: "gravity_e", task }, plainTheme, rowCtx({ expanded: true })) as unknown as Render;
      const out = [...component.render(width)];
      for (const line of out) assert.ok(visibleWidth(line) <= width, `${width}: ${JSON.stringify(line)}`);
      assert.ok(out.length >= 2, `${width} columns wraps`);
      assert.ok(squash(out.join("")).includes(squash(task)), `${width} columns keeps the whole task`);
    }
  });
});

test("an MCP or unknown tool gets the same header, with its arguments in full", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    const out = shown(r.renderer("mcp__files__list").renderCall({ query: "notes" }, theme, rowCtx()));
    assert.deepEqual(out.map(strip), ['● mcp__files__list query="notes"']);
  });
});

test("an image read is only its header in work, and a blank line after", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    const read = r.renderer("read");
    assert.deepEqual(shown(read.renderCall({ path: "pic.png" }, theme, rowCtx())).map(strip), ['● read  pic.png']);
    const image = { content: [{ type: "image", data: "x", mimeType: "image/png" }], details: undefined };
    assert.deepEqual(lines(read.renderResult(image, done, theme, rowCtx())), []);
  });
});

test("a mode change redraws tool rows by toggling ctrl+o, and ctrl+o keeps its state", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    r.state.expanded = true;
    await r.command("quiet");
    assert.deepEqual(r.state.toggles, [false, true]);
    assert.equal(r.state.expanded, true);
  });
});

test("thinking: hidden in quiet; work and full keep the markdown for ctrl+t; the one-line hook hides only in quiet", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    const thinking = { messageType: "assistant-thinking" };
    const hook = (globalThis as { __spidairThinkingLabel?: { hidden(): boolean; line(i: unknown, w: number): string } }).__spidairThinkingLabel;
    assert.equal(r.state.transformer?.("the plan", thinking), "the plan");
    assert.equal(hook?.hidden(), false);
    assert.match([hook?.line({ thinking: "the plan", active: false, key: "t:0" }, 80) ?? ""].flat().join("\n"), /thought/);
    await r.command("quiet");
    assert.equal(hook?.hidden(), true);
    assert.equal(r.state.transformer?.("the plan", thinking), "");
    await r.command("full");
    assert.equal(r.state.transformer?.("the plan", thinking), "the plan");
  });
});

test("the user prompt gets the ❯ glyph through the same transformer", async () => {
  await withConfig(undefined, async () => {
    const r = rig();
    r.start();
    assert.equal(r.state.transformer?.("do it again", { messageType: "user" }), "❯ do it again");
  });
});

test("the channel name and entry type match the contract", () => {
  assert.equal(VIEW_CHANNEL, "spidair:view-mode");
  assert.equal(VIEW_ENTRY, "view-mode");
});
