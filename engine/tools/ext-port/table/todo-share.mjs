#!/usr/bin/env node
// ext-port TODO share: before (a converter commit or worktree, e.g. v2) against after (this worktree, v3), over every
// extension folder with an index.ts. Writes table/todo-share.md (all extensions) and table/categories-ext.md (EXT kinds).
//
// Usage: node engine/tools/ext-port/table/todo-share.mjs --before <commit|dir> [--after <commit|dir>]
//          [--extensions <dir>] [--scratch <dir>] [--triage <file>] [--no-write]
//   --before   the converter to measure as "before": a commit (a temporary detached worktree is made and removed) or a dir
//   --after    the converter measured as "after" (default: the worktree this script lives in)
//   --extensions  the extensions folder (default: <after>/extensions); the same folder is used for both runs
//   --scratch  scratch folder for the run outputs (default ~/works/ext-port/table)
//   --triage   EXT-TRIAGE.md (default <after>/docs/engine/EXT-TRIAGE.md, else origin/main's copy)
//   --no-write print the markdown, do not write the two files
//
// Metric (docs/engine/EXT-PORTING.md section 1), both runs on the same followed-file set:
//   after:  TODO = sum of report.todoByCategory[*].lines; source = report.totalSourceLines.
//   before: TODO = `// TODO(port):` lines of src/lib.rs (v2 follows no import) + non-blank lines of every followed file that
//           v2 did not follow; source = non-blank lines of index.ts + the same unfollowed lines.
// The pure functions (afterCounts, beforeCounts, pct, summarize, categoryShares, parseTriage) are exported for the test.

import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url)); // engine/tools/ext-port/table
const thisTree = resolve(here, "../../../..");

/** Non-blank lines of a text, counted the way port.mjs counts them. */
export function nonBlankCount(text) {
  return text.split("\n").filter((l) => l.trim() !== "").length;
}

/**
 * Placeholder lines of a Rust file: `// TODO(port):` (converter v2) or `// TODO(port:<category>):` (v3). The `//!` header
 * lines are not placeholders.
 */
export function countTodoLines(rustText) {
  return rustText.split("\n").filter((l) => /^\s*\/\/ TODO\(port(:[a-z-]+)?\):/.test(l)).length;
}

/**
 * After counts from a v3 report.json: TODO = sum of todoByCategory lines (every src file); source = totalSourceLines
 * (falls back to the sum of sourceFileLines when the report predates it).
 * @returns {{todo: number, source: number}}
 */
export function afterCounts(report) {
  const todo = Object.values(report.todoByCategory ?? {}).reduce((n, v) => n + v.lines, 0);
  const source =
    report.totalSourceLines ?? (report.sourceFileLines ?? []).reduce((n, f) => n + f.nonBlankLines, 0);
  return { todo, source };
}

/**
 * Before counts: the lib.rs placeholders plus every line of the followed files the before converter did not translate.
 * @param {{libTodo: number, indexLines: number, unfollowedLines: number}} p
 * @returns {{todo: number, source: number}}
 */
export function beforeCounts({ libTodo, indexLines, unfollowedLines }) {
  return { todo: libTodo + unfollowedLines, source: indexLines + unfollowedLines };
}

/** Percentage rounded to one decimal place; null when there is no source. */
export function pct(todo, source) {
  if (!source) return null;
  return Math.round((todo / source) * 1000) / 10;
}

/**
 * Per-extension rows and the total. A row is {ext, kind, before, after} with before/after = {todo, source} or null
 * (null: that run failed). The total uses only the rows where both runs succeeded, so both sides share one denominator.
 * @returns {{rows: object[], total: {count: number, before: object, after: object}}}
 */
export function summarize(rows) {
  const out = rows.map((r) => ({
    ...r,
    beforePct: r.before ? pct(r.before.todo, r.before.source) : null,
    afterPct: r.after ? pct(r.after.todo, r.after.source) : null,
  }));
  const complete = out.filter((r) => r.before && r.after);
  const sum = (side) => {
    const todo = complete.reduce((n, r) => n + r[side].todo, 0);
    const source = complete.reduce((n, r) => n + r[side].source, 0);
    return { todo, source, pct: pct(todo, source) };
  };
  return { rows: out, total: { count: complete.length, before: sum("before"), after: sum("after") } };
}

/**
 * Per-category TODO lines over the EXT reports (after run). Zero categories are left out. Sorted by lines descending,
 * ties by category name ascending (deterministic).
 * @param {{ext: string, kind: string, todoByCategory: object}[]} reports
 * @returns {{rows: {category: string, lines: number, share: number, extensions: number}[], totalLines: number, extCount: number}}
 */
