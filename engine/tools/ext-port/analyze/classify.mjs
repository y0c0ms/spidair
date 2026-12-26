// classify.mjs: the category of every TODO(port) placeholder (a statement or declaration the converter did not translate).
//
// Every placeholder line has the form `// TODO(port:<category>): <original line>  -> docs/engine/EXT-PORTING.md#<category>`.
// The category is decided once per untranslated statement (or helper declaration) by the AST of its subtree and the
// analyzer's reason text. Each statement gets ONE category: the first of PRIORITY (below) that one of its features
// matches. Nothing matches: `other`.
//
// Two more rules, for code the analyzer leaves untranslated because of something else (see fallbackOf):
// - A call of an untranslated helper of the same file carries the features of the helper's declaration (depth 3).
// - A statement with no feature of its own takes the category of its reason: a statement dropped after an untranslated
//   exit (`after an untranslated return, throw or await`) takes the category of that exit; dead code after a return,
//   an if/loop/switch/try form that did not translate, and a return in the factory are control-flow; a factory
//   declaration that did not translate is closure-state. Only then `other`.
//
// Features (what the subtree contains):
// - Imports: an import statement has the category of its module only: node:child_process -> child-process;
//   node:fs, node:fs/promises, node:path, node:os -> node-fs-path-os; node:timers -> timers; any other node: built-in
//   or a relative path -> other; a bare package name (npm or Pi, e.g. @earendil-works/pi-tui) -> npm-packages.
// - Identifiers bound by an import (anywhere in the subtree) carry the category of that import's module (node modules
//   as above, a bare package as npm-packages; a pi-tui binding as ui-components; relative paths carry nothing).
// - Identifiers and calls by name: spawn/exec/execFile/... -> child-process; setTimeout/setInterval/... -> timers;
//   readFile/writeFile/homedir/... -> node-fs-path-os. A property name (`x.exec`) is not a call by name. A root name
//   fs, path, os or child_process counts only through its import binding (a local `path` is not the node module).
// - Dotted chains (outermost only): Date.now, performance.now -> timers; JSON.parse/stringify -> json-config;
//   Promise.* -> async-promise; pi.events.* -> pi-events-bus; ctx.ui.custom/setWidget/setHeader/setFooter/
//   setEditorComponent/onTerminalInput -> ui-components; other ctx.* (not ctx.abort, ctx.ui.notify, ctx.ui.setStatus)
//   and ctx.ui dialog members -> ctx-api; other pi.* (not pi.on, pi.sendMessage, pi.sendUserMessage, pi.appendEntry)
//   -> pi-api. The same chain names in the analyzer's reason text (`host API read: ctx.x`, `(pi.sendMessage)`) count too.
// - Regex: a regular expression literal, `new RegExp`, or a string method by name (match, replace, split, padStart,
//   startsWith, includes, trim, ...). Also an identifier `RegExp`. The names are not typed: includes, indexOf and slice
//   also match array calls, so an array call can land here (documented, not guessed).
// - Type: the `any` keyword in a type position (`: any`, `as any`, `Promise<any>`). `AbortSignal.any(...)` is a call,
//   not a type, and does not count.
// - Async: `await`, `for await`, an async function, `new Promise`, `.then/.catch/.finally` calls.
// - Closure state: a `let` statement; a write (assignment, ++, --) or a mutating call (push, set, delete, ...) whose
//   root name is declared outside the subtree (captured state); the analyzer's "reads untranslated state" reason.
// - Control flow: for, for-in, for-of, while, do, switch, try, throw, break, continue, labelled statements, generator
//   functions and yield.
//
// PRIORITY (first match wins; the order is fixed and the tests in test/classify.test.mjs pin it):
//   1. dynamic-import     `await import(...)`, the import() call
//   2. child-process      child_process, spawn, exec, execFile
//   3. node-fs-path-os    node:fs, fs., path., os., homedir, readFile, writeFile
//   4. timers             setTimeout, setInterval, clearTimeout, Date.now
//   5. pi-events-bus      pi.events.*
//   6. ui-components      ctx.ui.custom, setWidget, setHeader, setFooter, setEditorComponent, onTerminalInput
//   7. ctx-api            ctx.* not mapped (sessionManager, modelRegistry, isIdle, ui.select, ...)
//   8. pi-api             pi.* not mapped (registerTool, registerCommand, getAllTools, setModel, ...)
//   9. json-config        JSON.parse/stringify, settings or config files (a `.json` string, readJson)
//  10. regex-string       regex literals, RegExp, string methods
//  11. npm-packages       imports of npm or Pi packages
//  12. untyped-any        `any` type annotations
//  13. async-promise      async/await, Promise chains
//  14. closure-state      mutable state captured in closures or module/factory `let`
//  15. control-flow       loops, try/catch, switch, labelled blocks, generators
//  16. other              anything else
//
// The categories are the fixed slugs below. docs/engine/EXT-PORTING.md has one section per slug.
import { dotted, declaredNames, unwrapNode, walk, isAssignOp, isIncDec } from "./ast.mjs";

