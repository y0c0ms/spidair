// modules.mjs: follows the relative imports of one extension, from index.ts, into the files of the generated crate.
//
// Which imports are followed: a relative specifier ("./x", "../_shared/y") that resolves to a .ts file inside the
// extension folder or inside <repo>/extensions/_shared. Everything else is skipped and listed in skippedImports with a
// reason: node: builtins, npm packages, @earendil-works packages, node_modules paths, test files (*.test.ts), files
// outside the two allowed folders, and specifiers that do not resolve. The walk is transitive and deterministic
// (discovery order, then sorted for report.json).
//
// Module names (the file name of src/<name>.rs, documented in the header of each emitted module):
// - the path under extensions/, without `.ts`, one segment per path part: `away/logic.ts` -> `logic` (a file directly
//   in the extension folder drops the folder name), `discover/install/fetch.ts` -> `discover_install_fetch` (deeper
//   files keep the folder name);
// - a file of _shared is prefixed with `shared`: `_shared/config.ts` -> `shared_config`;
// - each segment keeps [a-z0-9] (other characters become `_`, leading `_` is dropped); a trailing `index` segment is
//   dropped (`discover/install/index.ts` -> `discover_install`);
// - a name that is a Rust keyword, or is empty, gets the suffix `_mod`; a clash with an earlier name, `lib` or `main` gets `_2`, `_3`, ...
import { existsSync, readFileSync, statSync } from "node:fs";
import { basename, dirname, join, relative, resolve, sep } from "node:path";
import { loadTypeScript } from "./load-ts.mjs";
import { RUST_KEYWORDS } from "./analyze/constants.mjs";

const SHARED = "_shared";

/**
 * The repo root: the first folder, walking up from `extDir`, that has extensions/_shared. Undefined for a user's own
 * extension, which lies anywhere.
 */
export function findRepoRoot(extDir) {
  for (let dir = resolve(extDir); ; dir = dirname(dir)) {
    if (existsSync(join(dir, "extensions", SHARED))) return dir;
    if (dirname(dir) === dir) return undefined;
  }
}

/** Module name for a file, given its path relative to the extensions folder (e.g. "away/logic.ts"). See the header. */
export function moduleNameOf(relToExtensions) {
  const parts = relToExtensions.replace(/\.ts$/, "").split("/");
  const isShared = parts[0] === SHARED;
  // A file directly in its extension folder (two parts) drops the folder name; deeper files keep every part.
  let segs = isShared ? ["shared", ...parts.slice(1)] : parts.length === 2 ? parts.slice(1) : parts;
  if (segs.length > 1 && segs[segs.length - 1] === "index") segs = segs.slice(0, -1);
  const clean = segs.map((s) => s.toLowerCase().replace(/[^a-z0-9]/g, "_").replace(/^_+/, "")).filter((s) => s !== "");
  let name = clean.join("_");
  if (name === "" || RUST_KEYWORDS.has(name)) name = `${name}_mod`;
  return name;
}

/** Specifiers of one source file: static imports (type-only ones too), re-exports, import("x") and import types. */
function specifiersOf(file, text) {
  const ts = loadTypeScript();
  const sf = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
  const out = [];
  const visit = (node) => {
    if ((ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) && node.moduleSpecifier && ts.isStringLiteral(node.moduleSpecifier)) {
      out.push({ specifier: node.moduleSpecifier.text });
    } else if (ts.isCallExpression(node) && node.expression.kind === ts.SyntaxKind.ImportKeyword && node.arguments[0] && ts.isStringLiteral(node.arguments[0])) {
      out.push({ specifier: node.arguments[0].text });
    } else if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument) && ts.isStringLiteral(node.argument.literal)) {
      out.push({ specifier: node.argument.literal.text });
    }
    ts.forEachChild(node, visit);
  };
  visit(sf);
  return out;
}

/** Why a non-relative or unusable specifier is skipped, or undefined when it is a relative import to follow. */
function skipReasonOf(spec) {
  if (spec.startsWith("node:")) return "node builtin";
  if (spec.startsWith("@earendil-works/")) return "@earendil-works package";
  if (spec.includes("node_modules")) return "node_modules";
  if (!spec.startsWith("./") && !spec.startsWith("../")) return "npm package";
  return undefined;
}