export function categoryShares(reports) {
  const ext = reports.filter((r) => r.kind === "EXT" && r.todoByCategory);
  const perCat = new Map();
  for (const r of ext) {
    for (const [category, v] of Object.entries(r.todoByCategory)) {
      if (!v.lines) continue;
      const cur = perCat.get(category) ?? { lines: 0, extensions: 0 };
      cur.lines += v.lines;
      cur.extensions += 1;
      perCat.set(category, cur);
    }
  }
  const totalLines = [...perCat.values()].reduce((n, c) => n + c.lines, 0);
  const rows = [...perCat.entries()]
    .map(([category, c]) => ({ category, lines: c.lines, share: pct(c.lines, totalLines), extensions: c.extensions }))
    .sort((a, b) => b.lines - a.lines || (a.category < b.category ? -1 : a.category > b.category ? 1 : 0));
  return { rows, totalLines, extCount: ext.length };
}

/**
 * Kind per extension from EXT-TRIAGE.md: rows "| name | lines | CORE|EXT|DROP ...". Throws on a name with two kinds.
 * @returns {Map<string, string>}
 */
export function parseTriage(md) {
  const map = new Map();
  for (const line of md.split("\n")) {
    const m = line.match(/^\|\s*([a-z0-9][a-z0-9-]*)\s*\|\s*\d+\s*\|\s*(CORE|EXT|DROP)\b/);
    if (!m) continue;
    if (map.has(m[1]) && map.get(m[1]) !== m[2]) throw new Error(`EXT-TRIAGE: ${m[1]} has two kinds`);
    map.set(m[1], m[2]);
  }
  return map;
}

// ---------------------------------------------------------------- runner (not used by the tests)

function git(repo, args) {
  const r = spawnSync("git", ["-C", repo, ...args], { encoding: "utf8" });
  if (r.status !== 0) throw new Error(`git ${args.join(" ")}: ${(r.stderr || "").trim()}`);
  return r.stdout.trim();
}

function parseArgs(argv) {
  const opts = { before: undefined, after: undefined, extensions: undefined, scratch: undefined, triage: undefined, write: true };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--no-write") opts.write = false;
    else if (["--before", "--after", "--extensions", "--scratch", "--triage"].includes(a)) {
      const v = argv[++i];
      if (!v) throw new Error(`${a} needs a value`);
      opts[a.slice(2)] = v;
    } else throw new Error(`unknown argument ${a}`);
  }
  if (!opts.before) throw new Error("--before <commit|dir> is required");
  return opts;
}

/** A converter tree: an existing directory, or a commit checked out as a temporary detached worktree. */
function checkout(ref, label, scratch, temps) {
  if (existsSync(ref) && statSync(ref).isDirectory()) {
    const dir = resolve(ref);
    return { dir, label: basename(dir), commit: git(dir, ["rev-parse", "--short", "HEAD"]), temp: false };
  }
  const commit = git(thisTree, ["rev-parse", "--verify", "--short", `${ref}^{commit}`]);
  const dir = join(scratch, "wt", label);
  try {
    git(thisTree, ["worktree", "remove", "--force", dir]);
  } catch {
    /* not registered */
  }
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dirname(dir), { recursive: true });
  git(thisTree, ["worktree", "add", "--detach", dir, commit]);
  temps.push(dir);
  return { dir, label: ref, commit, temp: true };
}

function listExtensions(extRoot) {
  return readdirSync(extRoot)
    .filter((d) => !d.startsWith("_") && existsSync(join(extRoot, d, "index.ts")))
    .sort();
}

function runConverter(tree, extDir, outDir) {
  rmSync(outDir, { recursive: true, force: true });
  const r = spawnSync(process.execPath, [join(tree, "engine/tools/ext-port/port.mjs"), extDir, "--out", outDir], {
    encoding: "utf8",
  });
  if (r.status !== 0) throw new Error(`port exit ${r.status}: ${(r.stderr || "").trim().split("\n").pop()}`);
  return outDir;
}

function readTriage(path, after) {
  if (path) return readFileSync(resolve(path), "utf8");
  const local = join(after.dir, "docs/engine/EXT-TRIAGE.md");
  if (existsSync(local)) return readFileSync(local, "utf8");
  return git(after.dir, ["show", "origin/main:docs/engine/EXT-TRIAGE.md"]);
}

function fmtPct(p) {
  return p === null || p === undefined ? "—" : `${p.toFixed(1)}%`;
}