export const DOC = "docs/engine/EXT-PORTING.md";

export const PRIORITY = Object.freeze([
  "dynamic-import",
  "child-process",
  "node-fs-path-os",
  "timers",
  "pi-events-bus",
  "ui-components",
  "ctx-api",
  "pi-api",
  "json-config",
  "regex-string",
  "npm-packages",
  "untyped-any",
  "async-promise",
  "closure-state",
  "control-flow",
  "other",
]);

const NODE_MODULE_CATEGORY = new Map([
  ["child_process", "child-process"],
  ["fs", "node-fs-path-os"],
  ["fs/promises", "node-fs-path-os"],
  ["path", "node-fs-path-os"],
  ["os", "node-fs-path-os"],
  ["timers", "timers"],
  ["timers/promises", "timers"],
]);
const CHILD_NAMES = new Set(["spawn", "spawnSync", "exec", "execSync", "execFile", "execFileSync", "fork"]);
const TIMER_NAMES = new Set(["setTimeout", "setInterval", "setImmediate", "clearTimeout", "clearInterval", "clearImmediate"]);
const FS_NAMES = new Set([
  "readFile", "readFileSync", "writeFile", "writeFileSync", "appendFile", "appendFileSync", "mkdir", "mkdirSync",
  "readdir", "readdirSync", "stat", "statSync", "lstatSync", "existsSync", "unlink", "unlinkSync", "rename", "renameSync",
  "rm", "rmSync", "homedir", "tmpdir", "realpathSync", "mkdtemp", "mkdtempSync", "createReadStream", "createWriteStream",
]);
const UI_COMPONENT_MEMBERS = new Set(["custom", "setWidget", "setHeader", "setFooter", "setEditorComponent", "onTerminalInput"]);
const DIALOG_MEMBERS = new Set(["select", "confirm", "input", "editor", "getEditorText"]);
const PI_MAPPED = new Set(["on", "sendMessage", "sendUserMessage", "appendEntry"]);
const CTX_MAPPED = new Set(["abort", "ui.notify", "ui.setStatus"]);
const REGEX_METHODS = new Set([
  "match", "matchAll", "replace", "replaceAll", "split", "padStart", "padEnd", "search", "test", "startsWith",
  "endsWith", "includes", "trim", "trimStart", "trimEnd", "toLowerCase", "toUpperCase", "substring", "substr",
  "charAt", "charCodeAt", "codePointAt", "normalize", "localeCompare", "repeat", "lastIndexOf", "indexOf", "slice",
]);
const MUTATING = new Set(["push", "pop", "shift", "unshift", "splice", "set", "delete", "clear", "add"]);
const FLOW_KINDS = [
  "ForStatement", "ForInStatement", "ForOfStatement", "WhileStatement", "DoStatement", "SwitchStatement",
  "TryStatement", "ThrowStatement", "BreakStatement", "ContinueStatement", "LabeledStatement", "YieldExpression",
];

// One import map per source file (local name -> {spec}), built on first use.
const importMaps = new WeakMap();
function importMapOf(ts, sf) {
  let map = importMaps.get(sf);
  if (map) return map;
  map = new Map();
  for (const st of sf.statements) {
    if (!ts.isImportDeclaration(st) || !ts.isStringLiteral(st.moduleSpecifier)) continue;
    const spec = st.moduleSpecifier.text;
    const clause = st.importClause;
    if (!clause) continue;
    if (clause.name) map.set(clause.name.text, { spec });
    const nb = clause.namedBindings;
    if (nb && ts.isNamespaceImport(nb)) map.set(nb.name.text, { spec });
    if (nb && ts.isNamedImports(nb)) for (const el of nb.elements) map.set(el.name.text, { spec });
  }
  importMaps.set(sf, map);
  return map;
}

/** The category of a module specifier, or undefined when the module carries no category (relative, other built-ins). */
export function moduleCategory(spec) {
  const bare = spec.startsWith("node:") ? spec.slice(5) : spec;
  if (NODE_MODULE_CATEGORY.has(bare)) return NODE_MODULE_CATEGORY.get(bare);
  if (spec.startsWith("node:") || spec.startsWith(".") || spec.startsWith("/")) return undefined;
  return "npm-packages";
}

