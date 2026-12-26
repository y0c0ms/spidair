// statements.mjs: statement lists. Each statement is translated or TODO on its own; a block keeps order, drops code
// after an exit, and carries the value of a handler (tail position). Control flow is in control.mjs.
import { dotted, isUndefinedIdentNode, unwrapAwaitNode, unwrapNode } from "./ast.mjs";
import { EXIT_WORD } from "./constants.mjs";
import { copyKind } from "./scope.mjs";
import { ZERO, mergeInto, statsOf } from "./stats.mjs";
import { bare, ownedStr, rsStr } from "../port-state.mjs";
import { late } from "./context.mjs";

/** Installs the statement translators into the analysis context C. Returns the functions. */
export function installStatements(C) {
  const { ts, sf, ext, lineOf, stmtLines, rustName, written } = C;
  const { valueOf, todoStmt, specificReason, strArg, resolve, statementCode, registerCommandStmt, failClosedMarker, categoryOf } = late(C, [
    "valueOf", "todoStmt", "specificReason", "strArg", "resolve", "statementCode", "registerCommandStmt", "failClosedMarker", "categoryOf",
  ]);
  const { translateIf, translateForOf, translateWhile, translateJump, translateSwitch, translateTry } = late(C, [
    "translateIf", "translateForOf", "translateWhile", "translateJump", "translateSwitch", "translateTry",
  ]);
  const { helperReturn, callsExiting } = late(C, ["helperReturn", "callsExiting"]);
  const unwrap = (n) => unwrapNode(ts, n);
  const unwrapAwait = (n) => unwrapAwaitNode(ts, n);
  const isUndefinedIdent = (n) => isUndefinedIdentNode(ts, n);

  /** The Rust value of a `return` argument (undefined for a bare return), or null when not translatable. */
  const returnValue = (expr, scope, event) => {
    if (!expr || isUndefinedIdent(expr)) return "Value::Null";
    const m = unwrap(expr);
    if (ts.isObjectLiteralExpression(m)) return event === "tool_call" ? blockReturn(m, scope) : null;
    const v = valueOf(expr, scope);
    if (!v) return null;
    if (v.kind === "value") return v.place ? `${v.code}.clone()` : v.code;
    return `serde_json::json!(${v.code})`;
  };

  /** `return {block: true, reason}` for tool_call, as json!. Returns Rust code or null. */
  const blockReturn = (obj, scope) => {
    let hasBlock = false;
    let reasonNode;
    for (const p of obj.properties) {
      if (!ts.isPropertyAssignment(p) || !(ts.isIdentifier(p.name) || ts.isStringLiteral(p.name))) return null;
      const key = p.name.text;
      if (key === "block") {
        if (resolve(p.initializer) !== true) return null;
        hasBlock = true;
      } else if (key === "reason") reasonNode = p.initializer;
      else return null;
    }
    if (!hasBlock || reasonNode === undefined) return null;
    const reason = strArg(reasonNode, scope);
    if (reason === null) return null;
    return `serde_json::json!({"block": true, "reason": ${reason}})`;
  };

  /** `const x = <expr>` / `let x = <expr>` inside a handler (a `let` that is written anywhere is not translated). */
  const translateVar = (stmt, scope) => {
    const list = stmt.declarationList;
    const isConst = (list.flags & ts.NodeFlags.Const) !== 0;
    const isLet = (list.flags & ts.NodeFlags.Let) !== 0;
    const d = list.declarations;
    if (d.length !== 1 || !ts.isIdentifier(d[0].name) || !d[0].initializer || (!isConst && !isLet)) {
      return todoStmt(stmt, scope, "declaration form not translated");
    }
    const name = d[0].name.text;
    const rust = rustName(name);
    if (!rust) return todoStmt(stmt, scope, "binding name not translatable");
    if (isLet && written.has(name)) return todoStmt(stmt, scope, "local written later (not translated)");
    const v = valueOf(d[0].initializer, scope);
    if (!v) return todoStmt(stmt, scope, specificReason(d[0].initializer, scope, "local value not translatable"));
    let code;
    if (v.kind === "str") code = ownedStr(v.code);
    else code = v.place ? `${v.code}.clone()` : v.code;
    const place = !copyKind(v.kind);
    scope.set(name, v.struct ? { kind: "let", rust, vkind: v.kind, place, struct: v.struct } : { kind: "let", rust, vkind: v.kind, place });
    return { lines: [`let ${rust} = ${bare(code)};`], stats: statsOf({ mapped: 1 }), done: false };
  };

  /** An expression statement. */
  const expressionStatement = (stmt, scope, opts) => {
    const expr = unwrapAwait(stmt.expression);
    const call = ts.isCallExpression(expr) ? expr : undefined;
    if (call && dotted(ts, call.expression) === "pi.registerCommand") {
      if (!opts.factory) return todoStmt(stmt, scope, "registerCommand inside a handler (not translated)");
      const r = registerCommandStmt(stmt, scope);
      return r ?? todoStmt(stmt, scope, "registerCommand arguments not translatable");
    }
    const r = statementCode(expr, scope, opts);
    if (!r) {
      const name = call ? dotted(ts, call.expression) : undefined;
      const mapped = name !== undefined && (name.startsWith("pi.") || name.startsWith("ctx."));
      return todoStmt(stmt, scope, mapped ? `effect arguments not translatable (${name})` : undefined);
    }
    let stats = statsOf({ mapped: 1 });
    if (r.api) stats = statsOf({ mapped: 1, effects: { [r.api]: 1 } });
    if (r.detail) stats = statsOf({ mapped: 1, unsupported: { [r.detail]: 1 } });
    const lines = [r.code];
    if (r.partial) {
      const t = todoStmt(stmt, scope, r.partial);
      lines.push(...t.lines);
      mergeInto(stats, t.stats);
    }
    return { lines, stats, done: false };
  };

  const translateStatementBase = (stmt, scope, opts) => {
    if (ts.isReturnStatement(stmt)) {
      if (opts.event === "load") return todoStmt(stmt, scope, "return in factory body (not translated)");
      const code = returnValue(stmt.expression, scope, opts.event);
      if (code === null) return todoStmt(stmt, scope, "return value not translatable");
      const stats = statsOf({ mapped: 1, returns: 1 });
      return opts.tail
        ? { lines: [bare(code)], stats, done: true }
        : { lines: [`return ${bare(code)};`], stats, done: true };
    }
    if (ts.isExpressionStatement(stmt)) return expressionStatement(stmt, scope, opts);
    if (ts.isVariableStatement(stmt)) {
      return opts.event === "load" ? todoStmt(stmt, scope, "factory declaration not translated") : translateVar(stmt, scope);
    }
    if (ts.isIfStatement(stmt)) return translateIf(stmt, scope, opts);
    if (ts.isEmptyStatement(stmt)) return { lines: [], stats: ZERO(), done: false };
    return todoStmt(stmt, scope);
  };

  /** One statement: the control flow of part 2 first, then the base forms. */
  const translateStatement = (stmt, scope, opts) => {
    if (ts.isReturnStatement(stmt) && opts.event === "helper") return helperReturn(stmt, scope, opts);
    const flow = ts.isForOfStatement(stmt) || ts.isWhileStatement(stmt) || ts.isBreakStatement(stmt) ||
      ts.isContinueStatement(stmt) || ts.isSwitchStatement(stmt) || ts.isTryStatement(stmt);
    if (flow && opts.event === "load") return todoStmt(stmt, scope, "factory-level control flow (not translated)");
    if (ts.isForOfStatement(stmt)) return translateForOf(stmt, scope, opts);
    if (ts.isWhileStatement(stmt)) return translateWhile(stmt, scope, opts);
    if (ts.isBreakStatement(stmt) || ts.isContinueStatement(stmt)) return translateJump(stmt, scope, opts);
    if (ts.isSwitchStatement(stmt)) return translateSwitch(stmt, scope, opts);
    if (ts.isTryStatement(stmt)) return translateTry(stmt, scope, opts);
    return translateStatementBase(stmt, scope, opts);
  };

  /**
   * Fail-closed: `node` would have decided the tool call and was not translated, so the call is blocked. The lines end in
   * the block as the handler's value (`tail`) or as a return; the stats list it as a safety item.
   */
  const failClosed = (node, scope, tail) => {
    const block = `serde_json::json!({"block": true, "reason": ${rsStr(`ext-port: untranslated guard in ${ext}`)}})`;
    const marker = failClosedMarker(node, scope);
    const stats = statsOf({ failClosed: [{ event: "tool_call", line: lineOf(node), text: stmtLines(node)[0] }] });
    return { lines: [marker.line, tail ? block : `return ${block};`], stats: mergeInto(stats, marker.stats) };
  };

  /**
   * Translates a statement list in order. `tail` means the list is the value of a handler (or of a branch of a tail
   * if): its last value is a Rust expression without `;`. A statement that returns early is re-translated in tail
   * mode when it is not the last one, so no `return` ends a block (clippy needless_return).
   */
  const translateBlock = (stmts, scope, opts) => {
    const out = { lines: [], stats: ZERO(), done: false, dropped: false, dropCategory: undefined };
    stmts.forEach((stmt, i) => {
      const last = i === stmts.length - 1;
      if (out.done || out.dropped) {
        const r = todoStmt(stmt, scope, out.done ? "after return, break or continue (dead code)" : "after an untranslated return, throw or await", { cause: out.dropCategory });
        out.lines.push(...r.lines);
        mergeInto(out.stats, r.stats);
        return;
      }
      let r = translateStatement(stmt, scope, { ...opts, tail: opts.tail && last });
      if (opts.tail && !last && r.done) r = translateStatement(stmt, scope, { ...opts, tail: true });
      const exits = r.stats.todoStatements > 0 && (EXIT_WORD.test(stmt.getText(sf)) || callsExiting(stmt, scope));
      if (opts.event === "tool_call" && exits) {
        // Later statements are dead (TODO comments), so in tail position the block value is the last code line.
        const guard = failClosed(stmt, scope, opts.tail);
        r = { lines: [...r.lines, ...guard.lines], stats: mergeInto(guard.stats, r.stats), done: true };
      }
      out.lines.push(...r.lines);
      mergeInto(out.stats, r.stats);
      out.done = r.done;
      if (r.stats.todoStatements > 0 && exits) {
        out.dropped = true;
        out.dropCategory = categoryOf(stmt, undefined, scope);
      }
    });
    if (opts.tail && !out.done && !opts.helper) out.lines.push("Value::Null");
    return out;
  };

  return { returnValue, translateStatement, translateBlock, failClosed };
}
