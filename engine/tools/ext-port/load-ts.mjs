// Loads the TypeScript compiler API for the ext-port tooling (replay-node.mjs, port.mjs).
//
// Resolution order for `loadTypeScript()`:
//   1. env SPIDAIR_TS_PATH (a package directory or a file that `require` can load)
//   2. `typescript` resolved from this directory (engine/tools/ext-port/node_modules, see package.json)
//   3. the pnpm store copy: ~/.local/share/pnpm/store/v11/links/@/typescript/6.0.3/<hash>/node_modules/typescript
//
// Dev tooling only; nothing here is part of the engine runtime.

import { createRequire } from "node:module";
import { existsSync, readdirSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const here = fileURLToPath(new URL(".", import.meta.url));
const require = createRequire(import.meta.url);

/** Candidate pnpm store locations for typescript 6.0.3, newest hash directory first. */
function pnpmStoreCandidates() {
  const base = join(homedir(), ".local/share/pnpm/store/v11/links/@/typescript/6.0.3");
  if (!existsSync(base)) return [];
  return readdirSync(base)
    .map((hash) => join(base, hash, "node_modules/typescript"))
    .filter((dir) => existsSync(join(dir, "package.json")));
}

/** Tries to load typescript from `spec`, returning undefined on failure. */
function tryLoad(spec, label, errors) {
  try {
    return require(spec);
  } catch (error) {
    errors.push(`${label}: ${error.message.split("\n")[0]}`);
    return undefined;
  }
}

let cached;

/** Returns the typescript module (the compiler API). Throws with every tried location when none loads. */
export function loadTypeScript() {
  if (cached) return cached;
  const errors = [];
  const env = process.env.SPIDAIR_TS_PATH;
  if (env) {
    const mod = tryLoad(env, `SPIDAIR_TS_PATH=${env}`, errors);
    if (mod) return (cached = mod);
  }
  const local = tryLoad("typescript", `${here}node_modules (local install)`, errors);
  if (local) return (cached = local);
  for (const dir of pnpmStoreCandidates()) {
    const mod = tryLoad(dir, `pnpm store ${dir}`, errors);
    if (mod) return (cached = mod);
  }
  throw new Error(`typescript not found. Tried:\n  ${errors.join("\n  ")}\nRun: npm install --prefix engine/tools/ext-port`);
}

/**
 * Transpiles TypeScript source to JavaScript (ES2022 ESM). Types are erased; `import type` is dropped.
 * @param {string} source TypeScript source text
 * @param {string} [fileName] file name used for diagnostics
 * @returns {string} JavaScript source
 */
export function transpileTs(source, fileName = "module.ts") {
  const ts = loadTypeScript();
  const result = ts.transpileModule(source, {
    fileName,
    reportDiagnostics: false,
    compilerOptions: {
      module: ts.ModuleKind.ESNext,
      target: ts.ScriptTarget.ES2022,
      verbatimModuleSyntax: false,
      removeComments: false,
    },
  });
  return result.outputText;
}
