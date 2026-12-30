// A guard that the converter cannot translate must block and be listed in safetyItems, never vanish; and translated code
// must do what the TypeScript does. Each source here is ported from a temp folder.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { port, readEventNames } from "../port.mjs";

/** Ports `files` ({name: text}, or the text of index.ts) as extension `x` in `folder`; returns {report, lib, src: {file: text}}. */
function portSource(files, folder = "extensions") {
  const root = mkdtempSync(join(tmpdir(), "port-guards-"));
  try {
    const ext = join(root, folder, "x");
    if (folder === "extensions") mkdirSync(join(root, folder, "_shared"), { recursive: true });
    for (const [name, text] of Object.entries(typeof files === "string" ? { "index.ts": files } : files)) {
      mkdirSync(dirname(join(ext, name)), { recursive: true });
      writeFileSync(join(ext, name), text);
    }
    const out = join(root, "out");
    const report = port({ extDir: ext, outDir: out, scenariosDir: join(root, "none") });
    const src = Object.fromEntries(readdirSync(join(out, "src")).map((f) => [f, readFileSync(join(out, "src", f), "utf8")]));
    return { report, lib: src["lib.rs"], src };
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

/** An extension whose factory body is `body`. */
const factory = (body, before = "") => `${before}\nexport default function (pi: any) {\n${body}\n}\n`;
const BLOCKS = /"reason": "ext-port: untranslated guard in x"/;
/** Asserts that `source` gives one blocking handler per line of `lines`, each listed as a safety item. */
function assertBlocks(source, lines) {
  const { report, lib } = portSource(source);
  assert.deepEqual(report.safetyItems.map((s) => s.line), lines, JSON.stringify(report.safetyItems));
  assert.match(lib, BLOCKS);
  assert.ok(report.handlers >= 1, "the guard is registered");
  return { report, lib };
}

test("the event names are read from event.rs, however many there are", () => {
  const names = readEventNames();
  assert.equal(names.get("tool_call"), "ToolCall");
  assert.throws(() => readEventNames("pub enum EventName {\n    /// A.\n    A,\n    /// B.\n    B,\n}\nEventName::A => \"a\","), /B/);
  assert.throws(() => readEventNames("nothing here"), /EventName/);
});

test("an extension outside a repository is ported with its own files", () => {
  const { report, src } = portSource({
    "index.ts": 'import { twice } from "./sums";\nexport default function (pi: any) { pi.on("input", () => twice(2)); }\n',
    "sums.ts": "export function twice(n: number): number { return n * 2; }\n",
  }, "mine");
  assert.deepEqual([report.sourceFiles, report.todoLines], [["x/index.ts", "x/sums.ts"], 0]);
  assert.match(src["sums.rs"], /pub fn twice/);
});

test("a guard written as an expression blocks when it is not translated", () => {
  const check = "function check(e: any): { block: boolean; reason: string } | undefined { return e.x ? { block: true, reason: 'x' } : undefined; }";
  assertBlocks(factory('  pi.on("tool_call", (event) => check(event));', check), [3]);
  assertBlocks(factory('  pi.on("tool_call", (event) => event.toolName === "bash" ? { block: true, reason: "no" } : undefined);'), [3]);
  assertBlocks(factory('  pi.on("tool_call", (event, ctx) => ctx.ui.confirm("run it?"));'), [3]);
});

test("the value of a helper called as an expression is the answer; an effect answers nothing", () => {
  const label = "function label(s: string): string { return s; }";
  const { report, lib } = portSource(factory('  pi.on("input", (event) => label("a"));', label));
  assert.equal(report.todoLines, 0);
  assert.match(lib, /-> Value \{\n\s+serde_json::json!\(self\.label\("a"\.to_string\(\)\)\)\n\s+\}/);
  const effect = portSource(factory('  pi.on("tool_call", () => pi.sendMessage("seen"));'));
  assert.deepEqual(effect.report.safetyItems, []);
  assert.match(effect.lib, /Effect::SendMessage[^\n]+\n\s+Value::Null/);
});

test("a handler given by name is translated", () => {
  const { report, lib } = portSource(factory('  pi.on("tool_call", guard);\n  pi.on("input", note);\n  const note = (event) => { pi.sendMessage("seen"); };',
    'function guard(event) {\n  if (event.toolName === "bash") return { block: true, reason: "no" };\n}'));
  assert.equal(report.todoLines, 0, lib);
  assert.equal(report.handlers, 2);
  assert.deepEqual(report.safetyItems, []);
  assert.match(lib, /"block": true, "reason": "no"/);
});

test("a guard whose subscription is not translated blocks every call", () => {
  assertBlocks(factory('  if (process.env.OFF) return;\n  pi.on("tool_call", (event) => undefined);'), [4]);
  assertBlocks(factory('  if (process.env.ON) pi.on("tool_call", (event) => undefined);'), [3]);
  assertBlocks(factory('  pi.on("tool_call", imported);'), [3]);
  assertBlocks(factory('  pi.on("tool_call", imported, { priority: 1 });'), [3]);
  assertBlocks(factory('  pi.on("input", () => { pi.on("tool_call", late); });'), [3]);
  const other = portSource(factory('  pi.on("input", imported);'));
  assert.deepEqual(other.report.safetyItems, []);
  assert.equal(other.report.handlers, 0);
});

test("a guard subscribed in a way that is not translated still blocks, whatever the statement around it", () => {
  const handler = '(event) => { return { block: true, reason: "no" }; }';
  for (const line of [
    `if (process.env.X) pi.on("tool_call", ${handler});`,
    `process.env.X && pi.on("tool_call", ${handler});`,
    `process.env.X ? pi.on("tool_call", ${handler}) : undefined;`,
    `const off = pi.on("tool_call", ${handler});`,
    `for (const ev of ["tool_call"]) pi.on(ev, ${handler});`,
    `["tool_call"].forEach((ev) => pi.on(ev, ${handler}));`,
    `pi.on(EVENTS.call, ${handler});`,
    `pi["on"]("tool_call", ${handler});`,
    `const { on } = pi; on("tool_call", ${handler});`,
  ]) {
    const { report, lib } = portSource(factory(`  ${line}`));
    assert.ok(report.safetyItems.length >= 1, line);
    assert.match(lib, BLOCKS, line);
  }
});

test("the condition or loop around a subscription is a TODO; a function that subscribes is not", () => {
  const guard = 'pi.on("tool_call", (event) => { return { block: true, reason: "no" }; });';
  const conditional = portSource(factory(`  if (process.env.GUARD === "1") {\n    ${guard}\n  }`));
  assert.equal(conditional.report.handlers, 1);
  assert.equal(conditional.report.todoStatements, 1);
  assert.match(conditional.lib, /TODO\(port:[a-z-]+\): if \(process\.env\.GUARD === "1"\) \{/);
  const wrapped = portSource(factory("  subscribe(pi);", `function subscribe(pi: any) {\n  ${guard}\n}`));
  assert.equal(wrapped.report.handlers, 1);
  assert.doesNotMatch(wrapped.lib, /TODO\(port:[a-z-]+\): function subscribe/);
});

test("an extension whose subscriptions are not recognised is not a full port", () => {
  const { report } = assertBlocks('export default function (api: ExtensionAPI) {\n  api.on("tool_call", (event) => undefined);\n}\n', [2]);
  assert.ok(report.todoStatements > 0);
  const guard = 'pi.on("tool_call", (event) => { return { block: true, reason: "no" }; });';
  const setup = `function setup(pi: any) {\n  ${guard}\n}\n`;
  assert.equal(portSource(`${setup}export default async function (pi: any) {\n  await setup(pi);\n}\n`).report.todoStatements, 0);
  assert.equal(portSource(`${setup}export default function (pi: any) {\n  setup(pi);\n  pi.registerProvider("x");\n}\n`).report.todoStatements, 1);
  const module = portSource({
    "index.ts": 'import helper from "./m";\nexport default function (pi: any) {}\n',
    "m.ts": "export default function helper(a: string): string { return a; }\n",
  });
  assert.match(module.src["m.rs"], /TODO\(port:[a-z-]+\): export default function helper/);
  assert.doesNotMatch(module.src["m.rs"], /the entry point/);
});

test("a catch that decides something is kept, unless nothing in the try can throw", () => {
  const guarded = (body) => factory(`  pi.on("tool_call", (event) => {\n    try {\n      ${body}\n    } catch {\n      return { block: true, reason: "bad" };\n    }\n  });`);
  assertBlocks(guarded("if (event.input.a.b === 1) { return; }"), [4]);
  assertBlocks(guarded("const input = event.input; if (input.a === 1) { return; }"), [4]);
  // `for...of` over a missing value throws as well.
  assertBlocks(guarded('for (const x of event.items) { pi.sendMessage("a"); }'), [4]);
  assertBlocks(guarded('const input = event.input; for (const x of input) { pi.sendMessage("a"); }'), [4]);
  for (const safe of ['if (event.toolName === "a") { return; }', 'if (event.input?.a === "a") { return; }']) {
    const { report, lib } = portSource(guarded(safe));
    assert.deepEqual([report.todoLines, report.safetyItems], [0, []], safe);
    assert.match(lib, /catch: not reached/);
  }
});

test("the length of a payload value is its length, not a member of it", () => {
  const { report, lib } = portSource(factory('  pi.on("tool_call", (event) => {\n    if (event.input.command.length > 100) { return { block: true, reason: "too long" }; }\n    if (event.images.length) { return { block: true, reason: "images" }; }\n  });'));
  assert.equal(report.todoLines, 0);
  assert.match(lib, /js_length\(&\(event\.payload\["input"\]\)\["command"\]\)\.as_f64\(\)\.is_some_and\(\|jsn\| jsn > 100\.0\)/);
  assert.match(lib, /truthy\(&js_length\(&event\.payload\["images"\]\)\)/);
  assert.match(lib, /^fn js_length\(value: &Value\) -> Value \{$/m);
  assert.match(lib, /encode_utf16\(\)\.count\(\)/);
  assert.doesNotMatch(portSource(factory('  pi.on("input", () => undefined);')).lib, /js_length/);
});

test("switch: the default arm is the last one, and a void helper needs none", () => {
  const { lib } = portSource(factory('  let n = 0;\n  let mode = "a";\n  function pick(s: string): void {\n    switch (s) { case "z": n = 9; break; }\n  }\n  pi.on("input", () => {\n    switch (mode) { default: n = 1; break; case "b": n = 2; break; }\n    pick(mode);\n  });'));
  const arms = lib.slice(lib.indexOf("match &*self.mode"));
  assert.ok(arms.indexOf('"b" =>') < arms.indexOf("_ =>"), arms.slice(0, 300));
  assert.match(lib.slice(lib.indexOf("fn pick")), /"z" => \{[^_]+_ => \{\}/);
});

test("the context parameter may have any name", () => {
  const { report, lib } = portSource(factory('  pi.on("input", (event, context) => { context.ui.notify("x"); });\n  pi.on("agent_end", (e, c) => { c.abort(); });'));
  assert.deepEqual(report.unsupportedDetails, {});
  assert.match(lib, /Effect::Notify/);
  assert.match(lib, /Effect::Abort/);
});

test("a number or boolean constant in a template is its text", () => {
  const { lib } = portSource(factory('  let count = 0;\n  pi.on("input", (e, ctx) => { count += 1; ctx.ui.notify(`seen ${count} of ${MAX} ${true}`); });', "const MAX = 3;"));
  assert.match(lib, /format!\("seen \{\} of 3 true", self\.count\)/);
});

test("state that untranslated code may change is not read as unchanged", () => {
  const guard = (cond) => `pi.on("tool_call", () => { if (${cond}) return { block: true, reason: "full" }; });`;
  assertBlocks(factory(`  let count = 0;\n  pi.on("input", (e) => { [count] = compute(e); });\n  ${guard("count > 3")}`), [5]);
  assertBlocks(factory(`  let count = 0;\n  pi.on("input", (e) => { ({ count } = compute(e)); });\n  ${guard("count > 3")}`), [5]);
  assertBlocks(factory(`  const xs: string[] = [];\n  pi.on("input", (e) => { fill(xs, e); });\n  ${guard("xs.length > 3")}`), [5]);
  // A number is passed by value: the callee cannot change it.
  const byValue = portSource(factory(`  let count = 0;\n  pi.on("input", (e) => { count += 1; show(count); });\n  ${guard("count > 3")}`));
  assert.deepEqual(byValue.report.safetyItems, []);
  // As many steps as the chain is long: field f0 is written by a guard that reads f1, and so on.
  const n = 30;
  const chain = Array.from({ length: n }, (_, i) => `  let f${i} = 0;\n  pi.on("input", () => { f${i} = ${i === n - 1 ? "compute()" : `f${i + 1}`}; });`).join("\n");
  assert.equal(portSource(factory(`${chain}\n  ${guard("f0 > 3")}`)).report.safetyItems.length, 1);
});

test("a module constant that is changed is not written with its first value", () => {
  const { report, lib } = portSource(factory('  pi.on("input", () => { log.push("x"); state.on = true; pi.appendEntry("log", log); pi.appendEntry("st", state); pi.appendEntry("names", NAMES); });',
    'const log = [];\nconst state = { on: false };\nconst NAMES = ["a"];'));
  assert.doesNotMatch(lib, /json!\(\[\]\)|"on": false/);
  assert.match(lib, /entry_type: "names"\.to_string\(\), data: serde_json::json!\(\["a"\]\)/);
  assert.equal(report.todoStatements, 6, "two declarations, two writes, two entries");
  // Reading a constant list in untranslated code changes nothing.
  const read = portSource(factory('  pi.on("input", (e) => { compute(NAMES.includes(e.x)); pi.appendEntry("names", NAMES); });', 'const NAMES = ["a"];'));
  assert.match(read.lib, /data: serde_json::json!\(\["a"\]\)/);
});

test("no two source files are written to one file", () => {
  const { lib, src } = portSource({
    "index.ts": 'import "./lib";\nimport "./main";\nimport "./a-b";\nimport "./a_b";\nimport "./a_b_2";\nexport default function (pi: any) { pi.on("input", () => undefined); }\n',
    "lib.ts": "export const A = 1;\n",
    "main.ts": "export const B = 1;\n",
    "a-b.ts": "export const C = 1;\n",
    "a_b.ts": "export const D = 1;\n",
    "a_b_2.ts": "export const E = 1;\n",
  });
  assert.match(lib, /PortedExt/);
  assert.equal(Object.keys(src).length, 6, Object.keys(src).join(" "));
  const mods = [...lib.matchAll(/^pub mod (\w+);$/gm)].map((m) => m[1]);
  assert.equal(new Set(mods).size, 5, mods.join(" "));
  assert.ok(!("main.rs" in src), "src/main.rs would make a program of the crate");
});
