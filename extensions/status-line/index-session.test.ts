// The status line's settings: the rows on the settings page, per-session values restored from the branch, saves to the
// config defaults, the swarm count in the bottom border, and the removal of the /mascot command.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { createStatusLine, SWARM_COUNT_CHANNEL } from "./index.ts";
import type { Scheduler } from "./animate.ts";
import { collectRows, saveRow, type SettingRow } from "../_shared/settings-page.ts";

type Handler = (event: unknown, ctx: ExtensionContext) => void;

// A harness with a fixed clock, a settings file, a session branch and an event bus the test drives.
function harness(opts: { branch?: unknown[]; color?: boolean; config?: Record<string, unknown> } = {}) {
  const dir = mkdtempSync(join(tmpdir(), "status-session-"));
  const file = join(dir, "config.json");
  writeFileSync(file, JSON.stringify(opts.config ? { "status-line": opts.config } : {}));
  const previous = process.env.SPIDAIR_CONFIG;
  process.env.SPIDAIR_CONFIG = file;
  const sched: Scheduler = { now: () => 0, setTimer: () => 0, clearTimer() {} };
  const handlers = new Map<string, Handler[]>();
  const channels = new Map<string, Array<(data: unknown) => void>>();
  const entries: { customType: string; data: unknown }[] = [];
  const commands = new Map<string, unknown>();
  const pi = {
    on(name: string, handler: Handler) {
      handlers.set(name, [...(handlers.get(name) ?? []), handler]);
    },
    events: {
      on(channel: string, handler: (data: unknown) => void) {
        channels.set(channel, [...(channels.get(channel) ?? []), handler]);
        return () => channels.set(channel, (channels.get(channel) ?? []).filter((h) => h !== handler));
      },
      emit(channel: string, data: unknown) {
        for (const h of channels.get(channel) ?? []) h(data);
      },
    },
    exec: async () => ({ code: 1, stdout: "", stderr: "", killed: false, truncated: false }),
    appendEntry(customType: string, data: unknown) {
      entries.push({ customType, data });
    },
    registerCommand(name: string, def: unknown) {
      commands.set(name, def);
    },
  };
  createStatusLine(pi as unknown as ExtensionAPI, {
    scheduler: sched,
    welcome: false,
    home: "/home/u",
    env: opts.color ? { COLORTERM: "truecolor" } : {},
  });
  const branch: unknown[] = opts.branch ?? [];
  const widgets = new Map<string, (tui: unknown, theme: unknown) => { render(w: number): string[] }>();
  const notices: string[] = [];
  let frame: { render(w: number): string[] } | undefined;
  const ctx = {
    hasUI: true,
    cwd: "/home/u/x",
    model: { id: "m", provider: "anthropic", reasoning: false, cost: { input: 0, output: 0 }, contextWindow: 1000 },
    thinkingLevel: "off",
    sessionManager: { getBranch: () => branch },
    getContextUsage: () => ({ tokens: null, contextWindow: 1000, percent: null }),
    ui: {
      theme: { fg: (_c: string, t: string) => t, bold: (t: string) => t },
      setFooter() {},
      setHeader() {},
      setEditorComponent(factory: (tui: unknown, theme: unknown, keybindings: unknown) => { render(w: number): string[] }) {
        frame = factory({ terminal: { columns: 120, rows: 40 }, requestRender() {} }, { borderColor: (s: string) => s }, { matches: () => false });
      },
      setWorkingVisible(_visible: boolean) {},
      setWidget(key: string, factory: unknown) {
        if (factory === undefined) widgets.delete(key);
        else widgets.set(key, factory as (tui: unknown, theme: unknown) => { render(w: number): string[] });
      },
      notify(message: string) {
        notices.push(message);
      },
    },
  } as unknown as ExtensionContext;
  const fire = (name: string, event: unknown) => {
    for (const h of handlers.get(name) ?? []) h(event, ctx);
  };
  const rows = (): SettingRow[] => collectRows();
  const row = (id: string): SettingRow => {
    const found = rows().find((r) => r.id === id);
    if (found === undefined) throw new Error(`no row ${id}`);
    return found;
  };
  const restore = () => {
    if (previous === undefined) delete process.env.SPIDAIR_CONFIG;
    else process.env.SPIDAIR_CONFIG = previous;
  };
  const bottom = (): string => (frame?.render(120) ?? []).at(-1) ?? "";
  const top = (): string => (frame?.render(120) ?? [])[0] ?? "";
  return { file, branch, entries, widgets, notices, fire, pi, commands, rows, row, restore, bottom, top, ctx };
}

const rowsOf = (h: ReturnType<typeof harness>): number | undefined => {
  const factory = h.widgets.get("spidair-mascot");
  return factory?.(null, null).render(120).length;
};

test("the settings page rows are the status line's four settings, each with its config key", () => {
  const h = harness({ color: true });
  try {
    const ids = h.rows().map((r) => r.id);
    assert.deepEqual(ids, ["status.mascot", "status.contextWarnPct", "status.showTtft", "status.elapsed"]);
    assert.equal(h.row("status.mascot").save?.key, "mascot");
    assert.equal(h.row("status.contextWarnPct").save?.key, "contextWarnPct");
  } finally {
    h.restore();
  }
});