/** The .ts file a relative specifier names, or undefined. Tries the path, then .ts, .js->.ts, and index.ts. */
function resolveRelative(fromAbs, spec) {
  const base = resolve(dirname(fromAbs), spec);
  const candidates = [base, `${base}.ts`, base.endsWith(".js") ? `${base.slice(0, -3)}.ts` : undefined, join(base, "index.ts")];
  for (const c of candidates) {
    if (c && existsSync(c) && statSync(c).isFile()) return c;
  }
  return undefined;
}

const within = (dir, file) => {
  const rel = relative(dir, file);
  return rel !== "" && !rel.startsWith("..") && !rel.startsWith(sep) && !rel.split(sep).includes("node_modules");
};

/**
 * Follows the relative imports of the extension in `extDir`, starting from index.ts.
 * @param {string} extDir the extension folder (e.g. <repo>/extensions/away)
 * @returns {{ext: string, root: string | undefined, entry: string, files: object[], sourceFiles: string[], skippedImports: object[]}}
 *   files: {rel, abs, name, isEntry, text, targets: Map<specifier, rel>} in discovery order; rel is relative to the
 *   extensions folder. skippedImports: {from, specifier, reason}, sorted.
 */
export function resolveModules(extDir) {
  const extAbs = resolve(extDir);
  const ext = basename(extAbs);
  const root = findRepoRoot(extAbs);
  const extensionsDir = root === undefined ? dirname(extAbs) : join(root, "extensions");
  const sharedDir = join(extensionsDir, SHARED);
  const entryAbs = join(extAbs, "index.ts");
  if (!existsSync(entryAbs)) throw new Error(`no index.ts in ${extDir}`);

  const byAbs = new Map();
  const files = [];
  const skippedImports = [];
  const add = (abs) => {
    const rel = relative(extensionsDir, abs).split(sep).join("/");
    const file = {
      rel,
      abs,
      name: abs === entryAbs ? "lib" : moduleNameOf(rel),
      isEntry: abs === entryAbs,
      text: readFileSync(abs, "utf8"),
      targets: new Map(),
    };
    byAbs.set(abs, file);
    files.push(file);
    return file;
  };
  add(entryAbs);
  // Breadth-first over the files found so far (the list grows while it is walked).
  for (let i = 0; i < files.length; i++) {
    const file = files[i];
    const seen = new Set();
    for (const { specifier } of specifiersOf(file.rel, file.text)) {
      if (seen.has(specifier)) continue;
      seen.add(specifier);
      const skip = skipReasonOf(specifier);
      if (skip) {
        skippedImports.push({ from: file.rel, specifier, reason: skip });
        continue;
      }
      const target = resolveRelative(file.abs, specifier);
      if (!target) {
        skippedImports.push({ from: file.rel, specifier, reason: "file not found" });
        continue;
      }
      if (target.endsWith(".test.ts")) {
        skippedImports.push({ from: file.rel, specifier, reason: "test file" });
        continue;
      }
      if (!within(extAbs, target) && !within(sharedDir, target)) {
        skippedImports.push({ from: file.rel, specifier, reason: "outside the extension and _shared" });
        continue;
      }
      let next = byAbs.get(target);
      if (!next) {
        next = add(target);
      }
      file.targets.set(specifier, next.rel);
    }
  }
  // Module names must be unique: a clash gets _2, _3, ... in discovery order.
  // lib.rs is the extension itself, and a src/main.rs would make a program of the crate.
  const used = new Set(["lib", "main"]);
  for (const f of files) {
    if (f.isEntry) continue;
    const base = f.name;
    for (let n = 2; used.has(f.name); n++) f.name = `${base}_${n}`;
    used.add(f.name);
  }
  return {
    ext,
    root,
    entry: "index.ts",
    files,
    sourceFiles: files.map((f) => f.rel).sort(),
    skippedImports: skippedImports.sort((a, b) => (a.from + a.specifier).localeCompare(b.from + b.specifier)),
  };
}

/**
 * Analysis order: every module after the modules it imports (depth first, targets in source order). A cycle is cut
 * where it closes, so a module imported from a cycle is analysed later and its imports of it stay untranslated.
 * @returns {string[]} rel paths, the entry last
 */
export function analysisOrder(graph) {
  const byRel = new Map(graph.files.map((f) => [f.rel, f]));
  const done = new Set();
  const busy = new Set();
  const out = [];
  const visit = (rel) => {
    if (done.has(rel) || busy.has(rel)) return;
    busy.add(rel);
    for (const target of byRel.get(rel).targets.values()) visit(target);
    busy.delete(rel);
    done.add(rel);
    out.push(rel);
  };
  for (const f of graph.files) visit(f.rel);
  return out;
}
