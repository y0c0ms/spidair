// Tests for the TODO(port) categories (analyze/classify.mjs): one snippet per category, the priority order, the reason
// fallbacks, the marker format, and the loud failure of an uncategorized placeholder (port-emit.mjs).
import { test } from "node:test";
import assert from "node:assert/strict";
import { loadTypeScript } from "../load-ts.mjs";
import { analyzeSource } from "../port-analyze.mjs";
import { emitLib } from "../port-emit.mjs";
import {
  categorize, featuresOf, isCategorizedTodo, PRIORITY, todoMarker, DOC,
} from "../analyze/classify.mjs";

const ts = loadTypeScript();

/** The category of statement `index` of `src` (the import lines of `src` are visible to the classifier). */
function categoryOf(src, index = 0, reason = "") {
  const sf = ts.createSourceFile("index.ts", src, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
  return categorize(ts, sf, sf.statements[index], reason);
}

/** The features of statement `index` of `src`. */
function featuresIn(src, index = 0, reason = "") {
  const sf = ts.createSourceFile("index.ts", src, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
  return [...featuresOf(ts, sf, sf.statements[index], reason)].sort();
}

test("the category list is the fixed 16 slugs, in the documented priority order", () => {
  assert.deepEqual(PRIORITY, [
    "dynamic-import", "child-process", "node-fs-path-os", "timers", "pi-events-bus", "ui-components", "ctx-api",
    "pi-api", "json-config", "regex-string", "npm-packages", "untyped-any", "async-promise", "closure-state",
    "control-flow", "other",
  ]);
  assert.equal(PRIORITY.length, 16);
});

// One snippet per category. Each must come out as that category (the first statement of the snippet).
const SNIPPETS = [
  ["dynamic-import", `const m = await import("./x.js");`],
  ["child-process", `spawn("ls", ["-l"]);`],
  ["node-fs-path-os", `const home = homedir();`],
  ["timers", `setTimeout(() => {}, 10);`],
  ["pi-events-bus", `pi.events.emit("channel", { n: 1 });`],
  ["ui-components", `ctx.ui.custom((tui) => tui.render());`],
  ["ctx-api", `const sm = ctx.sessionManager.getBranch();`],
  ["pi-api", `pi.registerTool({ name: "x", execute: () => 1 });`],
  ["json-config", `const v = JSON.parse(text);`],
  ["regex-string", `const r = /^a+$/;`],
  ["npm-packages", `import { Type } from "typebox";`],
  ["untyped-any", `const x: any = 1;`],
  ["async-promise", `const r = await fetchIt();`],
  ["closure-state", `counter++;`],
  ["control-flow", `for (const x of xs) { y(x); }`],
  ["other", `const k = 1 + 2;`],
];

for (const [category, src] of SNIPPETS) {
  test(`a statement of category ${category} is classified as ${category}`, () => {
    assert.equal(categoryOf(src), category);
  });
}

test("imports carry the category of their module: node built-ins, bare packages, and no category for relative paths", () => {
  assert.equal(categoryOf(`import { spawn } from "node:child_process";`), "child-process");
  assert.equal(categoryOf(`import { readFileSync } from "node:fs";`), "node-fs-path-os");
  assert.equal(categoryOf(`import { join } from "node:path";`), "node-fs-path-os");
  assert.equal(categoryOf(`import { setTimeout as sleep } from "node:timers/promises";`), "timers");
  assert.equal(categoryOf(`import { loadConfig } from "../_shared/config.ts";`), "other");
  assert.equal(categoryOf(`import { randomUUID } from "node:crypto";`), "other");
});

test("a binding of an imported node module is a feature wherever it is used", () => {
  const src = `import { join } from "node:path";\nconst p = join("a", "b");`;
  assert.equal(categoryOf(src, 1), "node-fs-path-os");
  // a local named path is not a node module: a string method on it is regex-string
  assert.equal(categoryOf(`const path = "/a";\nconst t = path.startsWith("/");`, 1), "regex-string");
});

test("a property named exec is not a child process call", () => {
  // re.exec is not in the string-method list either: no feature, so other
  assert.equal(categoryOf(`const m = re.exec(s);`), "other");
  assert.equal(categoryOf(`exec("ls");`), "child-process");
});

test("AbortSignal.any is a call, not an any type", () => {
  assert.equal(featuresIn(`const s = AbortSignal.any([a, b]);`).includes("untyped-any"), false);
  assert.equal(categoryOf(`const s: AbortSignal = AbortSignal.any([a, b]);`), "other");
});

test("an `as any` cast and a `Promise<any>` return type are untyped-any (above async-promise)", () => {
  assert.equal(categoryOf(`const y = (z as any).field;`), "untyped-any");
  assert.equal(categoryOf(`async function f(): Promise<any> { return 1; }`), "untyped-any");
  assert.equal(categoryOf(`function g(): Promise<any> { return h(); }`), "untyped-any");
  assert.equal(categoryOf(`async function k() { return 1; }`), "async-promise");
});

test("a mutating call on a captured name is closure-state; on a local it is not", () => {
  assert.equal(categoryOf(`items.push(1);`), "closure-state");
  assert.equal(categoryOf(`const local = []; local.push(1);`), "other");
});

test("a let statement is closure-state", () => {
  assert.equal(categoryOf(`let n = 0;`), "closure-state");
});

// Priority: when two features match, the one earlier in PRIORITY wins.
const PRIORITY_CASES = [
  ["await import() is dynamic-import, not async-promise", `await import("./x.js");`, "dynamic-import"],
  ["a timer around a ui call is timers, not ui-components", `setTimeout(() => ctx.ui.custom(x), 1);`, "timers"],
  ["pi.events beats ctx-api", `pi.events.emit("a", ctx.isIdle());`, "pi-events-bus"],
  ["ctx-api beats pi-api", `ctx.isIdle() && pi.getAllTools();`, "ctx-api"],
  ["json-config beats regex-string", `const v = JSON.parse(s.trim());`, "json-config"],
  ["regex-string beats untyped-any", `const r = s.replace(/x/g, "y") as any;`, "regex-string"],
  ["async-promise beats control-flow", `for (const x of xs) { await f(x); }`, "async-promise"],
  ["closure-state beats control-flow", `for (const x of xs) { counter++; }`, "closure-state"],
  ["child-process beats node-fs-path-os", `execFile(readFileSync(p));`, "child-process"],
];
for (const [name, src, want] of PRIORITY_CASES) {
  test(`priority: ${name}`, () => {
    assert.equal(categoryOf(src), want);
  });
}

test("a dropped statement with no feature takes the category of the exit that dropped it", () => {
  const sf = ts.createSourceFile("index.ts", `return undefined;`, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
  const stmt = sf.statements[0];
  const reason = "after an untranslated return, throw or await";
  assert.equal(categorize(ts, sf, stmt, reason, { cause: "timers" }), "timers");
  assert.equal(categorize(ts, sf, stmt, reason), "other");
  assert.equal(categorize(ts, sf, stmt, "after return, break or continue (dead code)"), "control-flow");
});

test("the analyzer's reason text adds the features of the chains it names", () => {
  assert.equal(categoryOf(`const a = 1;`, 0, "host API read: ctx.model.id"), "ctx-api");
  assert.equal(categoryOf(`const a = 1;`, 0, "host API read: pi.getAllTools"), "pi-api");
  assert.equal(categoryOf(`const a = 1;`, 0, "dialog: ctx.ui.select waits for a user answer"), "ctx-api");
  assert.equal(categoryOf(`const a = 1;`, 0, "reads untranslated state or binding: cfg"), "closure-state");
  // a mapped effect name carries no feature: the reason alone does not decide
  assert.equal(categoryOf(`const a = 1;`, 0, "effect arguments not translatable (ctx.ui.notify)"), "other");
});

test("a call of an untranslated helper carries the features of the helper's declaration", () => {
  const src = `function helper() { setTimeout(() => {}, 5); }\nhelper();`;
  const sf = ts.createSourceFile("index.ts", src, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
  const decl = sf.statements[0];
  const resolve = (name) => (name === "helper" ? decl : undefined);
  assert.equal(categorize(ts, sf, sf.statements[1], "", { resolve }), "timers");
  assert.equal(categorize(ts, sf, sf.statements[1], ""), "other");
});

test("the marker form: one category, the trimmed source line, and the docs anchor of the same category", () => {
  const line = todoMarker("timers", "setTimeout(() => {}, 10);");
  assert.equal(line, `// TODO(port:timers): setTimeout(() => {}, 10);  -> ${DOC}#timers`);
  assert.equal(DOC, "docs/engine/EXT-PORTING.md");
  assert.equal(isCategorizedTodo(line), true);
  assert.equal(isCategorizedTodo(`        ${line}`), true);
});

test("lines without a category, or with a mismatched anchor, are not categorized placeholders", () => {
  assert.equal(isCategorizedTodo("// TODO(port): x  [reason]"), false);
  assert.equal(isCategorizedTodo("// TODO(port:bogus): x  -> docs/engine/EXT-PORTING.md#bogus"), false);
  assert.equal(isCategorizedTodo("// TODO(port:timers): x  -> docs/engine/EXT-PORTING.md#other"), false);
  assert.equal(isCategorizedTodo("// TODO(port:timers): x"), false);
});

test("every statement of a multi-line placeholder carries the same category marker", () => {
  const events = new Map([["input", "Input"]]);
  const text = `export default function (pi) {
  pi.on("input", (event) => {
    setTimeout(
      () => {},
    );
  });
}`;
  const a = analyzeSource(text, { ext: "t", events });
  const lines = emitLib({ ext: "t", analysis: a, variantOf: (w) => events.get(w) })
    .split("\n").map((l) => l.trim()).filter((l) => l.startsWith("// TODO(port"));
  assert.deepEqual(lines, ["setTimeout(", "() => {},", ");"].map((l) => todoMarker("timers", l)));
});

test("an uncategorized placeholder fails the emitter loudly", () => {
  const analysis = {
    handlers: [], commands: [], helpers: [], fields: [], moduleTodo: [],
    loadLines: ["// TODO(port): raw line without a category"],
  };
  assert.throws(
    () => emitLib({ ext: "fake", analysis, variantOf: () => "X" }),
    /fake: TODO\(port\) placeholder without a category: \/\/ TODO\(port\): raw line/,
  );
});

test("a categorized placeholder passes the emitter check", () => {
  const analysis = {
    handlers: [], commands: [], helpers: [], fields: [], moduleTodo: [],
    loadLines: [todoMarker("other", "raw line")],
  };
  assert.match(emitLib({ ext: "fake", analysis, variantOf: () => "X" }), /TODO\(port:other\): raw line/);
});

test("the analysis counts every category (zero entries included), and the lines add up to the placeholders", () => {
  const events = new Map([["input", "Input"]]);
  const text = `export default function (pi) {
  pi.on("input", (event) => {
    if (event.text.length > 0) return undefined;
    setTimeout(() => {}, 5);
    return undefined;
  });
}`;
  const a = analyzeSource(text, { ext: "t", events });
  assert.deepEqual(Object.keys(a.counts.todoByCategory), [...PRIORITY]);
  const lines = emitLib({ ext: "t", analysis: a, variantOf: (w) => events.get(w) })
    .split("\n").filter((l) => /^\s*\/\/ TODO\(port/.test(l));
  const total = Object.values(a.counts.todoByCategory).reduce((n, v) => n + v.lines, 0);
  assert.equal(total, lines.length);
  assert.equal(a.counts.todoByCategory.timers.lines, 1);
  assert.equal(a.counts.todoByCategory["untyped-any"].lines, 0);
});
