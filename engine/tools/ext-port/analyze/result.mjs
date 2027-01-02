// result.mjs: assembles the analysis result from the context after the translation (the shape port.mjs and
// port-emit.mjs read, and the counts that report.json shows).
import { dotted, walk } from "./ast.mjs";
import { PRIORITY } from "./classify.mjs";

/**
 * @param {object} C the analysis context, after processBlock ran on the module
 * @param {string} text the TypeScript source (for sourceLines)
 */
export function buildResult(C, text) {
  const { ts, sf, handlers, commands, loadLines, moduleTodo, fields, translated, tsEvents, unknownEvents, helperList, totals, todoWritten } = C;

  // Call counts over the whole file, for report.json.
  const piCounts = new Map();
  const ctxCounts = new Map();
  walk(ts, sf, (n) => {
    if (!ts.isCallExpression(n)) return;
    const name = dotted(ts, n.expression);
    if (!name) return;
    if (name.startsWith("pi.")) piCounts.set(name.slice(3), (piCounts.get(name.slice(3)) ?? 0) + 1);
    if (name.startsWith("ctx.")) ctxCounts.set(name.slice(4), (ctxCounts.get(name.slice(4)) ?? 0) + 1);
  });

  const helpers = helperList.filter((r) => r.ok);
  const allLines = [
    ...handlers.flatMap((h) => h.bodyLines),
    ...commands.flatMap((c) => c.bodyLines),
    ...loadLines,
    ...helpers.flatMap((h) => h.lines),
  ];
  const effectsMapped = Object.values(totals.effects).reduce((a, b) => a + b, 0);
  const effectsUnsupported = Object.values(totals.unsupported).reduce((a, b) => a + b, 0);
  return {
    // Module mode (module.mjs): the items in order, the exports for importers, and the imported names per module.
    moduleItems: C.moduleMode ? C.moduleTodo : [],
    moduleExports: C.moduleExports ?? new Map(),
    importedItems: C.importedItems,
    importedTypes: C.importedTypes,
    handlers,
    helpers,
    commands,
    loadLines,
    moduleTodo,
    fields,
    translated,
    piCounts,
    ctxCounts,
    tsEvents: [...tsEvents],
    unknownEvents: [...unknownEvents],
    sourceLines: text.split(/\r?\n/).length,
    needsTruthy: allLines.some((l) => l.includes("truthy(&")),
    needsLength: [...allLines, ...(C.moduleMode ? C.moduleTodo : [])].some((l) => !l.trimStart().startsWith("//") && l.includes("js_length(&")),
    todoWritten,
    counts: {
      mapped: totals.mapped,
      todoStatements: totals.todoStatements,
      effectsMapped,
      effectsUnsupported,
      unsupported: totals.unsupported,
      returnsMapped: totals.returns,
      stateFields: fields.length,
      failClosed: totals.failClosed,
      // Every category, zero entries included: { statements, lines } of the placeholders (classify.mjs).
      todoByCategory: Object.fromEntries(PRIORITY.map((c) => [c, {
        statements: totals.todoCategories[c]?.statements ?? 0,
        lines: totals.todoCategories[c]?.lines ?? 0,
      }])),
      handTodo: Object.entries(totals.todoReasons)
        .map(([reason, v]) => ({ reason, statements: v.statements, lines: v.lines, at: v.at }))
        .sort((a, b) => b.lines - a.lines),
    },
  };
}
