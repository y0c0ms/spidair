// module.mjs: one followed module (a file other than index.ts) becomes Rust items in its own src/<name>.rs.
//
// Items, in source order (imports first, then the declarations):
// - a function declaration is a `pub fn` when the helper translator (helpers.mjs) translates it with its parameters
//   and return value (no API or context parameter); otherwise its declaration stays as TODO(port) lines;
// - `const NAME = <literal>` (with no annotation, or one that matches the literal) is a `pub const`; exported ones
//   are also offered to importing modules, which inline the value;
// - an import of another followed module binds the names it translated (helper or const) and stays TODO only for the
//   names it does not translate; the `use crate::<module>::name;` lines come from the names the code calls (port-emit.mjs);
// - an interface or a type alias is a struct or an enum (types.mjs), or TODO(port) with its reason when it cannot be one;
// - everything else (module state, classes, re-exports, other statements) is TODO(port), with its reason.
// The exports of the module (what importers can bind) are returned as `exports`: name -> {kind, rec | value}.
import { unavailable } from "./scope.mjs";
import { late } from "./context.mjs";
import { mergeInto } from "./stats.mjs";
import { RUST_TYPE, bare, kindOfType } from "../port-state.mjs";
import { withUnusedGuards } from "./rust-text.mjs";

/** Installs the module translators into the analysis context C. Returns the functions. */
export function installModule(C) {
  const { ts, fileName, lineOf, stmtLines, moduleTodo, importTarget, importedItems, totals } = C;
  const { declareHelpers, ensureHelper, todoStmt, plainStatement, literalOf } = late(C, [
    "declareHelpers", "ensureHelper", "todoStmt", "plainStatement", "literalOf",
  ]);
  const exports = new Map();
  C.moduleExports = exports;
  /** Whether a statement carries the export keyword. */
  const isExported = (st) => ts.canHaveModifiers(st) && (ts.getModifiers(st) ?? []).some((m) => m.kind === ts.SyntaxKind.ExportKeyword);

  /** Binding of an imported name: a translated function (its record) or a literal const (its value). */
  const bindingOf = (exp, moduleName) => {
    if (exp.kind === "helper") {
      if (!importedItems.has(moduleName)) importedItems.set(moduleName, new Set());
      importedItems.get(moduleName).add(exp.rec.rust);
      return { kind: "helper", rec: exp.rec };
    }
    return { kind: "modconst", value: exp.value };
  };

  /**
   * `import {a, b as c} from "./x"` where ./x is a followed module. Names it translates are bound in `scope`; the others
   * are reported through `emitTodo(reason)` (called first, because a TODO statement makes its names unavailable).
   * Returns false when the specifier is not a followed module (the caller keeps its TODO).
   */
  const bindModuleImport = (stmt, scope, emitTodo) => {
    const spec = stmt.moduleSpecifier.text;
    const target = importTarget(spec);
    if (!target) return false;
    const ic = stmt.importClause;
    // A type-only import is erased: it binds the types of the module and nothing else (no TODO for its other names).
    const typeOnly = !!ic?.isTypeOnly;
    const bound = [];
    const unknown = [];
    const hidden = []; // type-only names the module does not export: a type that did not translate
    if (ic?.name && !typeOnly) unknown.push(ic.name.text);
    const nb = ic?.namedBindings;
    if (nb && ts.isNamespaceImport(nb) && !typeOnly) unknown.push(nb.name.text);
    if (nb && ts.isNamedImports(nb)) {
      for (const el of nb.elements) {
        const exp = target.exports.get((el.propertyName ?? el.name).text);
        if (typeOnly || el.isTypeOnly) {
          if (exp?.kind === "type") bound.push({ local: el.name.text, exp });
          else if (!exp) hidden.push(el.name.text);
          continue;
        }
        if (exp) bound.push({ local: el.name.text, exp });
        else unknown.push(el.name.text);
      }
    }
    if (unknown.length > 0) {
      const reason = `import from "${spec}": not translated: ${unknown.join(", ")}`;
      emitTodo(reason);
      for (const n of unknown) scope.set(n, unavailable(reason));
    }
    for (const n of [...unknown, ...hidden]) C.hideTypeName(n);
    for (const { local, exp } of bound) {
      if (exp.kind === "type") C.importType(local, exp.ty);
      else scope.set(local, bindingOf(exp, target.name));
    }
    return true;
  };

  /** The Rust function text of a translated helper: a comment with its source line, then `pub fn`. */
  const fnLines = (rec) => {
    const code = rec.lines.filter((l) => !l.trimStart().startsWith("//"));
    const used = (name) => new RegExp(`\\b${name}\\b`).test(code.join("\n"));
    const typeOfParam = (p) => (p.struct ? p.struct.rust : RUST_TYPE[p.kind]);
    const params = rec.params.map((p) => `${used(p.rust) ? p.rust : `_${p.rust}`}: ${typeOfParam(p)}`);
    const ret = rec.ret === "void" ? "" : ` -> ${rec.ret === "struct" ? rec.retStruct.rust : RUST_TYPE[rec.ret]}`;
    // `!(a > b)` (JavaScript, true for NaN) is kept as written; clippy wants partial_cmp for it.
    const nanNeg = code.some((l) => /!\([^()]*[<>]=?[^()]*\)/.test(l));
    return [
      `// ${rec.header}`,
      ...(nanNeg ? ['#[allow(clippy::neg_cmp_op_on_partial_ord, reason = "JavaScript !(a > b) is also true for NaN")]'] : []),
      `pub fn ${rec.rust}(${params.join(", ")})${ret} {`,
      ...withUnusedGuards(rec.lines).map((l) => `    ${l}`),
      "}",
      "",
    ];
  };

  /** `export const NAME = <literal>` as a pub const. Null when the statement is not a literal const of a known kind. */
  const constItem = (st) => {
    if ((st.declarationList.flags & ts.NodeFlags.Const) === 0 || st.declarationList.declarations.length !== 1) return null;
    const d = st.declarationList.declarations[0];
    if (!ts.isIdentifier(d.name) || !d.initializer) return null;
    const lit = literalOf(d.initializer);
    if (!lit || lit.kind === "value") return null;
    if (d.type && kindOfType(ts, d.type) !== lit.kind) return null;
    const name = d.name.text.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toUpperCase();
    if (!/^[A-Z_][A-Z0-9_]*$/.test(name)) return null;
    const rustType = { str: "&str", num: "f64", bool: "bool" }[lit.kind];
    return {
      name: d.name.text,
      rust: name,
      kind: lit.kind,
      value: { code: lit.code, kind: lit.kind, lit: lit.lit },
      lines: [`// ${fileName}:${lineOf(st)}: ${stmtLines(st)[0]}`, `pub const ${name}: ${rustType} = ${bare(lit.code)};`],
    };
  };

  /**
   * Translates the statements of a module. Pushes the Rust items (and TODO lines) into `moduleTodo`, which is the
   * item list in module mode. Names exported by `export { a as b }` lists are resolved at the end.
   */
  const processModule = (stmts, scope) => {
    const items = moduleTodo;
    C.reserveTypeNames(stmts);
    /** A TODO result: its lines become items, its counts are merged. */
    const todo = (r) => {
      items.push(...r.lines);
      mergeInto(totals, r.stats);
    };
    const helperStmts = declareHelpers(stmts, scope);
    const local = new Map(); // local name -> {kind: "helper", rec} | {kind: "const", value}
    const exported = new Set();
    // Imports first: a function that uses an imported name is translated with the binding in place.
    for (const st of stmts) {
      if (ts.isImportDeclaration(st)) plainStatement(st, scope, true);
    }
    for (const st of stmts) {
      items.push(...C.takeTypeLines());
      if (ts.isImportDeclaration(st)) continue;
      if (helperStmts.has(st)) {
        const rec = helperStmts.get(st);
        ensureHelper(rec);
        if (rec.ok) {
          items.push(...fnLines(rec));
          local.set(rec.js, { kind: "helper", rec });
          if (rec.exported) exported.add(rec.js);
        } else items.push(...rec.todo);
        continue;
      }
      if (ts.isExportDeclaration(st)) {
        if (st.moduleSpecifier) {
          todo(todoStmt(st, scope, "re-export from another module (not translated)"));
          continue;
        }
        for (const el of st.exportClause?.elements ?? []) {
          const target = (el.propertyName ?? el.name).text;
          exported.add(el.name.text);
          if (el.name.text !== target) local.set(el.name.text, local.get(target));
        }
        items.push("// export list: names are pub in this module");
        continue;
      }
      if (ts.isInterfaceDeclaration(st) || ts.isTypeAliasDeclaration(st)) {
        const r = C.typeDeclaration(st);
        if (r.ok) {
          local.set(st.name.text, { kind: "type", ty: r.ty });
          if (isExported(st)) exported.add(st.name.text);
        } else todo(todoStmt(st, scope, `type declaration not translated: ${r.reason}`));
        continue;
      }
      if (ts.isVariableStatement(st)) {
        const item = constItem(st);
        if (item) {
          items.push(...item.lines);
          local.set(item.name, { kind: "const", value: item.value });
          if (isExported(st)) exported.add(item.name);
          scope.set(item.name, { kind: "modconst", value: item.value });
          continue;
        }
        todo(todoStmt(st, scope, "module-level variable (not translated: module state is not ported)"));
        continue;
      }
      if (plainStatement(st, scope, true)) continue;
      todo(todoStmt(st, scope, "module-level statement (not translated)"));
    }
    items.push(...C.takeTypeLines());
    for (const name of exported) {
      const v = local.get(name);
      if (v) exports.set(name, v);
    }
  };

  return { processModule, bindModuleImport, fnLines };
}