/** The feature of a dotted chain (`ctx.ui.notify`, `pi.events.emit`), or undefined. */
export function dottedCategory(d) {
  if (d === "Date.now" || d === "performance.now") return "timers";
  if (d === "JSON.parse" || d === "JSON.stringify") return "json-config";
  if (d.startsWith("Promise.")) return "async-promise";
  if (d.startsWith("pi.events.")) return "pi-events-bus";
  if (d.startsWith("pi.")) return PI_MAPPED.has(d.slice(3)) ? undefined : "pi-api";
  if (d.startsWith("ctx.ui.")) {
    const m = d.slice(7).split(".")[0];
    if (UI_COMPONENT_MEMBERS.has(m)) return "ui-components";
    if (DIALOG_MEMBERS.has(m)) return "ctx-api";
    return CTX_MAPPED.has(`ui.${m}`) ? undefined : "ctx-api";
  }
  if (d.startsWith("ctx.")) return CTX_MAPPED.has(d.slice(4)) ? undefined : "ctx-api";
  return undefined;
}

/** The root identifier of a property chain or call chain (`a.b().c` gives a), or undefined. */
function rootName(ts, node) {
  let n = unwrapNode(ts, node);
  while (ts.isPropertyAccessExpression(n) || ts.isElementAccessExpression(n) || ts.isCallExpression(n)) {
    n = unwrapNode(ts, n.expression);
  }
  return ts.isIdentifier(n) ? n.text : undefined;
}

/**
 * The features of an untranslated node: the set of category slugs its subtree (and reason text) matches. Exported for
 * the tests; the category is the first of PRIORITY in this set.
 * @param {object} ts the typescript module
 * @param {object} sf the SourceFile the node belongs to (for the import map)
 * @param {object} node the statement or declaration
 * @param {string} [reason] the analyzer's reason text
 * @returns {Set<string>}
 */
export function featuresOf(ts, sf, node, reason = "", opts = {}) {
  const f = new Set();
  const imports = importMapOf(ts, sf);
  const declared = declaredNames(ts, node);
  const add = (c) => c && f.add(c);
  const depth = opts.depth ?? 0;

  if (ts.isImportDeclaration(node)) {
    add(moduleCategory(node.moduleSpecifier.text));
    return f;
  }

  walk(ts, node, (n) => {
    if (ts.isIdentifier(n)) {
      const isPropName = n.parent && ts.isPropertyAccessExpression(n.parent) && n.parent.name === n;
      const bound = imports.get(n.text);
      if (bound) {
        const cat = moduleCategory(bound.spec);
        if (cat === "npm-packages" && /pi-tui/.test(bound.spec)) add("ui-components");
        else add(cat);
      }
      if (!isPropName) {
        if (CHILD_NAMES.has(n.text)) add("child-process");
        if (FS_NAMES.has(n.text)) add("node-fs-path-os");
        if (TIMER_NAMES.has(n.text)) add("timers");
        if (n.text === "RegExp") add("regex-string");
        if (n.text === "Promise") add("async-promise");
      }
    }
    if (ts.isPropertyAccessExpression(n) && !(n.parent && ts.isPropertyAccessExpression(n.parent) && n.parent.expression === n)) {
      const d = dotted(ts, n);
      if (d) add(dottedCategory(d));
      // Method names: string methods and Promise chains; the call itself is the feature.
      if (REGEX_METHODS.has(n.name.text) && n.parent && ts.isCallExpression(n.parent) && n.parent.expression === n) add("regex-string");
      if (["then", "catch", "finally"].includes(n.name.text) && n.parent && ts.isCallExpression(n.parent) && n.parent.expression === n) add("async-promise");
      if (MUTATING.has(n.name.text) && n.parent && ts.isCallExpression(n.parent) && n.parent.expression === n) {
        const root = rootName(ts, n.expression);
        if (root !== undefined && !declared.has(root) && root !== "pi" && root !== "ctx") add("closure-state");
      }
    }
    if (ts.isCallExpression(n) && n.expression.kind === ts.SyntaxKind.ImportKeyword) add("dynamic-import");
    // A call of a helper that is not translated carries the features of that helper's declaration (a bounded depth).
    if (ts.isCallExpression(n) && ts.isIdentifier(n.expression) && opts.resolve && depth < 3) {
      const decl = opts.resolve(n.expression.text);
      if (decl && decl !== node) for (const c of featuresOf(ts, sf, decl, "", { resolve: opts.resolve, depth: depth + 1 })) add(c);
    }
    if (ts.isRegularExpressionLiteral(n)) add("regex-string");
    if (ts.isNewExpression(n) && ts.isIdentifier(n.expression)) {
      if (n.expression.text === "RegExp") add("regex-string");
      if (n.expression.text === "Promise") add("async-promise");
      if (n.expression.text === "Date") add("timers");
    }
    if (n.kind === ts.SyntaxKind.AnyKeyword) add("untyped-any");
    if (ts.isAwaitExpression(n)) add("async-promise");
    if (ts.isForOfStatement(n) && n.awaitModifier) add("async-promise");
    if ((ts.isFunctionDeclaration(n) || ts.isFunctionExpression(n) || ts.isArrowFunction(n) || ts.isMethodDeclaration(n)) &&
      n.modifiers?.some((m) => m.kind === ts.SyntaxKind.AsyncKeyword)) add("async-promise");
    if ((ts.isFunctionDeclaration(n) || ts.isFunctionExpression(n) || ts.isMethodDeclaration(n)) && n.asteriskToken) add("control-flow");
    if (ts.isStringLiteral(n) || ts.isNoSubstitutionTemplateLiteral(n)) {
      if (/\.json\b/.test(n.text)) add("json-config");
    }
    if (ts.isIdentifier(n) && /^(readJson|writeJson|loadConfig|saveConfig|loadSettings|saveSettings|readSettings|writeSettings)$/.test(n.text)) {
      add("json-config");
    }
    if ((ts.isBinaryExpression(n) && isAssignOp(ts, n.operatorToken.kind)) || isIncDec(ts, n)) {
      const target = ts.isBinaryExpression(n) ? n.left : n.operand;
      const root = rootName(ts, target);
      if (root !== undefined && !declared.has(root)) add("closure-state");
    }
    if (FLOW_KINDS.some((k) => ts.SyntaxKind[k] === n.kind)) add("control-flow");
  });
  if (ts.isVariableStatement(node) && (node.declarationList.flags & ts.NodeFlags.Let) !== 0) add("closure-state");

  // The analyzer's reason text: the same chain names, and the reasons that name a kind of state.
  if (reason) {
    for (const m of reason.matchAll(/\b(?:pi|ctx)\.[A-Za-z_][\w.]*/g)) add(dottedCategory(m[0]));
    if (/^reads untranslated state or binding/.test(reason) || /^local written later/.test(reason)) add("closure-state");
    if (/^subscription not translatable|registerCommand/.test(reason)) add("pi-api");
  }
  return f;
}

