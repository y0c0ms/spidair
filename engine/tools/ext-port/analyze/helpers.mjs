// helpers.mjs: module-level and factory-level functions become private methods (EXT.md section 8, part 2).
// A helper is translated the first time it is needed (a call, or the end of its block). Recursion is not translated.
// A helper that cannot be translated keeps its declaration as TODO(port) lines, and its calls are TODO too. A helper
// with an untranslated exit (return, throw, await) is not translated at all: its callers then exit as well.
// In a module (C.moduleMode, see module.mjs) a helper is a free function (`free`), not a method: no API or context
// parameter, and it is exported when the declaration says so.
import { containsHandler, hasDefault, unwrapNode, walk } from "./ast.mjs";
import { EXIT_WORD, RUST_KEYWORDS } from "./constants.mjs";
import { Scope, UNAVAILABLE, copyKind } from "./scope.mjs";
import { ZERO, mergeInto, statsOf } from "./stats.mjs";
import { bare, kindOfType, ownedStr, recv, storeCode } from "../port-state.mjs";
import { retCode } from "./rust-text.mjs";
import { late } from "./context.mjs";
import { pascal } from "./types.mjs";

const HELPER_RESERVED = new Set(["load", "command", "new", "default", "handles", "on_event", "loaded", "name", "truthy"]);

