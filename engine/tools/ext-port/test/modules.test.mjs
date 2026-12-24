// Tests for the module follower (modules.mjs), the module emitter (port-emit-modules.mjs) and the port of a fixture
// with modules (port.mjs). The fixture is test/fixtures/modules/extensions: its repo root is test/fixtures/modules
// (it has extensions/_shared). Generated output goes under ~/works/ext-port/v3/t3-modules (never /tmp).
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { analysisOrder, moduleNameOf, resolveModules } from "../modules.mjs";
import { emitModule, todoLineCount } from "../port-emit-modules.mjs";
import { port } from "../port.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const fixtureExt = join(here, "fixtures", "modules", "extensions", "demo");

/** A scratch directory under ~/works/ext-port/v3/t3-modules; the caller removes it. */
function scratch() {
  const base = join(homedir(), "build", "ext-port", "v3", "t3-modules");
  mkdirSync(base, { recursive: true });
  return mkdtempSync(join(base, "test-"));
}

test("module names: the path under the extension folder, _shared prefixed, trailing index dropped, keywords suffixed", () => {
  assert.equal(moduleNameOf("away/logic.ts"), "logic");
  assert.equal(moduleNameOf("_shared/config.ts"), "shared_config");
  assert.equal(moduleNameOf("discover/install/fetch.ts"), "discover_install_fetch");
  assert.equal(moduleNameOf("discover/install/index.ts"), "discover_install");
  assert.equal(moduleNameOf("away/type.ts"), "type_mod");
  assert.equal(moduleNameOf("away/my-file.ts"), "my_file");
  assert.equal(moduleNameOf("_shared/sub/x.ts"), "shared_sub_x");
});

test("resolver: follows relative imports transitively and lists every skipped specifier with its reason", () => {
  const g = resolveModules(fixtureExt);
  assert.equal(g.ext, "demo");
  assert.deepEqual(g.sourceFiles, ["_shared/units.ts", "demo/index.ts", "demo/label.ts"]);
  const reason = (spec) => g.skippedImports.find((s) => s.specifier === spec)?.reason;
  assert.equal(reason("node:fs"), "node builtin");
  assert.equal(reason("@earendil-works/pi-coding-agent"), "@earendil-works package");
  assert.equal(reason("../../outside/extra/thing.ts"), "outside the extension and _shared");
  assert.equal(reason("./label.test.ts"), "test file");
  assert.ok(!g.files.some((f) => f.rel.endsWith(".test.ts")), "a test file is never followed");
  const index = g.files.find((f) => f.isEntry);
  assert.equal(index.targets.get("./label.ts"), "demo/label.ts");
  assert.equal(index.targets.get("../_shared/units.ts"), "_shared/units.ts");
  assert.equal(g.files.find((f) => f.rel === "demo/label.ts").name, "label");
  assert.equal(g.files.find((f) => f.rel === "_shared/units.ts").name, "shared_units");
});

test("analysis order: every module before the modules that import it, the entry last", () => {
  const order = analysisOrder(resolveModules(fixtureExt));
  assert.equal(order.at(-1), "demo/index.ts");
  assert.ok(order.indexOf("demo/label.ts") < order.indexOf("demo/index.ts"));
  assert.ok(order.indexOf("_shared/units.ts") < order.indexOf("demo/index.ts"));
});

test("analysis order: a cycle terminates, and the module analysed first sees the other as not followed", () => {
  const graph = {
    files: [
      { rel: "a", targets: new Map([["./b", "b"]]) },
      { rel: "b", targets: new Map([["./a", "a"]]) },
    ],
  };
  assert.deepEqual(analysisOrder(graph), ["b", "a"]);
});