/**
 * The fallback category of a node whose subtree and reason name no feature. Only these reasons have one: the
 * statements the analyzer drops or leaves behind because of another statement (`cause`: the category of the exit
 * that was not translated), and the kinds of statement whose form is control flow or closure state.
 */
export function fallbackOf(reason, cause) {
  if (/^after an untranslated return/.test(reason)) return cause;
  if (/^after return, break or continue \(dead code\)/.test(reason)) return "control-flow";
  if (/^(return in factory body|return with a value in a void helper|return without a value in a value helper)/.test(reason)) {
    return "control-flow";
  }
  if (/^if (with an untranslated branch|condition not translatable)/.test(reason)) return "control-flow";
  if (/^(factory-level control flow|loop body|while condition|for-of|break or continue|switch|try )/.test(reason)) {
    return "control-flow";
  }
  if (/^factory declaration not translated/.test(reason)) return "closure-state";
  return undefined;
}

/**
 * The category of an untranslated node: the first of PRIORITY that its features match. When none matches, the
 * fallback of its reason (fallbackOf), else `other`.
 * @param {object} [opts] resolve(name) -> the declaration node of an untranslated helper of that name (or undefined);
 *   cause: the category of the exit that dropped this statement (for fallbackOf)
 * @returns {string} one of PRIORITY
 */
export function categorize(ts, sf, node, reason = "", opts = {}) {
  const f = featuresOf(ts, sf, node, reason, opts);
  return PRIORITY.find((c) => f.has(c)) ?? fallbackOf(reason, opts.cause) ?? "other";
}

/** Whether a line is a categorized placeholder: `// TODO(port:<category>): ...  -> docs/engine/EXT-PORTING.md#<category>`. */
export function isCategorizedTodo(line) {
  const m = /^\s*\/\/ TODO\(port:([a-z-]+)\): .*  -> docs\/engine\/EXT-PORTING\.md#([a-z-]+)$/.exec(line);
  return m !== null && m[1] === m[2] && PRIORITY.includes(m[1]);
}

/** The placeholder line for one source line of an untranslated statement. */
export function todoMarker(category, sourceLine) {
  return `// TODO(port:${category}): ${sourceLine}  -> ${DOC}#${category}`;
}
