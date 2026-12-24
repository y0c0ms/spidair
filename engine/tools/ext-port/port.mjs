#!/usr/bin/env node
// spidair ext port: converts one TypeScript extension (entry index.ts) into a Rust crate skeleton.
//
// Usage: node engine/tools/ext-port/port.mjs <extDir> --out <outDir> [--scenarios <dir>]
//
// Writes into <outDir>: Cargo.toml, src/lib.rs, tests/replay.rs, report.json, and (when recorded) the replay
// fixtures tests/fixtures/events.jsonl + expected.json copied from <scenarios>/<ext>/ (default
// scenarios/, the committed scrubbed streams). An <outDir> that is engine/crates/<name> or engine/crates/ext/<name>
// gives a workspace member (ext-<ext>, workspace inheritance); any other <outDir> gives a standalone crate that depends
// on spidair-ext by path, relative to the real <outDir>. See
// port-analyze.mjs for the mapping rules and port-emit.mjs for the output. Dev tooling only.

import { copyFileSync, existsSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { analyzeSource, MAPPED_CTX, MAPPED_PI } from "./port-analyze.mjs";
import { emitCargo, emitLib, emitReplayTest } from "./port-emit.mjs";
import { emitModule, todoLineCount } from "./port-emit-modules.mjs";
import { analysisOrder, resolveModules } from "./modules.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const SPIDAIR_EXT = resolve(here, "../../crates/spidair-ext");
const CRATES_DIR = resolve(here, "../../crates");

/**
 * True when `outDir` is a workspace member directory: a direct child of engine/crates/ (`crates/spidair*`, except the
 * engine/crates/ext container itself) or a direct child of engine/crates/ext/ (`crates/ext/*`). Such a port is written in workspace-member form (see emitCargo). Any
 * other directory (including engine/crates/ext itself and deeper nesting) is standalone.
 */
export function isWorkspaceOut(outDir) {
  const parts = relative(CRATES_DIR, resolve(outDir)).split(sep);
  if (parts.some((p) => p === "" || p === "..") || isAbsolute(parts[0])) return false;
  if (parts.length === 1) return parts[0] !== "ext"; // engine/crates/ext is the container, not a crate
  return parts.length === 2 && parts[0] === "ext";
}

/**
 * The spidair-ext path dependency as seen from `outDir`: relative to the real out directory (symlinks resolved), with
 * forward slashes, e.g. engine/crates/ext/<name> -> "../../spidair-ext".
 */
export function spidairPathFrom(outDir) {
  return relative(realDir(outDir), realpathSync(SPIDAIR_EXT)).split(sep).join("/");
}

/** Real path of `p`, which may not exist yet: the existing ancestor is resolved, the missing tail is appended. */
function realDir(p) {
  let dir = resolve(p);
  const tail = [];
  while (!existsSync(dir)) {
    tail.unshift(basename(dir));
    dir = dirname(dir);
  }
  return join(realpathSync(dir), ...tail);
}

/**
 * Reads the EventName wire names from the engine's event.rs, so the converter stays in sync with the enum.
 * @returns {Map<string, string>} wire name -> variant name, e.g. "tool_call" -> "ToolCall"
 */
export function readEventNames(src = readFileSync(join(SPIDAIR_EXT, "src/event.rs"), "utf8")) {
  const map = new Map();
  for (const m of src.matchAll(/EventName::(\w+) => "([a-z_]+)"/g)) map.set(m[2], m[1]);
  // Every variant of the enum has a name: a file this does not read stops the port, a new event does not.
  const variants = [...(/pub enum EventName \{([^}]*)\}/.exec(src)?.[1] ?? "").matchAll(/^\s*(\w+),$/gm)].map((m) => m[1]);
  const named = new Set(map.values());
  const missing = variants.filter((v) => !named.has(v));
  if (variants.length === 0 || missing.length > 0) {
    throw new Error(`the wire names of EventName could not be read from event.rs${missing.length > 0 ? `: ${missing.join(", ")}` : ""}`);
  }
  return map;
}

