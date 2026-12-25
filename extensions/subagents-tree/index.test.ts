import { test } from "node:test";
import assert from "node:assert/strict";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import subagentsTree, { MODE_ENTRY } from "./index.ts";
import {
  clampRailWidthPct,
  clampTreeSplitPct,
  DEFAULT_LAYOUT,
  filterSwarmNodes,
  type RailLayoutConfig,
} from "./model.ts";
import { SwarmRailComponent } from "./rail.ts";
import { rowsFor, run, sampleRuns } from "./rail-fixtures.ts";

test("railNodes maps watcher runs to the 4-layer Leads tree: Manager, leads, devs; workflows unwrapped", () => {
  const leads = rowsFor(sampleRuns(), { leadsMode: true });
  assert.deepEqual(
    leads.map((n) => `${n.role}:${n.depth}:${n.name}:${n.state}`),
    [
      "MGR:0:Manager:working",
      "LEAD:1:TUI Lead:waiting-child",
      "DEV:2:dev-mermaid:working",
      "DEV:2:dev-diff:working",
      "DEV:2:dev-keys:done",
      "LEAD:1:Docs Lead:done",
    ],
  );

  const wf = rowsFor([
    run({ runId: "wf-1", mode: "workflow", kind: "workflow", agent: undefined, state: "running" }),
    run({ runId: "r1", agent: "worker", label: "task-1", parentId: "wf-1", tokens: 209 }),
    run({ runId: "r2", agent: "worker", label: "task-2", parentId: "wf-1", state: "complete", tokens: 410 }),
  ], { leadsMode: false });
  assert.deepEqual(
    wf.map((n) => `${n.depth}:${n.name}:${n.tokens ?? "-"}`),
    ["0:Manager:-", "1:worker · task-1:209", "1:worker · task-2:410"],
  );
});

test("filterSwarmNodes keeps parent ancestors and never moves the horizontal divider in SwarmRailComponent", () => {
  const nodes = rowsFor(sampleRuns(), { leadsMode: true });
  const filtered = filterSwarmNodes(nodes, "mermaid");
  assert.deepEqual(
    filtered.map((n) => n.id),
    ["mgr", "lead-tui", "dev-mermaid"],
  );

  const saved: RailLayoutConfig[] = [];
  const rail = new SwarmRailComponent(nodes, true, { railWidthPct: 30, treeSplitPct: 45 }, {
    onClose: () => {},
    onSaveLayout: (next) => saved.push(next),
  });

  const before = rail.render(34);
  const divIdxBefore = before.findIndex((l) => l.includes("45%"));
  assert.ok(divIdxBefore > 0, "renders horizontal divider with split percentage");
  assert.equal(before[0].includes("Manager"), true, "Manager starts directly at the top row");
  assert.equal(before.some((l) => /SWARM|LEADS·4L|\[ME\]|\[MGR\]|\[DEV\]/.test(l)), false, "no header banner or role tags");

  // Activate filter and type "mermaid"
  rail.handleInput("/");
  for (const ch of "mermaid") rail.handleInput(ch);
  rail.handleInput("\r");

  const after = rail.render(34);
  const divIdxAfter = after.findIndex((l) => l.includes("45%"));
  // Search bar adds 1 header row, so divider shifts by at most 1 (never collapsing to 2 rows)
  assert.ok(Math.abs(divIdxAfter - divIdxBefore) <= 1, `divider stayed pinned (${divIdxBefore} -> ${divIdxAfter})`);
  assert.equal(rail.getLayout().treeSplitPct, 45);
  assert.equal(saved.length, 0, "filtering does not overwrite user layout");
});

test("horizontal split (-/+) and vertical width (</>) resize and persist via onSaveLayout", () => {
  const nodes = rowsFor(sampleRuns(), { leadsMode: true });
  const saved: RailLayoutConfig[] = [];
  const rail = new SwarmRailComponent(nodes, true, { ...DEFAULT_LAYOUT }, {
    onClose: () => {},
    onSaveLayout: (next) => saved.push(next),
  });

  rail.handleInput("+");
  assert.equal(rail.getLayout().treeSplitPct, 50);
  rail.handleInput(">");
  assert.equal(rail.getLayout().railWidthPct, 32);
  assert.equal(saved.length, 2);
  assert.equal(clampRailWidthPct(999), 65);
  assert.equal(clampTreeSplitPct(2), 15);
});