function renderTodoShare(s, ctx) {
  const lines = [];
  lines.push("# TODO share: converter before vs after, all extensions with an index.ts");
  lines.push("");
  lines.push(`Before: converter at commit ${ctx.before.commit}. After: converter last changed at \`${ctx.after.commit}\` (${ctx.afterNote}).`);
  lines.push("");
  lines.push("| extension | kind | source lines | before TODO% | after TODO% |");
  lines.push("|---|---|---:|---:|---:|");
  for (const r of s.rows) {
    const source = (r.after ?? r.before)?.source;
    const err = [r.beforeError && `before: ${r.beforeError}`, r.afterError && `after: ${r.afterError}`].filter(Boolean).join("; ");
    const cells = [
      r.ext,
      r.kind,
      source === undefined ? "—" : String(source),
      fmtPct(r.beforePct),
      fmtPct(r.afterPct),
    ];
    lines.push(`| ${cells.join(" | ")} |${err ? ` FAILED: ${err}` : ""}`);
  }
  const t = s.total;
  lines.push(
    `| **total (${t.count})** | | **${t.after.source}** | **${fmtPct(t.before.pct)}** (${t.before.todo}/${t.before.source}) | **${fmtPct(t.after.pct)}** (${t.after.todo}/${t.after.source}) |`,
  );
  lines.push("");
  lines.push("## Notes");
  lines.push("");
  lines.push(`- Extensions: the ${ctx.rowCount} folders under \`extensions/\` with an \`index.ts\`; \`_shared\` is not an extension. Kind from EXT-TRIAGE.md (\`${ctx.triageSource}\`); \`n/a\` = not in the triage.`);
  lines.push("- After (v3): \`port.mjs\` of this converter per extension. TODO = sum of \`report.todoByCategory[*].lines\` (every `src/*.rs`: lib.rs and the followed modules; equal to `todoLinesAll`). Source = `totalSourceLines` (non-blank lines of index.ts and of every followed relative import, `_shared` included).");
  lines.push("- Before (v2): \`port.mjs\` of the before converter per extension (it writes lib.rs only and follows no import). TODO = the `// TODO(port):` lines of its `src/lib.rs` (every untranslated line it wrote) + the non-blank lines of every file the after run followed (`sourceFileLines`, except index.ts). Each such file is counted as untranslated because v2 did not follow it.");
  lines.push("- Before source = non-blank lines of index.ts + the same unfollowed lines, so the before and after denominators are the same set of files (the source column is one number per row; the script checks both).");
  lines.push("- Relative imports that neither run follows (outside the extension and `_shared`, `*.test.ts`, not found, npm, `node:` builtins) are in neither numerator nor denominator; they are the `skippedImports` of each report.");
  lines.push("- Percent = TODO / source x 100, one decimal. Total = sum of TODO / sum of source over the complete rows only (a row where one run failed is shown with the failure and left out of the total).");
  lines.push(`- Regenerate: \`node engine/tools/ext-port/table/todo-share.mjs --before ${ctx.before.label}\` (scratch outputs in \`${ctx.scratch}\`).`);
  if (ctx.failed.length) lines.push(`- Failed conversions: ${ctx.failed.join(", ")}.`);
  else lines.push("- Failed conversions: none.");
  lines.push("");
  return lines.join("\n");
}

function renderCategories(c, ctx) {
  const lines = [];
  lines.push("# TODO lines per category: EXT extensions");
  lines.push("");
  lines.push(`After run (converter \`${ctx.after.commit}\`), the ${c.extCount} EXT extensions of EXT-TRIAGE.md that converted: ${ctx.extNames.join(", ")}.`);
  lines.push("");
  lines.push("| category | TODO lines | share | EXT extensions with at least one line |");
  lines.push("|---|---:|---:|---:|");
  for (const r of c.rows) lines.push(`| ${r.category} | ${r.lines} | ${fmtPct(r.share)} | ${r.extensions} |`);
  lines.push(`| **total** | **${c.totalLines}** | **100%** | |`);
  lines.push("");
  lines.push("## Notes");
  lines.push("");
  lines.push("- Numerator: every `// TODO(port):` placeholder of every `src/*.rs` of the after run (todoByCategory, all followed files), summed over the EXT extensions.");
  lines.push("- Share = category lines / total EXT lines. Sorted by lines descending, ties by category name ascending. Categories with no EXT line are left out.");
  lines.push("- The category slugs are the sections of docs/engine/EXT-PORTING.md (section 2 lists the same categories for all 39 extensions).");
  if (ctx.failed.length) lines.push(`- EXT extensions that failed to convert and are left out: ${ctx.failed.join(", ")}.`);
  lines.push("");
  return lines.join("\n");
}