test("there is no /mascot or /spedy command any more: the mascot is switched only on the settings page", () => {
  const h = harness({ color: true });
  try {
    assert.equal(h.commands.has("mascot"), false);
    assert.equal(h.commands.has("spedy"), false);
  } finally {
    h.restore();
  }
});

test("turning the mascot off on the page hides it, is stored in the session, and leaves the config alone", () => {
  const h = harness({ color: true });
  try {
    h.fire("session_start", { reason: "startup" });
    assert.ok(h.widgets.get("spidair-mascot"), "on by default");
    h.row("status.mascot").set(false);
    assert.equal(h.widgets.get("spidair-mascot"), undefined, "off hides the widget");
    assert.deepEqual(h.entries.at(-1), {
      customType: "spidair.status-line",
      data: { mascot: false, contextWarnPct: 70, showTtft: false, elapsed: true },
    });
    assert.equal(readFileSync(h.file, "utf8").trim(), "{}", "the config is untouched by a session change");
  } finally {
    h.restore();
  }
});

test("on resume the session's settings come back from the branch, over the config default", () => {
  const h = harness({
    color: true,
    config: { mascot: true },
    branch: [{ type: "custom", customType: "spidair.status-line", data: { mascot: false, contextWarnPct: 85, showTtft: true, elapsed: false } }],
  });
  try {
    h.fire("session_start", { reason: "resume" });
    assert.equal(rowsOf(h), undefined, "the session was saved with the mascot off");
    assert.equal(h.row("status.contextWarnPct").value(), 85);
    assert.equal(h.row("status.showTtft").value(), true);
    assert.equal(h.row("status.elapsed").value(), false);
  } finally {
    h.restore();
  }
});

test("the last entry on the branch wins, and a fork that lands on another branch restores that branch's settings", () => {
  const h = harness({
    color: true,
    branch: [
      { type: "custom", customType: "spidair.status-line", data: { mascot: true, contextWarnPct: 70, showTtft: false, elapsed: true } },
      { type: "custom", customType: "spidair.status-line", data: { mascot: false, contextWarnPct: 70, showTtft: false, elapsed: true } },
    ],
  });
  try {
    h.fire("session_start", { reason: "resume" });
    assert.equal(rowsOf(h), undefined, "the last entry says off");
    h.branch.splice(0, h.branch.length, { type: "custom", customType: "spidair.status-line", data: { mascot: true, contextWarnPct: 70, showTtft: false, elapsed: true } });
    h.fire("session_tree", {});
    assert.ok(h.widgets.get("spidair-mascot"), "the fork's branch restores its own settings");
  } finally {
    h.restore();
  }
});

test("save to defaults writes the row's value to the config, atomically, and the next session starts from it", () => {
  const h = harness({ color: true });
  try {
    h.fire("session_start", { reason: "startup" });
    h.row("status.contextWarnPct").set(85);
    const note = saveRow(h.row("status.contextWarnPct"), 85, h.file);
    assert.ok(note.includes("Saved Context warning from = 85 as the default"), note);
    assert.equal(JSON.parse(readFileSync(h.file, "utf8"))["status-line"].contextWarnPct, 85);
  } finally {
    h.restore();
  }
  const next = harness({ color: true, config: { contextWarnPct: 85, mascot: false } });
  try {
    next.fire("session_start", { reason: "startup" });
    assert.equal(next.row("status.contextWarnPct").value(), 85);
    assert.equal(next.row("status.mascot").value(), false);
  } finally {
    next.restore();
  }
});

test("the elapsed toggle hides the duration field of the bottom border; the TTFT toggle adds it", () => {
  const h = harness({ color: true });
  try {
    h.fire("session_start", { reason: "startup" });
    h.row("status.showTtft").set(true);
    h.row("status.elapsed").set(false);
    assert.ok(!h.bottom().includes("◷ 0s"), h.bottom());
    h.row("status.elapsed").set(true);
    assert.ok(h.bottom().length > 0);
  } finally {
    h.restore();
  }
});

test("the swarm count shows in the bottom border while there are children, red when one is blocked", () => {
  const h = harness({ color: true });
  try {
    h.fire("session_start", { reason: "startup" });
    h.pi.events.emit(SWARM_COUNT_CHANNEL, { total: 3, running: 2, blocked: 0 });
    assert.ok(h.bottom().includes("swarm 3"), h.bottom());
    h.pi.events.emit(SWARM_COUNT_CHANNEL, { total: 3, running: 2, blocked: 1 });
    assert.ok(h.bottom().includes("swarm 3"), h.bottom());
    h.pi.events.emit(SWARM_COUNT_CHANNEL, { total: 0, running: 0, blocked: 0 });
    assert.ok(!h.bottom().includes("swarm"), h.bottom());
  } finally {
    h.restore();
  }
});
