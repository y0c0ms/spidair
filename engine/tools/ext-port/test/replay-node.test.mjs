import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, readFileSync, readdirSync, symlinkSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { execFileSync } from "node:child_process";
import { replayNode, CLOCK_BASE_MS, CLOCK_STEP_MS } from "../replay-node.mjs";
import { loadTypeScript, transpileTs } from "../load-ts.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const fake = join(here, "fixtures", "fake-ext");
const events = readFileSync(join(here, "fixtures", "events.jsonl"), "utf8");
const expected = JSON.parse(readFileSync(join(here, "fixtures", "expected.json"), "utf8"));

// Each temp extension lives in its own root so the mirrored extensions root is not the OS tmp dir.
function tempExt(source, eventsText) {
  const root = mkdtempSync(join(tmpdir(), "replay-test-"));
  const dir = join(root, "ext");
  mkdirSync(dir);
  writeFileSync(join(dir, "index.ts"), source);
  return { dir, eventsText, cleanup: () => rmSync(root, { recursive: true, force: true }) };
}

test("loads typescript from one of the documented locations", () => {
  const ts = loadTypeScript();
  assert.equal(typeof ts.transpileModule, "function");
  assert.match(transpileTs("const x: number = 1;"), /const x = 1;/);
});

test("fake-ext replay matches expected.json exactly", async () => {
  const actual = await replayNode(fake, events);
  assert.deepEqual(actual, expected);
});

test("handler errors are recorded as error effects and replay continues", async () => {
  const t = tempExt(
    `export default function (pi: any) {
  pi.on("input", () => { throw new Error("boom"); });
  pi.on("input", () => ({ ok: true }));
}`,
    '{"event":"input","payload":{}}\n{"event":"other","payload":{}}\n',
  );
  try {
    const actual = await replayNode(t.dir, t.eventsText);
    assert.deepEqual(actual, [
      { event: "input", returns: [{ ok: true }], effects: [{ kind: "error", detail: "boom" }] },
      { event: "other", returns: [], effects: [] },
    ]);
  } finally {
    t.cleanup();
  }
});

test("returns keeps only the first non-null answer, and later handlers still run", async () => {
  const t = tempExt(
    `export default function (pi: any) {
  pi.on("tool_call", () => undefined);
  pi.on("tool_call", () => ({ block: true, reason: "first" }));
  pi.on("tool_call", (_p: any, ctx: any) => { ctx.ui.notify("later"); return { block: false, reason: "second" }; });
}`,
    '{"event":"tool_call","payload":{}}\n',
  );
  try {
    const [line] = await replayNode(t.dir, t.eventsText);
    assert.deepEqual(line.returns, [{ block: true, reason: "first" }]);
    assert.deepEqual(line.effects, [{ kind: "notify", level: "info", message: "later" }]);
  } finally {
    t.cleanup();
  }
});

test("ui calls, ctx members, and send_message triggerTurn", async () => {
  const t = tempExt(
    `export default function (pi: any) {
  pi.on("x", async (_p: any, ctx: any) => {
    ctx.ui.notify("hi");
    ctx.ui.select("pick", []);
    pi.sendMessage("go", { triggerTurn: true });
    pi.appendEntry("note", { a: 1 });
    return ctx.cwd;
  });
}`,
    '{"event":"x","payload":{},"ctx":{"cwd":"/w"}}\n',
  );
  try {
    const [line] = await replayNode(t.dir, t.eventsText);
    assert.deepEqual(line.returns, ["/w"]);
    assert.deepEqual(line.effects, [
      { kind: "notify", level: "info", message: "hi" },
      { kind: "unsupported", detail: "ctx.ui.select" },
      { kind: "send_message", text: "go", trigger_turn: true },
      { kind: "append_entry", entry_type: "note", data: { a: 1 } },
    ]);
  } finally {
    t.cleanup();
  }
});

test("CLI writes --out and rejects bad arguments", () => {
  const out = join(mkdtempSync(join(tmpdir(), "replay-cli-")), "expected.json");
  const script = join(here, "..", "replay-node.mjs");
  execFileSync(process.execPath, [script, fake, join(here, "fixtures", "events.jsonl"), "--out", out]);
  assert.deepEqual(JSON.parse(readFileSync(out, "utf8")), expected);
  assert.throws(() => execFileSync(process.execPath, [script], { stdio: "pipe" }), /usage/);
});