test("emitter: a use line only for an imported name that the translated code calls", () => {
  const base = { moduleItems: ["pub fn f() {", "}"], needsTruthy: false, importedItems: new Map([["logic", new Set(["g"])]]) };
  const unused = emitModule({ ext: "x", rel: "x/m.ts", name: "m", analysis: base });
  assert.doesNotMatch(unused, /use crate::/);
  const used = emitModule({
    ext: "x",
    rel: "x/m.ts",
    name: "m",
    analysis: { ...base, moduleItems: ["pub fn f() -> f64 {", "    g(1.0)", "}"] },
  });
  assert.match(used, /^use crate::logic::\{g\};$/m);
  // A method call (`self.g(`) is not a call of the imported function.
  const method = emitModule({ ext: "x", rel: "x/m.ts", name: "m", analysis: { ...base, moduleItems: ["    self.g(1.0)"] } });
  assert.doesNotMatch(method, /use crate::/);
});

test("emitter: the header names the source file and the naming rule, and is not counted as TODO", () => {
  const text = emitModule({ ext: "x", rel: "_shared/c.ts", name: "shared_c", analysis: { moduleItems: [], needsTruthy: false, importedItems: new Map() } });
  assert.match(text, /^\/\/! Module `shared_c` of `x`: port of `_shared\/c\.ts`/m);
  assert.match(text, /Name rule \(engine\/tools\/ext-port\/modules\.mjs, moduleNameOf\)/);
  assert.equal(todoLineCount(text), 0);
  assert.equal(todoLineCount("// TODO(port): a line\n  // TODO(port): b\n//! TODO(port) in a doc is not counted\n"), 2);
});

test("port of the fixture: modules written as src/<name>.rs, pub mod declared, index calls the translated function", () => {
  const out = scratch();
  try {
    const report = port({ extDir: fixtureExt, outDir: out, scenariosDir: join(out, "none") });
    const lib = readFileSync(join(out, "src/lib.rs"), "utf8");
    const units = readFileSync(join(out, "src/shared_units.rs"), "utf8");
    const label = readFileSync(join(out, "src/label.rs"), "utf8");
    // lib.rs declares the followed modules, imports what it calls, and calls the Rust function.
    assert.match(lib, /^pub mod shared_units;$/m);
    assert.match(lib, /^pub mod label;$/m);
    assert.match(lib, /^use crate::shared_units::\{clamp_count\};$/m);
    assert.match(lib, /let n = clamp_count\(/);
    assert.match(lib, /if label\(n\) == "many"/);
    // A translated const and a translated function of a module; a function that stays TODO keeps its text.
    assert.match(units, /^pub const SECOND_MS: f64 = 1000\.0;$/m);
    assert.match(units, /^pub fn clamp_count\(n: f64, max: f64\) -> f64 \{$/m);
    assert.match(units, /^\/\/ TODO\(port:[a-z-]+\): export function unitsNote/m);
    assert.match(label, /^pub fn label\(count: f64\) -> String \{$/m);
    assert.match(label, /^pub const ENABLED: bool = true;$/m);
    // The report: followed files, skipped specifiers, per-module counts, and the all-files TODO count.
    assert.deepEqual(report.sourceFiles, ["_shared/units.ts", "demo/index.ts", "demo/label.ts"]);
    assert.ok(report.skippedImports.some((s) => s.reason === "test file"));
    assert.deepEqual(report.modules.map((m) => m.module), ["shared_units", "label"]);
    assert.equal(report.modules.find((m) => m.module === "shared_units").translatedFns, 1);
    assert.equal(report.modules.find((m) => m.module === "label").translatedConsts, 1);
    const todoInSrc = ["lib.rs", "shared_units.rs", "label.rs"]
      .reduce((n, f) => n + todoLineCount(readFileSync(join(out, "src", f), "utf8")), 0);
    assert.equal(report.todoLinesAll, todoInSrc);
    // Per source file: non-blank lines, one row per sourceFiles name (index.ts included); they sum to totalSourceLines.
    assert.deepEqual(report.sourceFileLines.map((f) => f.file), report.sourceFiles);
    const root = dirname(fixtureExt);
    for (const row of report.sourceFileLines) {
      const text = readFileSync(join(root, row.file), "utf8");
      assert.equal(row.nonBlankLines, text.split("\n").filter((l) => l.trim() !== "").length, row.file);
    }
    assert.equal(report.sourceFileLines.reduce((n, f) => n + f.nonBlankLines, 0), report.totalSourceLines);
  } finally {
    rmSync(out, { recursive: true, force: true });
  }
});