async function main(argv) {
  const opts = parseArgs(argv);
  const scratch = resolve(opts.scratch ?? join(homedir(), "build/ext-port/table"));
  const temps = [];
  try {
    const after = checkout(opts.after ?? thisTree, "after", scratch, temps);
    const before = checkout(opts.before, "before", scratch, temps);
    const extRoot = resolve(opts.extensions ?? join(after.dir, "extensions"));
    const names = listExtensions(extRoot);
    const triageMd = readTriage(opts.triage, after);
    const kinds = parseTriage(triageMd);
    const triageSource = opts.triage ? resolve(opts.triage) : existsSync(join(after.dir, "docs/engine/EXT-TRIAGE.md")) ? "docs/engine/EXT-TRIAGE.md" : "origin/main:docs/engine/EXT-TRIAGE.md";

    const rows = [];
    const reports = [];
    for (const name of names) {
      const extDir = join(extRoot, name);
      const row = { ext: name, kind: kinds.get(name) ?? "n/a", before: null, after: null, beforeError: undefined, afterError: undefined };
      let report;
      try {
        const outAfter = runConverter(after.dir, extDir, join(scratch, "after", name));
        report = JSON.parse(readFileSync(join(outAfter, "report.json"), "utf8"));
        row.after = afterCounts(report);
        if (report.todoLinesAll !== undefined && report.todoLinesAll !== row.after.todo) {
          throw new Error(`todoByCategory sum ${row.after.todo} != todoLinesAll ${report.todoLinesAll}`);
        }
        reports.push({ ext: name, kind: row.kind, todoByCategory: report.todoByCategory });
      } catch (e) {
        row.afterError = e.message;
      }
      try {
        const outBefore = runConverter(before.dir, extDir, join(scratch, "before", name));
        const libTodo = countTodoLines(readFileSync(join(outBefore, "src/lib.rs"), "utf8"));
        const followed = report ? report.sourceFileLines : undefined;
        if (!followed) throw new Error("no after report to read the followed files from");
        const indexRel = `${name}/index.ts`;
        const indexLines = followed.find((f) => f.file === indexRel)?.nonBlankLines;
        if (indexLines === undefined) throw new Error(`${indexRel} missing from sourceFileLines`);
        const unfollowedLines = followed.filter((f) => f.file !== indexRel).reduce((n, f) => n + f.nonBlankLines, 0);
        row.before = beforeCounts({ libTodo, indexLines, unfollowedLines });
      } catch (e) {
        row.beforeError = e.message;
      }
      rows.push(row);
    }

    const s = summarize(rows);
    const failed = s.rows.filter((r) => !r.before || !r.after).map((r) => `${r.ext} (${[r.beforeError && "before", r.afterError && "after"].filter(Boolean).join("+")})`);
    const extNames = s.rows.filter((r) => r.kind === "EXT" && r.after).map((r) => r.ext);
    const ctx = {
      before,
      after: { ...after, commit: afterCommit(after.dir) },
      afterNote: after.temp ? "temporary worktree" : "this worktree",
      rowCount: names.length,
      triageSource,
      scratch,
      failed,
      extNames,
    };
    const extFailed = s.rows.filter((r) => r.kind === "EXT" && (!r.before || !r.after)).map((r) => r.ext);
    const cats = categoryShares(reports);
    const todoMd = renderTodoShare(s, ctx);
    const catMd = renderCategories(cats, { ...ctx, failed: extFailed });
    if (opts.write) {
      writeFileSync(join(here, "todo-share.md"), todoMd);
      writeFileSync(join(here, "categories-ext.md"), catMd);
      process.stderr.write(`wrote ${join(here, "todo-share.md")} and categories-ext.md\n`);
    }
    process.stdout.write(`${todoMd}\n---\n\n${catMd}`);
  } finally {
    for (const dir of temps.reverse()) {
      try {
        git(thisTree, ["worktree", "remove", "--force", dir]);
      } catch (e) {
        process.stderr.write(`cleanup: ${e.message}\n`);
      }
    }
  }
}

/** The last converter commit (the table and test folders excluded), so the note does not change when the table does. */
function afterCommit(dir) {
  return git(dir, ["log", "-1", "--format=%h", "--", "engine/tools/ext-port", ":(exclude)engine/tools/ext-port/table", ":(exclude)engine/tools/ext-port/test"]);
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  main(process.argv.slice(2)).catch((e) => {
    process.stderr.write(`todo-share: ${e.message}\n`);
    process.exitCode = 1;
  });
}
