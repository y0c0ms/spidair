// todo.mjs: TODO(port) lines for untranslated statements, and the reason each one gives (the report counts them).
import { dotted, declaredNames, unwrapNode, walk } from "./ast.mjs";
import { DIALOG_MEMBERS, MAPPED_CTX, MAPPED_PI } from "./constants.mjs";
import { UNAVAILABLE } from "./scope.mjs";
import { statsOf } from "./stats.mjs";
import { categorize, todoMarker } from "./classify.mjs";

/** Installs the TODO builders into the analysis context C. Returns the functions. */
export function installTodo(C) {
  const { ts, lineOf, stmtLines, noteWrites } = C;
  const unwrap = (n) => unwrapNode(ts, n);

  /** The reason of an untranslated statement, from what it contains. */
  const autoReason = (node, scope) => {
    const hostReads = [];
    const specials = [];
    const names = new Set();
    let call = false;
    walk(ts, node, (n) => {
      if (ts.isIdentifier(n)) {
        const e = scope.get(n.text);
        if (e?.kind === "unavailable") {
          if (e.reason) specials.push(e.reason);
          else names.add(n.text);
        }
      }
      if (ts.isCallExpression(n)) {
        call = true;
        const callee = unwrap(n.expression);
        const e = ts.isIdentifier(callee) ? scope.get(callee.text) : undefined;
        if (e?.kind === "helper") {
          specials.push(e.rec.state === "busy"
            ? `recursive call, not translated: ${callee.text}`
            : `call of a helper that is not translated: ${callee.text}`);
        }
      }
      // The outermost property chain only (ctx.ui.notify, not ctx.ui).
      if (ts.isPropertyAccessExpression(n) && !(n.parent && ts.isPropertyAccessExpression(n.parent) && n.parent.expression === n)) {
        const d = dotted(ts, n);
        if (!d) return;
        const root = d.split(".")[0];
        const e = scope.get(root);
        if (e?.kind === "ctx") {
          const rest = d.slice(root.length + 1);
          if (MAPPED_CTX.has(rest)) return;
          if (rest.startsWith("ui.") && DIALOG_MEMBERS.has(rest.slice(3))) {
            hostReads.push(`dialog: ctx.${rest} waits for a user answer (the host has no dialog answer yet)`);
          } else hostReads.push(`host API read: ctx.${rest}`);
        } else if (root === "pi" && (!e || e.kind === "pi") && d.length > 3 && !MAPPED_PI.has(d.slice(3))) {
          hostReads.push(`host API read: pi.${d.slice(3)}`);
        }
      }
    });
    if (hostReads.length) return hostReads[0];
    if (specials.length) return specials[0];
    if (names.size) return `reads untranslated state or binding: ${[...names].sort().join(", ")}`;
    if (call) return "call not mapped";
    return "statement form not translated";
  };

  /** The autoReason of an expression when it names a host read, a dialog, an import, a clock or a helper; else the fallback. */
  const specificReason = (node, scope, fallback) => {
    const why = autoReason(node, scope);
    return why === "statement form not translated" || why === "call not mapped" ? fallback : why;
  };

  /** The helper declaration a call names when that helper is not translated (for the category of the call). */
  const helperResolver = (scope) => (name) => {
    const e = scope?.get(name);
    return e?.kind === "helper" ? e.rec.declNode : undefined;
  };

  /** The category of an untranslated node (classify.mjs). `cause`: the category of the exit that dropped it. */
  const categoryOf = (node, why, scope, cause) =>
    categorize(ts, C.sf, node, why, { resolve: helperResolver(scope), cause });

  /**
   * The placeholder lines of one untranslated node: one marker per source line, all with the node's category. The
   * stats carry the reason (report handTodo) and the category (report todoByCategory).
   */
  const placeholder = (node, why, scope, cause) => {
    const category = categoryOf(node, why, scope, cause);
    const ls = stmtLines(node);
    return {
      category,
      lines: ls.map((l) => todoMarker(category, l)),
      stats: statsOf({
        todoStatements: 1,
        todoLines: ls.length,
        todoReasons: { [why]: { statements: 1, lines: ls.length, at: [lineOf(node)] } },
        todoCategories: { [category]: { statements: 1, lines: ls.length } },
      }),
    };
  };

  /** One TODO(port) line: the first line of a statement whose inside is translated (the condition around a handler). */
  const headTodo = (node, why, scope) => {
    const category = categoryOf(node, why, scope);
    return {
      lines: [todoMarker(category, stmtLines(node)[0])],
      stats: statsOf({
        todoStatements: 1,
        todoLines: 1,
        todoReasons: { [why]: { statements: 1, lines: 1, at: [lineOf(node)] } },
        todoCategories: { [category]: { statements: 1, lines: 1 } },
      }),
    };
  };

  /** TODO(port) lines for a node (a helper declaration kept as TODO). Nothing is declared or written here. */
  const todoLinesOf = (node, why) => placeholder(node, why);

  /** The category marker for the fail-closed guard of a tool_call handler (one line; counted as one line). */
  const failClosedMarker = (node, scope) => {
    const category = categoryOf(node, undefined, scope);
    return {
      category,
      line: todoMarker(category, "fail-closed: the untranslated guard above decides this call; every call is blocked until it is translated."),
      stats: statsOf({ todoCategories: { [category]: { statements: 0, lines: 1 } } }),
    };
  };

  /** A statement that is not translated: TODO comments (the first carries the reason); its names become unavailable. */
  const todoStmt = (node, scope, reason, opts = {}) => {
    const why = reason ?? autoReason(node, scope);
    for (const n of declaredNames(ts, node)) scope.set(n, UNAVAILABLE);
    noteWrites(node);
    return { ...placeholder(node, why, scope, opts.cause), done: false };
  };

  return { specificReason, headTodo, todoLinesOf, todoStmt, failClosedMarker, categoryOf };
}
