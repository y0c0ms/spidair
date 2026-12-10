#!/usr/bin/env node
// ext-port before/after table over every extension with an index.ts (the _shared folder is skipped).
//
// Usage: node engine/tools/ext-port/table/table.mjs [--extensions <dir>] [--baseline <file>] [--check-replay]
//   Runs the worktree converter (engine/tools/ext-port/port.mjs) per extension into .ext-port-out/table/<ext>,
//   reads report.json, prints a markdown table and writes engine/tools/ext-port/table/table-after.md.
//   The BEFORE numbers are read from the v1 baseline file (not regenerated). Dev tooling only.

import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url)); // engine/tools/ext-port/table
const worktree = resolve(here, "../../../..");
const converter = join(worktree, "engine/tools/ext-port/port.mjs");
const scenariosDir = join(worktree, "engine/tools/ext-port/scenarios");
const outRoot = join(worktree, ".ext-port-out/table");
const committed = join(here, "table-after.md");

const argv = process.argv.slice(2);
const opt = (flag, dflt) => {
  const i = argv.indexOf(flag);
  return i === -1 ? dflt : argv[i + 1];
};
const extRoot = resolve(opt("--extensions", join(homedir(), "projects/spidair-dev/extensions")));
const baselinePath = resolve(opt("--baseline", join(homedir(), "build/ext-port/baseline-v2.txt")));

function listExtensions() {
  return readdirSync(extRoot)
    .filter((name) => name !== "_shared" && statSync(join(extRoot, name)).isDirectory())
    .filter((name) => existsSync(join(extRoot, name, "index.ts")))
    .sort();
}

/** Parses the v1 baseline: name | source | gen | TODO | TODO% | auto | effectsMapped | effectsUnsupported | stateFields */
function readBaseline() {
  const rows = new Map();
  for (const line of readFileSync(baselinePath, "utf8").split("\n")) {
    const cells = line.split("|").map((c) => c.trim());
    if (cells.length !== 9) continue;
    // v1 columns (no header in the file): auto | effectsMapped | returnsMapped | stateFields (verified against
    // the TODO and auto values of the v2 report; v1 had no effectsUnsupported column).
    const [name, source, gen, todo, todoPct, auto, effMapped, returnsMapped, state] = cells;
    rows.set(name, {
      source: Number(source),
      gen: Number(gen),
      todo: Number(todo),
      todoPct: Number(todoPct.replace("%", "")),
      auto: Number(auto),
      effMapped: Number(effMapped),
      returns: Number(returnsMapped),
      state: Number(state),
    });
  }
  return rows;
}

function rustLines(dir) {
  let total = 0;
  const libLines = [];
  const walk = (d) => {
    for (const name of readdirSync(d)) {
      const p = join(d, name);
      if (statSync(p).isDirectory()) walk(p);
      else if (name.endsWith(".rs")) {
        const text = readFileSync(p, "utf8");
        const n = text.split("\n").length - (text.endsWith("\n") ? 1 : 0);
        total += n;
        libLines.push(`${p.slice(dir.length + 1)}=${n}`);
      }
    }
  };
  const src = join(dir, "src");
  if (existsSync(src)) walk(src);
  return { total, libLines };
}