/** Sums the todoByCategory counts of several analyses (index.ts and every followed module). */
function sumCategories(analyses) {
  const total = {};
  for (const a of analyses) {
    for (const [c, v] of Object.entries(a.counts.todoByCategory)) {
      total[c] ??= { statements: 0, lines: 0 };
      total[c].statements += v.statements;
      total[c].lines += v.lines;
    }
  }
  return total;
}

/**
 * Converts `extDir` into `outDir`. Returns the report object written to report.json.
 * The relative imports of index.ts are followed (modules.mjs). Each followed module is analysed in dependency order
 * (module mode, analyze/module.mjs) and written as src/<name>.rs; index.ts sees the exports of the modules it imports.
 */
export function port({ extDir, outDir, scenariosDir }) {
  if (!existsSync(join(resolve(extDir), "index.ts"))) throw new Error(`no index.ts in ${extDir}`);
  const graph = resolveModules(resolve(extDir));
  const ext = graph.ext.toLowerCase().replace(/[^a-z0-9-]/g, "-");
  const events = readEventNames();
  const byRel = new Map(graph.files.map((f) => [f.rel, f]));
  const entryFile = graph.files.find((f) => f.isEntry);

  // Import lookup for a file: the exports of an analysed followed module, or undefined (not followed, or a cycle).
  const analyzed = new Map(); // rel -> {name, analysis}
  const importTargetOf = (file) => (spec) => {
    const rel = file.targets.get(spec);
    const done = rel === undefined ? undefined : analyzed.get(rel);
    return done ? { name: done.name, exports: done.analysis.moduleExports } : undefined;
  };
  for (const rel of analysisOrder(graph)) {
    const file = byRel.get(rel);
    if (file.isEntry) continue;
    const analysis = analyzeSource(file.text, { fileName: file.rel, ext, events, moduleMode: true, moduleName: file.name, importTarget: importTargetOf(file) });
    analyzed.set(rel, { name: file.name, analysis });
  }
  const modules = graph.files.filter((f) => !f.isEntry);
  const text = entryFile.text;
  const analysis = analyzeSource(text, { fileName: "index.ts", ext, events, importTarget: importTargetOf(entryFile) });

  const variantOf = (wire) => events.get(wire);
  mkdirSync(join(outDir, "src"), { recursive: true });
  mkdirSync(join(outDir, "tests"), { recursive: true });
  const workspace = isWorkspaceOut(outDir);
  writeFileSync(join(outDir, "Cargo.toml"), emitCargo({ ext, spidairPath: spidairPathFrom(outDir), workspace }));
  const libText = emitLib({ ext, analysis, variantOf, modules: modules.map((f) => f.name), importedItems: analysis.importedItems });
  writeFileSync(join(outDir, "src/lib.rs"), libText);
  const moduleRows = modules.map((f) => {
    const { analysis: ma } = analyzed.get(f.rel);
    const src = emitModule({ ext, rel: f.rel, name: f.name, analysis: ma });
    writeFileSync(join(outDir, "src", `${f.name}.rs`), src);
    const nonBlank = f.text.split("\n").filter((l) => l.trim() !== "").length;
    return {
      file: f.rel,
      module: f.name,
      sourceLines: nonBlank,
      todoLines: todoLineCount(src),
      translatedFns: ma.moduleItems.filter((l) => l.startsWith("pub fn ")).length,
      translatedConsts: ma.moduleItems.filter((l) => l.startsWith("pub const ")).length,
      imported: [...ma.importedItems].map(([m, names]) => ({ module: m, names: [...names].sort() })),
    };
  });
  writeFileSync(join(outDir, "tests/replay.rs"), emitReplayTest({ ext, workspace }));

  const scenario = join(scenariosDir ?? join(here, "scenarios"), ext);
  const fixtures = ["events.jsonl", "expected.json"].filter((f) => existsSync(join(scenario, f)));
  if (fixtures.length > 0) {
    mkdirSync(join(outDir, "tests/fixtures"), { recursive: true });
    for (const f of fixtures) copyFileSync(join(scenario, f), join(outDir, "tests/fixtures", f));
  }

  const piCalls = [...analysis.piCounts.entries()].map(([name, count]) => ({
    name,
    count,
    mapped: MAPPED_PI.has(name),
    translated: analysis.translated[`pi.${name}`] ?? (name === "on" ? analysis.translated.on : 0),
  }));
  const ctxCalls = [...analysis.ctxCounts.entries()].map(([name, count]) => ({
    name,
    count,
    mapped: MAPPED_CTX.has(name),
    translated: analysis.translated[`ctx.${name}`] ?? 0,
  }));
  // `// TODO(port):` lines of lib.rs (the index.ts figure, as before), and of every src/*.rs file (the v3 metric).
  const todoCount = todoLineCount(libText);
  const todoAll = todoCount + moduleRows.reduce((n, m) => n + m.todoLines, 0);
  const totalSourceLines = graph.files.reduce((n, f) => n + f.text.split("\n").filter((l) => l.trim() !== "").length, 0);
  const report = {
    ext,
    sourceLines: analysis.sourceLines,
    sourceFiles: graph.sourceFiles,
    // Per source file (the sourceFiles names, sorted): non-blank line count, as totalSourceLines counts them.
    sourceFileLines: graph.files
      .map((f) => ({ file: f.rel, nonBlankLines: f.text.split("\n").filter((l) => l.trim() !== "").length }))
      .sort((a, b) => (a.file < b.file ? -1 : a.file > b.file ? 1 : 0)),
    skippedImports: graph.skippedImports,
    modules: moduleRows,
    piCalls,
    ctxCalls,
    tsEvents: [...analysis.tsEvents].sort(),
    unknownEvents: analysis.unknownEvents.sort(),
    // todoLines: every `// TODO(port` line of every src/*.rs file (lib.rs and modules; the header `//!` lines are not counted).
    todoLines: todoAll,
    // todoCount: the lib.rs figure only (table.mjs reads it as the lib.rs TODO count).
    todoCount,
    totalSourceLines,
    todoPercent: Math.round((todoCount / analysis.sourceLines) * 1000) / 10,
    todoLinesAll: todoAll,
    todoPercentAll: Math.round((todoAll / totalSourceLines) * 1000) / 10,
    todoStatements: analysis.counts.todoStatements,
    // Per category (classify.mjs PRIORITY, zero entries included): { statements, lines } of the placeholders of every file.
    todoByCategory: sumCategories([analysis, ...[...analyzed.values()].map((a) => a.analysis)]),
    autoMappedCount: analysis.counts.mapped,
    effectsMapped: analysis.counts.effectsMapped,
    effectsUnsupported: analysis.counts.effectsUnsupported,
    unsupportedDetails: analysis.counts.unsupported,
    returnsMapped: analysis.counts.returnsMapped,
    stateFields: analysis.counts.stateFields,
    stateFieldNames: analysis.fields.map((f) => ({ js: f.js, rust: f.rust, type: f.type })),
    handlers: analysis.handlers.length,
    commands: analysis.commands.map((c) => c.name),
    // Safety items: tool_call handlers that block every call because an untranslated guard would have decided it.
    safetyItems: analysis.counts.failClosed.map((s) => ({ ...s, kind: "fail-closed tool_call block" })),
    // The remaining TODO reasons, grouped (statements and lines per reason).
    handTodo: analysis.counts.handTodo,
    fixtures,
  };
  writeFileSync(join(outDir, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
  return report;
}

function main(argv) {
  const args = argv.slice(2);
  const take = (flag) => {
    const i = args.indexOf(flag);
    if (i === -1) return undefined;
    const value = args[i + 1];
    args.splice(i, 2);
    return value ?? null;
  };
  const outDir = take("--out");
  const scenariosDir = take("--scenarios");
  if (args.length !== 1 || !outDir || scenariosDir === null) {
    process.stderr.write("usage: node engine/tools/ext-port/port.mjs <extDir> --out <outDir> [--scenarios <dir>]\n");
    return 2;
  }
  const report = port({ extDir: args[0], outDir: resolve(outDir), scenariosDir });
  process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
  return 0;
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  try {
    process.exitCode = main(process.argv);
  } catch (error) {
    process.stderr.write(`port: ${error.message}\n`);
    process.exitCode = 1;
  }
}