test("sibling imports resolve through the mirrored root; pi.events.on is unsupported, emit and abort are recorded", async () => {
  const root = mkdtempSync(join(tmpdir(), "replay-root-"));
  try {
    mkdirSync(join(root, "_shared"));
    mkdirSync(join(root, "ext"));
    writeFileSync(join(root, "_shared", "config.ts"), "export const v: number = 7;");
    writeFileSync(
      join(root, "ext", "index.ts"),
      `import { v } from "../_shared/config.ts";
export default function (pi: any) {
  pi.events?.on?.("spidair:jobs", () => 1);
  pi.on("input", (_p: any, ctx: any) => { pi.events.emit("x", {}); ctx.abort(); return { v }; });
}`,
    );
    const [line] = await replayNode(join(root, "ext"), '{"event":"input","payload":{}}\n');
    assert.deepEqual(line.returns, [{ v: 7 }]);
    assert.deepEqual(line.effects, [
      { kind: "unsupported", detail: "pi.events.on" },
      { kind: "events_emit", channel: "x", data: {} },
      { kind: "abort" },
    ]);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("ui.setStatus, ui.setWidget (array and factory), and unknown ui members", async () => {
  const t = tempExt(
    `export default function (pi: any) {
  pi.on("x", (_p: any, ctx: any) => {
    const r1 = ctx.ui.setStatus("k", "busy");
    const r2 = ctx.ui.setStatus("k");
    ctx.ui.setWidget("w", ["a", "b"]);
    ctx.ui.setWidget("f", () => ["never"]);
    ctx.ui.setWidget("n");
    ctx.ui.confirm("sure?");
    return [r1, r2];
  });
}`,
    '{"event":"x","payload":{}}\n',
  );
  try {
    const [line] = await replayNode(t.dir, t.eventsText);
    assert.deepEqual(line.returns, [[null, null]]);
    assert.deepEqual(line.effects, [
      { kind: "set_status", key: "k", text: "busy" },
      { kind: "set_status", key: "k", text: null },
      { kind: "set_widget", key: "w", lines: ["a", "b"] },
      { kind: "unsupported", detail: "ctx.ui.setWidget:factory" },
      { kind: "set_widget", key: "n", lines: null },
      { kind: "unsupported", detail: "ctx.ui.confirm" },
    ]);
  } finally {
    t.cleanup();
  }
});

test("registerTool, registerCommand, sendUserMessage (string and object), and events.emit", async () => {
  const t = tempExt(
    `export default function (pi: any) {
  pi.registerTool({ name: "t1" });
  pi.registerTool(undefined);
  pi.registerCommand("cmd", { description: "d" });
  pi.on("x", () => {
    pi.sendUserMessage("plain");
    pi.sendUserMessage([{ type: "text", text: "rich" }], { deliverAs: "steer" });
    pi.events.emit("chan", undefined);
    pi.events.emit("chan2", { n: 2 });
  });
}`,
    '{"event":"x","payload":{}}\n',
  );
  try {
    const [line] = await replayNode(t.dir, t.eventsText);
    assert.deepEqual(line.effects, [
      { kind: "register_tool", name: "t1" },
      { kind: "register_tool", name: null },
      { kind: "register_command", name: "cmd" },
      { kind: "send_user_message", text: "plain", deliver_as: null },
      { kind: "send_user_message", text: "rich", deliver_as: "steer" },
      { kind: "events_emit", channel: "chan", data: null },
      { kind: "events_emit", channel: "chan2", data: { n: 2 } },
    ]);
  } finally {
    t.cleanup();
  }
});

test("unknown ctx calls are recorded as unsupported and return undefined; ctx data members stay values", async () => {
  const t = tempExt(
    `export default function (pi: any) {
  pi.on("x", (_p: any, ctx: any) => {
    const idle = ctx.isIdle();
    const branch = ctx.sessionManager.getBranch();
    return { idle, branch, model: ctx.model };
  });
  pi.on("x", () => { pi.fire("y", {}); pi.unknownThing(1); });
}`,
    '{"event":"x","payload":{},"ctx":{"model":"m-1"}}\n',
  );
  try {
    const [line] = await replayNode(t.dir, t.eventsText);
    assert.deepEqual(line.returns, [{ model: "m-1" }]);
    assert.deepEqual(line.effects, [
      { kind: "unsupported", detail: "ctx.isIdle" },
      { kind: "unsupported", detail: "ctx.sessionManager.getBranch" },
      { kind: "unsupported", detail: "pi.fire" },
      { kind: "unsupported", detail: "pi.unknownThing" },
    ]);
  } finally {
    t.cleanup();
  }
});

test("ctx.hasUI is always a boolean: the line's value when boolean, else true", async () => {
  const t = tempExt(
    `export default function (pi: any) {
  pi.on("x", (_p: any, ctx: any) => ({ hasUI: ctx.hasUI, type: typeof ctx.hasUI }));
}`,
    '{"event":"x","payload":{}}\n{"event":"x","payload":{},"ctx":{"hasUI":false}}\n{"event":"x","payload":{},"ctx":{"hasUI":true}}\n{"event":"x","payload":{},"ctx":{"hasUI":"yes"}}\n',
  );
  try {
    const lines = await replayNode(t.dir, t.eventsText);
    assert.deepEqual(
      lines.map((l) => l.returns[0]),
      [
        { hasUI: true, type: "boolean" },
        { hasUI: false, type: "boolean" },
        { hasUI: true, type: "boolean" },
        { hasUI: true, type: "boolean" },
      ],
    );
    assert.ok(lines.every((l) => l.effects.length === 0));
  } finally {
    t.cleanup();
  }
});

test("a command line calls the registered handler with args and ctx, and records its effects in order", async () => {
  const t = tempExt(
    `export default function (pi: any) {
  pi.registerCommand("afk", {
    description: "d",
    handler: async (args: string, ctx: any) => {
      ctx.ui.notify("got " + args);
      pi.sendMessage("rules", { triggerTurn: false });
      return { done: ctx.cwd };
    },
  });
  pi.registerCommand("fn", (args: string) => { pi.appendEntry("fn", { args }); });
}`,
    '{"command":"afk","args":"lunch","ctx":{"cwd":"/w"}}\n{"command":"fn","args":"x"}\n',
  );
  try {
    const actual = await replayNode(t.dir, t.eventsText);
    assert.equal(actual.length, 2);
    assert.deepEqual(actual[0], {
      command: "afk",
      returns: [{ done: "/w" }],
      effects: [
        { kind: "register_command", name: "afk" },
        { kind: "register_command", name: "fn" },
        { kind: "notify", level: "info", message: "got lunch" },
        { kind: "send_message", text: "rules", trigger_turn: false },
      ],
    });
    assert.deepEqual(actual[1], {
      command: "fn",
      returns: [],
      effects: [{ kind: "append_entry", entry_type: "fn", data: { args: "x" } }],
    });
  } finally {
    t.cleanup();
  }
});

test("a command line for an unknown name records an error entry and replay continues", async () => {
  const t = tempExt(
    `export default function (pi: any) {
  pi.registerCommand("known", () => undefined);
  pi.on("x", () => ({ ok: 1 }));
}`,
    '{"command":"nope","args":""}\n{"event":"x","payload":{}}\n',
  );
  try {
    const actual = await replayNode(t.dir, t.eventsText);
    assert.deepEqual(actual, [
      {
        command: "nope",
        returns: [],
        effects: [
          { kind: "register_command", name: "known" },
          { kind: "error", detail: "unknown command nope" },
        ],
      },
      { event: "x", returns: [{ ok: 1 }], effects: [] },
    ]);
  } finally {
    t.cleanup();
  }
});

test("sendMessage records the content of a message object, the string itself, or JSON otherwise", async () => {
  const t = tempExt(
    `export default function (pi: any) {
  pi.on("x", () => {
    pi.sendMessage({ customType: "afk", content: "rules text", display: true, details: { a: 1 } }, { triggerTurn: true });
    pi.sendMessage({ customType: "afk", content: [{ type: "text", text: "p" }], display: false });
    pi.sendMessage({ customType: "afk", content: { k: 2 } });
    pi.sendMessage({ customType: "afk", display: true });
    pi.sendMessage("plain", { triggerTurn: false });
    pi.sendMessage(42);
  });
}`,
    '{"event":"x","payload":{}}\n',
  );
  try {
    const [line] = await replayNode(t.dir, t.eventsText);
    assert.deepEqual(line.effects, [
      { kind: "send_message", text: "rules text", trigger_turn: true },
      { kind: "send_message", text: '[{"type":"text","text":"p"}]', trigger_turn: false },
      { kind: "send_message", text: '{"k":2}', trigger_turn: false },
      { kind: "send_message", text: '{"customType":"afk","display":true}', trigger_turn: false },
      { kind: "send_message", text: "plain", trigger_turn: false },
      { kind: "send_message", text: "42", trigger_turn: false },
    ]);
  } finally {
    t.cleanup();
  }
});

test("sendUserMessage joins the text parts of an array with newlines; other shapes give JSON", async () => {
  const t = tempExt(
    `export default function (pi: any) {
  pi.on("x", () => {
    pi.sendUserMessage([{ type: "text", text: "one" }, { type: "image", data: "b64" }, { type: "text", text: "two" }]);
    pi.sendUserMessage([]);
    pi.sendUserMessage({ parts: 1 });
  });
}`,
    '{"event":"x","payload":{}}\n',
  );
  try {
    const [line] = await replayNode(t.dir, t.eventsText);
    assert.deepEqual(line.effects, [
      { kind: "send_user_message", text: "one\ntwo", deliver_as: null },
      { kind: "send_user_message", text: "", deliver_as: null },
      { kind: "send_user_message", text: '{"parts":1}', deliver_as: null },
    ]);
  } finally {
    t.cleanup();
  }
});

test("the clock: two runs over the same events give identical output", async () => {
  const t = tempExt(
    `export default function (pi: any) {
  pi.on("tick", () => ({ now: Date.now() }));
  pi.on("tick", (_p: any, ctx: any) => { ctx.ui.notify(String(Date.now())); });
}`,
    '{"event":"tick"}\n{"event":"tick"}\n{"event":"tick"}\n',
  );
  try {
    const first = await replayNode(t.dir, t.eventsText);
    const second = await replayNode(t.dir, t.eventsText);
    assert.deepEqual(second, first);
  } finally {
    t.cleanup();
  }
});

test("the clock: a handler reading Date.now sees CLOCK_BASE_MS + i * CLOCK_STEP_MS on line i", async () => {
  assert.equal(CLOCK_BASE_MS, 1700000000000);
  assert.equal(CLOCK_STEP_MS, 1000);
  const t = tempExt(
    `export default function (pi: any) {
  pi.on("tick", (_p: any, ctx: any) => { ctx.ui.notify(String(Date.now())); return Date.now(); });
  pi.on("tick", (_p: any, ctx: any) => { ctx.ui.notify(String(Date.now())); });
}`,
    '{"event":"tick"}\n{"event":"tick"}\n{"command":"nope","args":""}\n{"event":"tick"}\n',
  );
  try {
    const out = await replayNode(t.dir, t.eventsText);
    const at = (i) => CLOCK_BASE_MS + i * CLOCK_STEP_MS;
    assert.deepEqual(out[0].returns, [at(0)]);
    assert.deepEqual(out[0].effects.map((e) => e.message), [String(at(0)), String(at(0))]);
    assert.deepEqual(out[1].effects.map((e) => e.message), [String(at(1)), String(at(1))]);
    assert.deepEqual(out[3].returns, [at(3)]);
  } finally {
    t.cleanup();
  }
});

test("the clock: Date.now is the original after replayNode returns, and after a thrown error", async () => {
  const original = Date.now;
  const t = tempExt(
    `export default function (pi: any) { pi.on("tick", () => ({ now: Date.now() })); }`,
    '{"event":"tick"}\n',
  );
  try {
    await replayNode(t.dir, t.eventsText);
    assert.equal(Date.now, original);
    await assert.rejects(replayNode(t.dir, "{not json\n"), /invalid JSON/);
    assert.equal(Date.now, original);
    await assert.rejects(replayNode(join(t.dir, "missing"), t.eventsText), /no index\.ts/);
    assert.equal(Date.now, original);
  } finally {
    t.cleanup();
  }
});

test("an extension may import when a handler runs, load asynchronously, and lie beside a dangling link", async () => {
  const t = tempExt(
    `export default async function (pi: any) {
  await Promise.resolve();
  pi.on("x", async () => (await import("./later.ts")).v);
}`,
    '{"event":"x","payload":{}}\n',
  );
  try {
    writeFileSync(join(t.dir, "later.ts"), "export const v: number = 7;");
    symlinkSync(join(t.dir, "gone"), join(t.dir, "dangling"));
    const [line] = await replayNode(t.dir, t.eventsText);
    assert.deepEqual(line, { event: "x", returns: [7], effects: [] });
  } finally {
    t.cleanup();
  }
});

test("the CLI ends when the extension left a timer running, with all of its output written", () => {
  const t = tempExt(
    `export default function (pi: any) {
  setInterval(() => {}, 1000);
  pi.on("x", () => "y".repeat(300000));
}`,
    "",
  );
  try {
    const events = join(t.dir, "events.jsonl");
    writeFileSync(events, '{"event":"x","payload":{}}\n');
    const out = execFileSync(process.execPath, [join(here, "..", "replay-node.mjs"), t.dir, events], { timeout: 20_000, maxBuffer: 1 << 24 });
    assert.equal(JSON.parse(out)[0].returns[0].length, 300000);
  } finally {
    t.cleanup();
  }
});

test("a replay leaves no copy of the repository behind", async () => {
  // A temp folder of its own: the shared one also holds the copies of replays that run at the same time (two gates).
  const own = mkdtempSync(join(tmpdir(), "replay-own-"));
  const shared = process.env.TMPDIR;
  process.env.TMPDIR = own;
  try {
    await replayNode(fake, events);
    assert.deepEqual(readdirSync(own), []);
  } finally {
    if (shared === undefined) delete process.env.TMPDIR;
    else process.env.TMPDIR = shared;
    rmSync(own, { recursive: true, force: true });
  }
});