function runConverter(ext) {
  const extDir = join(extRoot, ext);
  const outDir = join(outRoot, ext);
  rmSync(outDir, { recursive: true, force: true });
  mkdirSync(outDir, { recursive: true });
  const res = spawnSync(process.execPath, [converter, extDir, "--out", outDir, "--scenarios", scenariosDir], {
    cwd: worktree,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  if (res.status !== 0) {
    const err = (res.stderr || res.stdout || "").trim().split("\n").filter(Boolean);
    return { ext, crashed: true, error: err.at(-1) ?? `exit ${res.status}` };
  }
  const report = JSON.parse(readFileSync(join(outDir, "report.json"), "utf8"));
  const gen = rustLines(outDir);
  const num = (v) => (typeof v === "number" ? v : Array.isArray(v) ? v.length : Number(v) || 0);
  return {
    ext,
    crashed: false,
    source: report.sourceLines,
    gen: gen.total,
    genFiles: gen.libLines,
    todo: report.todoCount,
    todoPct: report.sourceLines ? Math.round((report.todoCount / report.sourceLines) * 1000) / 10 : 0,
    auto: report.autoMappedCount,
    effMapped: num(report.effectsMapped),
    effUnsup: num(report.effectsUnsupported),
    returnsMapped: num(report.returnsMapped),
    state: num(report.stateFields),
    safety: Array.isArray(report.safetyItems) ? report.safetyItems.length : 0,
    handlers: report.handlers,
    commands: Array.isArray(report.commands) ? report.commands.length : 0,
    fixtures: report.fixtures ?? [],
  };
}

function replayStatus(ext) {
  const dir = join(scenariosDir, ext);
  const count = (f) => {
    const p = join(dir, f);
    if (!existsSync(p)) return "missing";
    const s = readFileSync(p, "utf8");
    return String(s.split("\n").filter((l) => l.trim()).length);
  };
  return { ext, events: count("events.jsonl"), expected: count("expected.json") };
}

const pct = (n, d) => (d ? `${(Math.round((n / d) * 1000) / 10).toFixed(1)}%` : "n/a");
const sum = (rows, key) => rows.reduce((a, r) => a + (r[key] ?? 0), 0);

function main() {
  const exts = listExtensions();
  const base = readBaseline();
  const results = exts.map((ext) => runConverter(ext));
  const ok = results.filter((r) => !r.crashed);
  const crashed = results.filter((r) => r.crashed);
  const missingBase = exts.filter((e) => !base.has(e));
  const replay = ["away", "thinking-guard"].map(replayStatus);

  const L = [];
  L.push("# ext-port before/after table (all extensions with index.ts)");
  L.push("");
  L.push(`Generated by engine/tools/ext-port/table/table.mjs (converter: ${basename(converter)} in worktree ${worktree}).`);
  L.push(`Extensions: ${extRoot} (${exts.length} with index.ts; _shared skipped). BEFORE: ${baselinePath} (v1 converter, recon; not regenerated).`);
  L.push("");
  L.push("## Definitions");
  L.push("- source lines: `text.split(/\\r?\\n/).length` of index.ts only (the converter's `sourceLines`; same as the baseline; imported local .ts files are NOT counted, as in the baseline).");
  L.push("- gen lines: total lines of every generated `.rs` file under the crate's `src/` (src/lib.rs plus any other .rs).");
  L.push("- TODO: `// TODO(port):` lines in src/lib.rs (report `todoCount`). TODO% = TODO / source lines.");
  L.push("- auto: `autoMappedCount` (statements translated automatically). effects mapped: `effectsMapped` (always 0 before). effects unsupported: `effectsUnsupported` (recorded as unsupported).");
  L.push("- state fields: `stateFields` (translated closure/module state fields). safety: fail-closed tool_call blocks (`safetyItems`; no BEFORE value in the baseline).");
  L.push("");
  L.push("## After (converter in this worktree)");
  L.push("");
  L.push("| ext | source | gen | TODO | TODO% | auto | effects mapped | effects unsupported | state fields | safety |");
  L.push("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
  for (const r of ok) {
    L.push(`| ${r.ext} | ${r.source} | ${r.gen} | ${r.todo} | ${r.todoPct.toFixed(1)}% | ${r.auto} | ${r.effMapped} | ${r.effUnsup} | ${r.state} | ${r.safety} |`);
  }
  for (const r of crashed) L.push(`| ${r.ext} | CRASH | | | | | | | | |`);
  const tS = sum(ok, "source");
  const tG = sum(ok, "gen");
  const tT = sum(ok, "todo");
  L.push(
    `| **total (${ok.length})** | **${tS}** | **${tG}** | **${tT}** | **${pct(tT, tS)}** | **${sum(ok, "auto")}** | **${sum(ok, "effMapped")}** | **${sum(ok, "effUnsup")}** | **${sum(ok, "state")}** | **${sum(ok, "safety")}** |`,
  );
  L.push("");
  L.push("## Before -> after");
  L.push("");
  L.push("| ext | TODO% before | TODO% after | TODO before | TODO after | effects mapped before | effects mapped after | effects unsupported after | returns mapped before | returns mapped after | state before | state after |");
  L.push("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
  for (const r of ok) {
    const b = base.get(r.ext);
    if (!b) {
      L.push(`| ${r.ext} | n/a | ${r.todoPct.toFixed(1)}% | n/a | ${r.todo} | n/a | ${r.effMapped} | ${r.effUnsup} | n/a | ${r.returnsMapped} | n/a | ${r.state} |`);
      continue;
    }
    L.push(
      `| ${r.ext} | ${b.todoPct.toFixed(1)}% | ${r.todoPct.toFixed(1)}% | ${b.todo} | ${r.todo} | ${b.effMapped} | ${r.effMapped} | ${r.effUnsup} | ${b.returns} | ${r.returnsMapped} | ${b.state} | ${r.state} |`,
    );
  }
  // Totals over the 38 extensions that have a baseline row (same set before and after).
  const common = ok.filter((r) => base.has(r.ext));
  const bAll = common.map((r) => base.get(r.ext));
  const bS = sum(bAll, "source");
  const bT = sum(bAll, "todo");
  const cS = sum(common, "source");
  const cT = sum(common, "todo");
  L.push(
    `| **total (${common.length} common)** | **${pct(bT, bS)}** | **${pct(cT, cS)}** | **${bT}** | **${cT}** | **${sum(bAll, "effMapped")}** | **${sum(common, "effMapped")}** | **${sum(common, "effUnsup")}** | **${sum(bAll, "returns")}** | **${sum(common, "returnsMapped")}** | **${sum(bAll, "state")}** | **${sum(common, "state")}** |`,
  );
  L.push("");
  const zero = ok.filter((r) => r.todo === 0).map((r) => r.ext);
  const top3 = [...ok].sort((a, b) => b.todo - a.todo).slice(0, 3);
  L.push(`- extensions with 0% TODO after: ${zero.length}${zero.length ? ` (${zero.join(", ")})` : ""}`);
  L.push(`- three most TODO lines after: ${top3.map((r) => `${r.ext} (${r.todo}, ${r.todoPct.toFixed(1)}%)`).join("; ")}`);
  L.push(`- converter crashes: ${crashed.length}${crashed.length ? "" : " (none)"}`);
  for (const c of crashed) L.push(`  - ${c.ext}: ${c.error}`);
  if (missingBase.length) L.push(`- no baseline row for (new since the baseline, excluded from common totals): ${missingBase.join(", ")}`);
  L.push("- BEFORE 'state fields' comes from the v1 run (no definition in the file); v2 counts only translated fields (port-state.mjs), so the state column is not like-for-like. BEFORE 'effects unsupported' does not exist in v1.");
  L.push("");
  L.push("## Replay inputs (away, thinking-guard)");
  L.push("");
  L.push("Rust replay not run here (the pilot workers run it). Line counts of the committed scenario fixtures:");
  L.push("");
  L.push("| ext | events.jsonl lines | expected.json lines |");
  L.push("|---|---:|---:|");
  for (const r of replay) L.push(`| ${r.ext} | ${r.events} | ${r.expected} |`);
  L.push("");

  const text = `${L.join("\n")}\n`;
  mkdirSync(outRoot, { recursive: true });
  writeFileSync(join(outRoot, "table-after.md"), text);
  writeFileSync(committed, text);
  writeFileSync(join(outRoot, "summary.json"), `${JSON.stringify({ results, replay }, null, 2)}\n`);
  process.stdout.write(text);
  return crashed.length ? 1 : 0;
}

process.exitCode = main();
