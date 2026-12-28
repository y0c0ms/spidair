// control.mjs: control flow statements. if/else as a Rust if, for-of over an array field or a payload array, while,
// break and continue, switch on a string or boolean as a match, and try/catch with a translated body.
import { blockStmts, dotted, unwrapNode, walk } from "./ast.mjs";
import { Scope, isField, copyKind } from "./scope.mjs";
import { ZERO, mergeInto, statsOf } from "./stats.mjs";
import { indent } from "./rust-text.mjs";
import { late } from "./context.mjs";
import { recv, rsStr } from "../port-state.mjs";

/** Installs the control flow translators into the analysis context C. Returns the functions. */
export function installControl(C) {
  const { ts, rustName, written, stmtLines } = C;
  const { condCode, valueOf, resolve, todoStmt, specificReason, translateBlock } = late(C, [
    "condCode", "valueOf", "resolve", "todoStmt", "specificReason", "translateBlock",
  ]);
  const unwrap = (n) => unwrapNode(ts, n);

  /** An if statement: a Rust if when the condition and both branches translate, else one TODO. */
  const translateIf = (stmt, scope, opts) => {
    const c = condCode(stmt.expression, scope);
    if (c === null) return todoStmt(stmt, scope, specificReason(stmt.expression, scope, "if condition not translatable"));
    const hasElse = stmt.elseStatement !== undefined;
    const tailIf = opts.tail && hasElse;
    const inner = { ...opts, factory: false };
    const thenR = translateBlock(blockStmts(ts, stmt.thenStatement), new Scope(scope), { ...inner, tail: tailIf });
    const elseR = hasElse
      ? translateBlock(blockStmts(ts, stmt.elseStatement), new Scope(scope), { ...inner, tail: tailIf })
      : null;
    if (thenR.stats.todoStatements > 0 || (elseR && elseR.stats.todoStatements > 0)) {
      return todoStmt(stmt, scope, "if with an untranslated branch");
    }
    const lines = [`if ${c} {`, ...indent(thenR.lines)];
    if (elseR) {
      const elseNode = stmt.elseStatement;
      const mergeable = ts.isIfStatement(elseNode) && elseNode.elseStatement !== undefined &&
        elseR.lines[0]?.startsWith("if ") &&
        elseR.lines.filter((l) => !l.startsWith(" ")).every((l) => /^(if |\} else |\})/.test(l));
      if (mergeable) lines.push(`} else ${elseR.lines[0]}`, ...elseR.lines.slice(1));
      else lines.push("} else {", ...indent(elseR.lines), "}");
    } else lines.push("}");
    const stats = statsOf({ mapped: 1 });
    mergeInto(stats, thenR.stats);
    mergeInto(stats, elseR?.stats);
    const done = tailIf ? true : elseR ? thenR.done && elseR.done : false;
    return { lines, stats, done };
  };

  /** `for (const x of arr)` over an array field or a payload array, with a translated body. No break in a TODO body. */
  const translateForOf = (stmt, scope, opts) => {
    const init = stmt.initializer;
    if (stmt.awaitModifier || !ts.isVariableDeclarationList(init) || init.declarations.length !== 1 || !ts.isIdentifier(init.declarations[0].name)) {
      return todoStmt(stmt, scope, "for-of form not translated");
    }
    const name = init.declarations[0].name.text;
    const it = unwrap(stmt.expression);
    let iter = null;
    let kind = null;
    if (ts.isIdentifier(it) && isField(scope.get(it.text)) && scope.get(it.text).coll === "array") {
      const e = scope.get(it.text);
      iter = `self.${e.rust}.clone()`;
      kind = e.vt;
    } else {
      const v = valueOf(stmt.expression, scope);
      if (v?.kind === "value") {
        iter = `${recv(v.code)}.as_array().cloned().unwrap_or_default()`;
        kind = "value";
      }
    }
    const rust = rustName(name);
    if (iter === null || !rust || written.has(name)) return todoStmt(stmt, scope, "for-of over a value or name not translated");
    const inner = new Scope(scope);
    inner.set(name, { kind: "let", rust, vkind: kind, place: !copyKind(kind) });
    const body = translateBlock(blockStmts(ts, stmt.statement), inner, { ...opts, tail: false, inLoop: true, brk: "loop" });
    if (body.stats.todoStatements > 0) return todoStmt(stmt, scope, "loop body not translated");
    const loopVar = new RegExp(`\\b${rust}\\b`).test(body.lines.join("\n")) ? rust : `_${rust}`;
    return { lines: [`for ${loopVar} in ${iter} {`, ...indent(body.lines), "}"], stats: mergeInto(statsOf({ mapped: 1 }), body.stats), done: false };
  };

  /** `while (cond) { body }` with a translated condition and body. */
  const translateWhile = (stmt, scope, opts) => {
    const c = condCode(stmt.expression, scope);
    if (c === null) return todoStmt(stmt, scope, "while condition not translatable");
    const body = translateBlock(blockStmts(ts, stmt.statement), new Scope(scope), { ...opts, tail: false, inLoop: true, brk: "loop" });
    if (body.stats.todoStatements > 0) return todoStmt(stmt, scope, "loop body not translated");
    return { lines: [`while ${c} {`, ...indent(body.lines), "}"], stats: mergeInto(statsOf({ mapped: 1 }), body.stats), done: false };
  };

  /** break / continue, unlabelled, inside a translated loop. A break in a switch is the switch's own (see translateSwitch). */
  const translateJump = (stmt, scope, opts) => {
    const isBreak = ts.isBreakStatement(stmt);
    if (stmt.label || (isBreak ? opts.brk !== "loop" : !opts.inLoop)) {
      return todoStmt(stmt, scope, "break or continue outside a translated loop");
    }
    return { lines: [isBreak ? "break;" : "continue;"], stats: statsOf({ mapped: 1 }), done: true };
  };

  /**
   * switch on a string or boolean with literal cases, as a match. Each case ends with break, return, continue or throw
   * (no fallthrough). A helper that returns a value needs a default case.
   */
  const translateSwitch = (stmt, scope, opts) => {
    const disc = valueOf(stmt.expression, scope);
    if (!disc || (disc.kind !== "str" && disc.kind !== "bool")) {
      return todoStmt(stmt, scope, "switch on a value not translatable (only string or boolean)");
    }
    const clauses = stmt.caseBlock.clauses;
    const groups = [];
    let labels = [];
    for (let i = 0; i < clauses.length; i++) {
      const c = clauses[i];
      if (ts.isDefaultClause(c)) labels.push(null);
      else {
        const lit = resolve(c.expression);
        if (disc.kind === "str" && typeof lit === "string") labels.push(rsStr(lit));
        else if (disc.kind === "bool" && typeof lit === "boolean") labels.push(String(lit));
        else return todoStmt(stmt, scope, "switch case not translatable");
      }
      if (c.statements.length > 0 || i === clauses.length - 1) {
        groups.push({ labels, stmts: [...c.statements] });
        labels = [];
      }
    }
    const last = groups.length - 1;
    const arms = [];
    let allDone = true;
    let hasDefault = false;
    const stats = ZERO();
    for (let g = 0; g < groups.length; g++) {
      const { labels: ls, stmts } = groups[g];
      const end = stmts[stmts.length - 1];
      const endsWithBreak = end !== undefined && ts.isBreakStatement(end) && !end.label;
      const endsJump = end !== undefined && (ts.isReturnStatement(end) || ts.isContinueStatement(end) || ts.isThrowStatement(end));
      if (g < last && !endsWithBreak && !endsJump) return todoStmt(stmt, scope, "switch fallthrough (not translated)");
      const body = endsWithBreak ? stmts.slice(0, -1) : stmts;
      const isDefault = ls.includes(null);
      hasDefault = hasDefault || isDefault;
      const r = translateBlock(body, new Scope(scope), { ...opts, brk: "switch", tail: opts.tail });
      if (r.stats.todoStatements > 0) return todoStmt(stmt, scope, "switch case body not translated");
      allDone = allDone && r.done;
      arms.push({ pats: ls.filter((x) => x !== null), isDefault, lines: r.lines });
      mergeInto(stats, r.stats);
    }
    const valueHelper = opts.helper && opts.ret !== "void";
    if (valueHelper && (!hasDefault || !allDone)) return todoStmt(stmt, scope, "switch in a value helper must return on every path");
    const scrut = disc.kind === "str" ? (disc.lit !== undefined ? rsStr(disc.lit) : `&*${recv(disc.code)}`) : disc.code;
    const lines = [`match ${scrut} {`];
    // Rust takes the first arm that matches, so the default goes last (no case falls through: checked above).
    for (const arm of [...arms.filter((a) => !a.isDefault), ...arms.filter((a) => a.isDefault)]) {
      const pat = arm.isDefault ? "_" : arm.pats.join(" | ");
      lines.push(`    ${pat} => {`, ...indent(indent(arm.lines)), "    },");
    }
    if (!hasDefault) lines.push(opts.tail && !opts.helper ? "    _ => Value::Null," : "    _ => {}");
    lines.push("}");
    return { lines, stats: mergeInto(statsOf({ mapped: 1 }), stats), done: opts.tail ? true : hasDefault && allDone };
  };

  // Names whose members exist: a read below them does not throw.
  const PRESENT = new Set(["pi", "Math", "JSON", "Number", "String", "Object", "Array", "Date"]);
  /** Whether running `node` may throw in TypeScript: a member read on a value that may be missing, or a helper call. */
  const mayThrow = (node, scope) => {
    let found = false;
    walk(ts, node, (n) => {
      if (found) return;
      if (ts.isCallExpression(n) && ts.isIdentifier(unwrap(n.expression))) found = true;
      // Going over a list that may be missing throws too.
      if (ts.isForOfStatement(n)) {
        const over = valueOf(unwrap(n.expression), scope);
        if (!over || over.kind === "value") found = true;
      }
      if (!(ts.isPropertyAccessExpression(n) || ts.isElementAccessExpression(n)) || n.questionDotToken) return;
      const base = unwrap(n.expression);
      const root = dotted(ts, base)?.split(".")[0];
      const e = root === undefined ? undefined : scope.get(root);
      if (e?.kind === "ctx" || (PRESENT.has(root) && (!e || e.kind === "pi"))) return;
      if (ts.isIdentifier(base) && ["root", "field"].includes(e?.kind)) return;
      const v = valueOf(base, scope);
      if (!v || v.kind === "value") found = true;
    });
    return found;
  };

  /**
   * try/catch whose try body translates with no TODO: the body becomes plain statements in a block. The catch stays as
   * comments when it is not reached: the Rust has no throw path. Where the TypeScript has one (a read below a missing
   * value) a catch that does something is kept, so the whole statement is TODO. finally is not translated.
   */
  const translateTry = (stmt, scope, opts) => {
    if (stmt.finallyBlock) return todoStmt(stmt, scope, "try with finally (not translated)");
    const body = translateBlock(stmt.tryBlock.statements, new Scope(scope), opts);
    if (body.stats.todoStatements > 0) return todoStmt(stmt, scope, "try body not translated");
    if (stmt.catchClause?.block.statements.length > 0 && mayThrow(stmt.tryBlock, scope)) {
      return todoStmt(stmt, scope, "catch of a try body that may throw (not translated)");
    }
    const lines = ["{", ...indent(body.lines), "}"];
    if (stmt.catchClause) {
      lines.push("// catch: not reached, the translated try body has no throw path:");
      for (const l of stmtLines(stmt.catchClause)) lines.push(`// ${l}`);
    }
    // In tail position the block carries the value (its own tail line), so it counts as done.
    return { lines, stats: mergeInto(statsOf({ mapped: 1 }), body.stats), done: opts.tail ? true : body.done };
  };

  return { translateIf, translateForOf, translateWhile, translateJump, translateSwitch, translateTry };
}