/** Installs the helper translators into the analysis context C. Returns the functions. */
export function installHelpers(C) {
  const { ts, sf, lineOf, stmtLines, rustName, written, snakeOf, noteWrites, helperList, moduleTodo, totals, count, fileName, moduleMode } = C;
  const { valueOf, statementCode, todoStmt, translateBlock, todoLinesOf } = late(C, [
    "valueOf", "statementCode", "todoStmt", "translateBlock", "todoLinesOf",
  ]);
  const { structArg, namedType, usedType } = late(C, ["structArg", "namedType", "usedType"]);
  const unwrap = (n) => unwrapNode(ts, n);
  const helperNames = new Set();

  const helperRust = (js) => {
    const base = snakeOf(js);
    const valid = /^[a-z_][a-z0-9_]*$/.test(base) && !RUST_KEYWORDS.has(base) && !HELPER_RESERVED.has(base);
    let s = valid ? base : `helper_${base.replace(/[^a-z0-9_]/g, "_")}`;
    while (helperNames.has(s)) s += "_";
    helperNames.add(s);
    return s;
  };

  /** Whether a statement carries the export keyword. */
  const isExported = (st) => ts.canHaveModifiers(st) && (ts.getModifiers(st) ?? []).some((m) => m.kind === ts.SyntaxKind.ExportKeyword);

  /** `Record<K, V>`: an object type (a JSON object in the port). */
  const isRecordType = (typeNode) => ts.isTypeReferenceNode(typeNode) && ts.isIdentifier(typeNode.typeName) && typeNode.typeName.text === "Record";

  const paramRole = (typeNode) => {
    const tn = typeNode && ts.isTypeReferenceNode(typeNode) && ts.isIdentifier(typeNode.typeName) ? typeNode.typeName.text : "";
    if (tn.endsWith("ExtensionAPI")) return "pi";
    if (tn.endsWith("Context")) return "ctx";
    return kindOfType(ts, typeNode);
  };

  /** Role of a parameter: pi, ctx (ExtensionContext), str, num, bool, or value. A parameter named pi is the API, typed or not. */
  const paramRoleOf = (p) => (ts.isIdentifier(p.name) && p.name.text === "pi" && (!p.type || p.type.kind === ts.SyntaxKind.AnyKeyword)
    ? "pi"
    : paramRole(p.type));

  /** Registers the helpers declared by a statement list (not wrappers, not the entry point). Returns stmt -> record. */
  const declareHelpers = (stmts, scope) => {
    const out = new Map();
    for (const st of stmts) {
      let fn;
      let name;
      if (ts.isFunctionDeclaration(st) && st.name && st.body) {
        fn = st;
        name = st.name.text;
      } else if (ts.isVariableStatement(st) && st.declarationList.declarations.length === 1) {
        const d = st.declarationList.declarations[0];
        const init = d.initializer ? unwrap(d.initializer) : undefined;
        if (ts.isIdentifier(d.name) && init && (ts.isArrowFunction(init) || ts.isFunctionExpression(init))) {
          fn = init;
          name = d.name.text;
        }
      }
      if (!fn || containsHandler(ts, fn) || hasDefault(ts, st)) continue;
      const rec = {
        js: name,
        rust: helperRust(name),
        node: fn,
        declNode: st,
        declScope: scope,
        state: "new",
        ok: false,
        mayExit: false,
        params: [],
        ret: "void",
        lines: [],
        free: !!moduleMode,
        exported: isExported(st),
        header: `${fileName}:${lineOf(st)}: ${stmtLines(st)[0]}`,
      };
      scope.set(name, { kind: "helper", rec });
      out.set(st, rec);
      helperList.push(rec);
    }
    return out;
  };

  /** Translates a helper once. Recursion (state busy) is reported by ensureHelper returning false. */
  const ensureHelper = (rec) => {
    if (rec.state === "new") {
      rec.state = "busy";
      translateHelper(rec);
      rec.state = "done";
    }
    return rec.state === "done";
  };

  /** Whether a statement calls a helper that may exit early (its caller then exits too). */
  const callsExiting = (node, scope) => {
    let found = false;
    walk(ts, node, (n) => {
      if (found || !ts.isCallExpression(n)) return;
      const callee = unwrap(n.expression);
      const e = ts.isIdentifier(callee) ? scope.get(callee.text) : undefined;
      if (e?.kind !== "helper") return;
      if (e.rec.state === "busy") found = true;
      else {
        ensureHelper(e.rec);
        if (e.rec.mayExit) found = true;
      }
    });
    return found;
  };

  /** `self.name(args)` for a call of a translated helper, or null. */
  const helperCallCode = (call, scope) => {
    const rec = scope.get(unwrap(call.expression).text).rec;
    if (!ensureHelper(rec) || !rec.ok) return null;
    const args = helperArgs(call, rec, scope);
    if (args === null) return null;
    // A `&mut self` call cannot take an argument that reads self (two borrows): such arguments are bound first.
    const lets = [];
    const passed = args.map((a, i) => {
      if (!/self\.\w+\(/.test(a)) return a;
      lets.push(`let call_arg${i} = ${bare(a)};`);
      return `call_arg${i}`;
    });
    const callCode = `${rec.free ? "" : "self."}${rec.rust}(${passed.join(", ")})`;
    return lets.length === 0 ? callCode : `{ ${lets.join(" ")} ${callCode} }`;
  };

  /** Arguments of a helper call, in the helper's parameter order (pi parameters are not passed; ctx is `cx`). */
  const helperArgs = (call, rec, scope) => {
    if (call.arguments.length !== rec.params.length || call.arguments.some((a) => ts.isSpreadElement(a))) return null;
    const out = [];
    for (let i = 0; i < rec.params.length; i++) {
      const p = rec.params[i];
      const a = call.arguments[i];
      const u = unwrap(a);
      if (p.role === "pi") {
        if (!ts.isIdentifier(u) || scope.get(u.text)?.kind !== "pi") return null;
      } else if (p.role === "ctx") {
        if (!ts.isIdentifier(u) || scope.get(u.text)?.kind !== "ctx") return null;
        out.push("cx");
      } else if (p.kind === "struct") {
        const code = structArg(a, p.struct, scope);
        if (code === null) return null;
        out.push(code);
      } else {
        const code = argCode(a, p.kind, scope);
        if (code === null) return null;
        out.push(code);
      }
    }
    return out;
  };

  /** A value argument as the helper's parameter type. A payload value is taken as the declared type (as_str, as_f64, as_bool). */
  const argCode = (node, kind, scope) => {
    const v = valueOf(node, scope, 1);
    if (!v) return null;
    if (kind === "value") return bare(storeCode("value", v));
    if (kind === "str") {
      if (v.kind === "str") return ownedStr(v.code);
      return v.kind === "value" ? `${recv(v.code)}.as_str().unwrap_or_default().to_string()` : null;
    }
    if (kind === "num") {
      if (v.kind === "num") return v.code;
      return v.kind === "value" ? `${recv(v.code)}.as_f64().unwrap_or_default()` : null;
    }
    if (kind === "bool") {
      if (v.kind === "bool") return v.code;
      return v.kind === "value" ? `${recv(v.code)}.as_bool().unwrap_or_default()` : null;
    }
    return null;
  };

  /** A call of a helper as a value (non-void helpers). */
  const helperValue = (call, scope) => {
    const rec = scope.get(unwrap(call.expression).text).rec;
    const code = helperCallCode(call, scope);
    if (code === null || rec.ret === "void") return null;
    // A returned struct is a fresh value (no clone needed when it is bound or passed on).
    return rec.ret === "struct" ? { code, kind: "struct", struct: rec.retStruct, place: false } : { code, kind: rec.ret };
  };

  /** A return in a helper: a value of the helper's kind, or a bare return for a void helper. */
  const helperReturn = (stmt, scope, opts) => {
    const stats = statsOf({ mapped: 1, returns: 1 });
    if (!stmt.expression) {
      if (opts.ret !== "void") return todoStmt(stmt, scope, "return without a value in a value helper");
      return opts.tail ? { lines: [], stats, done: true } : { lines: ["return;"], stats, done: true };
    }
    if (opts.ret === "void") return todoStmt(stmt, scope, "return with a value in a void helper");
    if (opts.ret === "struct") {
      const code = structArg(stmt.expression, opts.retStruct, scope);
      if (code === null) return todoStmt(stmt, scope, "return value not translatable");
      return { lines: opts.tail ? [code] : [`return ${code};`], stats, done: true };
    }
    const v = valueOf(stmt.expression, scope);
    if (!v || v.kind !== opts.ret) return todoStmt(stmt, scope, "return value not translatable");
    const code = bare(retCode(v));
    return { lines: opts.tail ? [code] : [`return ${code};`], stats, done: true };
  };

  /** Translates one helper: its signature (params by role, return kind) and its body. */
  function translateHelper(rec) {
    const fn = rec.node;
    const root = new Scope(rec.declScope);
    const ctxNames = new Set();
    const params = [];
    const notes = [];
    fn.parameters.forEach((p, i) => {
      if (!ts.isIdentifier(p.name) || p.initializer || p.dotDotDotToken || p.questionToken) {
        notes.push("parameter form not translated");
        params.push({ role: "value", kind: "value", rust: `arg${i}`, js: undefined });
        return;
      }
      const js = p.name.text;
      const role = paramRoleOf(p);
      const named = moduleMode && role === "value" ? namedType(p.type, `${rec.js}${pascal(js)}`) : undefined;
      if (moduleMode && (role === "pi" || role === "ctx")) {
        notes.push("API or context parameter: not translated in a module");
        params.push({ role: "value", kind: "value", rust: `arg${i}`, js });
      } else if (named?.kind === "struct") {
        // A parameter of a declared or an object type: a struct value (types.mjs), field reads are typed.
        usedType(named.rec);
        const rust = rustName(js) ?? `arg${i}`;
        params.push({ role: "value", kind: "struct", struct: named.rec, rust, js });
        if (written.has(js) || !rustName(js)) root.set(js, UNAVAILABLE);
        else root.set(js, { kind: "let", rust, vkind: "struct", place: true, struct: named.rec });
      } else if (role === "pi") {
        root.set(js, { kind: "pi" });
        params.push({ role, js });
      } else if (role === "ctx") {
        root.set(js, { kind: "ctx" });
        ctxNames.add(js);
        params.push({ role, js });
      } else {
        // A scalar alias (`type Id = string`) takes the kind of its type; any other type keeps the role's kind.
        const kind = named ? named.kind : role;
        const rust = rustName(js) ?? `arg${i}`;
        params.push({ role: "value", kind, rust, js });
        if (written.has(js) || !rustName(js)) root.set(js, UNAVAILABLE);
        else root.set(js, { kind: "let", rust, vkind: kind, place: !copyKind(kind) });
      }
    });
    let ret = "void";
    let retStruct;
    if (fn.type && fn.type.kind !== ts.SyntaxKind.VoidKeyword) {
      const k = kindOfType(ts, fn.type);
      // Only a declared name is a struct or a scalar here; an object type literal is a serde_json::Value (json! of it).
      const declared = k === "value" && moduleMode && ts.isTypeReferenceNode(fn.type) ? namedType(fn.type, "") : undefined;
      if (k !== "value") ret = k;
      else if (declared?.kind === "struct") {
        // A declared struct type: the return is a struct value.
        retStruct = declared;
        usedType(declared.rec);
        ret = "struct";
      } else if (declared) ret = declared.kind;
      else if (moduleMode && (ts.isTypeLiteralNode(fn.type) || fn.type.kind === ts.SyntaxKind.UnknownKeyword || isRecordType(fn.type))) ret = "value";
      else notes.push("return type not translatable");
    }
    const opts = { tail: true, helper: true, ret, retStruct: retStruct?.rec, event: "helper", ctxNames, factory: false };
    let r;
    if (ts.isBlock(fn.body)) {
      r = translateBlock(fn.body.statements, new Scope(root), opts);
    } else {
      const sc = new Scope(root);
      const v = ret === "void" || ret === "struct" ? undefined : valueOf(fn.body, sc);
      const c = ret === "void" ? statementCode(fn.body, sc, opts) : null;
      const code = ret === "struct" ? structArg(fn.body, retStruct.rec, sc) : null;
      if (ret === "void" && c) r = { lines: [c.code], stats: statsOf({ mapped: 1 }), done: true, dropped: false };
      else if (code !== null) r = { lines: [code], stats: statsOf({ mapped: 1, returns: 1 }), done: true, dropped: false };
      else if (v && v.kind === ret) r = { lines: [bare(retCode(v))], stats: statsOf({ mapped: 1, returns: 1 }), done: true, dropped: false };
      else {
        notes.push("expression body not translatable");
        r = { lines: [], stats: ZERO(), done: false, dropped: false };
      }
    }
    const dropped = r.dropped === true;
    if (dropped) notes.push("untranslated return, throw or await");
    if (ret !== "void" && !r.done) notes.push("a path has no return");
    rec.params = params;
    rec.ret = ret;
    rec.retStruct = retStruct?.rec;
    rec.ok = notes.length === 0;
    rec.mayExit = dropped || (!rec.ok && EXIT_WORD.test(fn.getText(sf)));
    if (rec.ok) {
      rec.lines = r.lines;
      mergeInto(totals, r.stats);
      for (const [api, n] of Object.entries(r.stats.effects)) count(api, n);
      return;
    }
    // Not translated: the declaration stays as TODO lines; every write in it is untranslated.
    noteWrites(rec.declNode);
    const t = todoLinesOf(rec.declNode, `helper not translated: ${[...new Set(notes)].join("; ")}`);
    rec.todo = t.lines;
    if (!moduleMode) moduleTodo.push(...t.lines);
    mergeInto(totals, t.stats);
  }

  return { declareHelpers, ensureHelper, callsExiting, helperCallCode, helperValue, helperReturn, paramRoleOf };
}