test("set_swarm_mode switches session leadsMode and appends branch entry", async () => {
  let toolExec:
    | ((
        id: string,
        params: { leadsMode: boolean },
        sig: unknown,
        onUpd: unknown,
        ctx: ExtensionContext,
      ) => Promise<{ details: { leadsMode: boolean } }>)
    | undefined;
  const entries: Array<{ type: string; data: unknown }> = [];
  let beforeStart: ((ev: { systemPrompt?: string }) => { systemPrompt: string } | undefined) | undefined;

  const fakePi = {
    events: { on: () => () => {}, emit: () => {} },
    on(name: string, fn: unknown) {
      if (name === "before_agent_start") beforeStart = fn as typeof beforeStart;
    },
    registerCommand() {},
    registerTool(def: { name: string; execute: typeof toolExec }) {
      if (def.name === "set_swarm_mode") toolExec = def.execute;
    },
    appendEntry(type: string, data: unknown) {
      entries.push({ type, data });
    },
  } as unknown as ExtensionAPI;

  subagentsTree(fakePi);
  assert.ok(toolExec);
  assert.ok(beforeStart);

  const notes: string[] = [];
  const fakeCtx = { ui: { notify: (m: string) => notes.push(m) } } as unknown as ExtensionContext;

  const r1 = await toolExec("t1", { leadsMode: true }, undefined, undefined, fakeCtx);
  assert.equal(r1.details.leadsMode, true);
  assert.deepEqual(entries[0], { type: MODE_ENTRY, data: { leadsMode: true } });
  const swarmSection = () => {
    const ev = { systemPrompt: "Base", systemPromptOptions: { sections: {} as Record<string, string> } };
    assert.equal((beforeStart as unknown as (e: unknown) => unknown)(ev), undefined, "never a forced systemPrompt");
    return ev.systemPromptOptions.sections.swarm ?? "";
  };
  assert.match(swarmSection(), /Leads ON \(4 layers\)/);

  const r2 = await toolExec("t2", { leadsMode: false }, undefined, undefined, fakeCtx);
  assert.equal(r2.details.leadsMode, false);
  assert.match(swarmSection(), /Simple \(3 layers/);
});

test("handleMouse supports vertical/horizontal divider drag and word-boundary wrapLines", async () => {
  const { wrapLines } = await import("./rail.ts");
  const wrapped = wrapLines(["Session mode: Leads ON (Me -> Manager -> Leads -> Devs)"], 24);
  assert.ok(wrapped.every((l) => l.length <= 24), "every line fits width");
  assert.equal(wrapped.some((l) => l.endsWith("Ma")), false, "does not split Manager mid-word");

  const nodes = rowsFor(sampleRuns(), { leadsMode: true });
  const saved: RailLayoutConfig[] = [];
  const previews: RailLayoutConfig[] = [];
  const rail = new SwarmRailComponent(nodes, true, { railWidthPct: 30, treeSplitPct: 45 }, {
    onClose: () => {},
    onLayoutPreview: (next) => previews.push(next),
    onSaveLayout: (next) => saved.push(next),
  });
  const lines = rail.render(36);
  const divRow = lines.findIndex((l) => l.includes("45%"));
  assert.ok(divRow > 0);

  // Drag horizontal divider down
  const pressH = rail.handleMouse({
    type: "press", button: "left", x: 10, y: divRow, screenX: 90, screenY: divRow,
    width: 36, height: lines.length, shift: false, alt: false, ctrl: false,
  });
  assert.equal(pressH?.capture, true);
  rail.handleMouse({
    type: "drag", button: "left", x: 10, y: divRow + 4, screenX: 90, screenY: divRow + 4,
    width: 36, height: lines.length, shift: false, alt: false, ctrl: false,
  });
  rail.handleMouse({
    type: "release", button: "left", x: 10, y: divRow + 4, screenX: 90, screenY: divRow + 4,
    width: 36, height: lines.length, shift: false, alt: false, ctrl: false,
  });
  assert.ok(rail.getLayout().treeSplitPct > 45, "horizontal drag increased treeSplitPct");
  assert.equal(saved.length, 1, "release saved layout");
  assert.ok(previews.length >= 1, "drag emitted live preview");
});

// The rail must find pi-subagents' run dir the same way pi-subagents names it, or the transcript pane is empty.
import { asyncRunsRoot } from "./model.ts";
import { join as joinPath, resolve as resolvePath } from "node:path";
import { test as railTest } from "node:test";
import assertRail from "node:assert/strict";

railTest("asyncRunsRoot: uid scope wherever getuid exists (Linux, macOS)", () => {
  assertRail.equal(asyncRunsRoot({ env: { USER: "y0c0ms" }, getuid: () => 1000, base: "/t" }), joinPath("/t", "pi-subagents-uid-1000", "async-subagent-runs"));
});
railTest("asyncRunsRoot: user scope when there is no getuid (Windows)", () => {
  assertRail.equal(asyncRunsRoot({ env: { USERNAME: "Manuel Santos" }, getuid: undefined, base: "/t" }), joinPath("/t", "pi-subagents-user-Manuel-Santos", "async-subagent-runs"));
});
railTest("asyncRunsRoot: PI_SUBAGENTS_TEMP_ROOT wins", () => {
  assertRail.equal(asyncRunsRoot({ env: { PI_SUBAGENTS_TEMP_ROOT: "/x/root" }, getuid: () => 1000, base: "/t" }), resolvePath("/x/root", "async-subagent-runs")); // resolved: on Windows "/x/root" gains the drive letter
});
