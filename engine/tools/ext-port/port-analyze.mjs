// port-analyze.mjs: translates one TypeScript extension entry file for port.mjs.
//
// The factory (the function that calls pi.on) and module level are scanned first. Their `let` and `const` declarations
// that are translatable become fields of the generated struct (port-state.mjs has the shapes). Then, in source order:
// - pi.on("<event>", fn) with a literal name from the spidair EventName list becomes a Rust handler method.
// - pi.registerCommand(name, {handler}) at factory level becomes a load-time effect plus a command handler.
// - Other factory statements that are calls become load-time effects (load() pushes them once, the replay gives them
//   to the first line). Module-level statements that are not handlers are TODO(port).
//
// Handler bodies are translated statement by statement. Each statement is either translated or TODO(port) on its own.
// The rules:
// - `if (cond) {A} else {B}` becomes a Rust `if` when cond is translatable and both branches have no TODO.
// - Translatable values: literals, module-level literal consts (inlined), handler locals, payload fields (`event.x`,
//   destructured payload names), factory fields (`self.x`), `length`/`size` of array and collection fields, Map/Set
//   `has` and Map `get` (value maps only), `!`, `&&`, `||`, comparisons, and `+` between strings.
// - Statements: assignments and `++`/`--` to scalar fields; `set`/`delete`/`clear`/`add`/`push` on collection fields.
// - Effects (cx.effects.push): ctx.ui.notify, ctx.ui.setStatus, ctx.ui.setWidget (non-factory lines), ctx.abort(),
//   pi.sendMessage, pi.sendUserMessage, pi.appendEntry, pi.events.emit, pi.registerTool (name only; the tool body is
//   TODO). Calls with no spidair counterpart (pi.events.on/off, other pi.* and ctx.* members, statement level) become
//   Effect::Unsupported with the detail string the Node replay records.
// - Dropped exit: a TODO statement whose text contains return, throw or await makes every LATER statement of the same
//   block TODO too.
// - A handler may be a function given by name. A pi.on("tool_call") that is not translated becomes a handler that blocks
//   every call. The condition or loop around a pi.on is a TODO: its handlers are registered without it.
// - Fail-closed: in a tool_call handler, a dropped exit emits `return {block: true, reason: "ext-port: untranslated
//   guard in <ext>"}` at that point, with a TODO(port) marker, and is listed in `failClosed`.
// - Writes: a field written by a TODO statement (or inside an opaque callback) is unavailable everywhere. The whole
//   analysis is run again until no new field is excluded (analyzeSource).
// - Ternaries inside effect arguments are not translated yet (part 2).
import { loadTypeScript } from "./load-ts.mjs";
import { buildResult } from "./analyze/result.mjs";
import { ZERO } from "./analyze/stats.mjs";
import { Scope } from "./analyze/scope.mjs";
import { scanFile } from "./analyze/scan.mjs";
import { MAPPED_CTX, MAPPED_PI } from "./analyze/constants.mjs";
import { installLiterals } from "./analyze/literals.mjs";
import { installExpressions } from "./analyze/expressions.mjs";
import { installCalls } from "./analyze/calls.mjs";
import { installEffects } from "./analyze/effects.mjs";
import { installStatements } from "./analyze/statements.mjs";
import { installControl } from "./analyze/control.mjs";
import { installTodo } from "./analyze/todo.mjs";
import { installState } from "./analyze/state.mjs";
import { installHelpers } from "./analyze/helpers.mjs";
import { installHandlers } from "./analyze/handlers.mjs";
import { installModule } from "./analyze/module.mjs";
import { installTypes } from "./analyze/types.mjs";

export { MAPPED_CTX, MAPPED_PI };

/**
 * Analyzes one entry file. Runs the analysis again while a field written by untranslated code must be excluded.
 * @param {string} text TypeScript source
 * @param {{fileName?: string, ext?: string, events: Map<string, string>}} options `events` maps wire names to EventName
 *   variants; `ext` names the extension in the fail-closed reason
 */
export function analyzeSource(text, options) {
  const excluded = new Set();
  for (;;) {
    // Every pass but the last adds a name of the file, so this ends. A result before the last one is not usable: a guard in
    // it reads a field that untranslated code writes.
    const result = analyzeOnce(text, { ...options, excluded });
    const more = [...result.todoWritten].filter((name) => !excluded.has(name));
    if (more.length === 0) return result;
    for (const name of more) excluded.add(name);
  }
}

/** One analysis pass. The modules of analyze/ share the context C (see analyze/context.mjs). */
function analyzeOnce(text, { fileName = "index.ts", ext = "ext", events, excluded, moduleMode = false, moduleName = "lib", importTarget = () => undefined }) {
  const ts = loadTypeScript();
  const sf = ts.createSourceFile(fileName, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
  const lineOf = (node) => sf.getLineAndCharacterOfPosition(node.getStart(sf)).line + 1;
  const stmtLines = (node) =>
    sf.text
      .slice(node.getStart(sf), node.end)
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter((l) => l.length > 0);

  const C = {
    ts,
    sf,
    ext,
    events,
    excluded,
    lineOf,
    stmtLines,
    ...scanFile(ts, sf, excluded),
    // Closure state: fields of the struct. `fields` is what the emitter declares; `usedFields` keeps Rust names unique.
    fields: [],
    usedFields: new Set(),
    helperList: [],
    handlers: [],
    commands: [],
    loadLines: [],
    // In module mode this list is the module's items, in order (module.mjs); otherwise the untranslated header lines.
    moduleTodo: [],
    moduleMode,
    fileName,
    moduleName, // the Rust module name of the file (module mode; types.mjs names the types it defines with it)
    importTarget,
    importedItems: new Map(),
    unknownEvents: new Set(),
    tsEvents: new Set(),
    totals: ZERO(),
    translated: { on: 0 },
  };
  C.count = (api, n) => {
    C.translated[api] = (C.translated[api] ?? 0) + n;
  };
  Object.assign(
    C,
    installLiterals(C),
    installExpressions(C),
    installCalls(C),
    installEffects(C),
    installStatements(C),
    installControl(C),
    installTodo(C),
    installState(C),
    installHelpers(C),
    installHandlers(C),
    installModule(C),
    installTypes(C),
  );

  if (moduleMode) C.processModule(sf.statements, new Scope(null));
  else C.processBlock(sf.statements, new Scope(null), true);
  return buildResult(C, text);
}
