// types.mjs: plain-data type declarations of a module file become Rust items, and values built from them.
//
// Module mode only (module.mjs). An `interface` or a `type` alias becomes:
// - a struct (`#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]`) when it is an object type;
//   each member is a field (camelCase becomes snake_case, with `#[serde(rename)]` for the JSON name);
// - an enum when it is a union of two or more string literals, one variant per literal (`#[serde(rename)]`). A union
//   that is not like this (another name in it, a duplicate or unusable name) is serde_json::Value, not an enum;
// - nothing else: a primitive or array alias is inlined where it is used (`type Id = string` is a String);
// - `interface B extends A` (A a declared struct of this module or an imported one): B has A's fields first.
//
// Field and element types (TypeScript -> Rust):
// - string, a string literal -> String; number, a numeric literal -> f64; boolean, true/false -> bool;
// - T[], readonly T[] and Array<T> -> Vec<T>; `T | undefined` and `x?: T` -> Option<T> (skipped when None on output);
// - an object type literal (inline) -> a struct named after its path (<Parent><Field>, or <Hint><Param> for a helper);
// - a name the file declares -> its type (a struct, an enum or an inlined alias); a name the file does not declare (a
//   Pi or npm type, Record<..>, any, unknown, null, undefined, other unions) -> serde_json::Value;
// - a name imported from a followed module binds that module's type (module.mjs). An imported name that is not a type
//   of that module is a type that did not translate: it fails like a declared one.
// Not translatable: the declaration stays TODO(port), its category from classify.mjs. Methods, call and index
// signatures, function types, generic declarations, `extends`, typeof, indexed, conditional and mapped types,
// intersections, tuples, qualified names, recursive types, and any type that uses a declaration that failed.
//
// Values: a struct value is {kind: "struct", struct: rec, code, place}. A field read (`p.field`) is typed by the field:
// strings, numbers and booleans are the scalar kinds; other fields are serde_json::json! values (a struct field is a
// struct value). A struct literal (`{a: 1}`) is built as the declared struct when every member is translatable and no
// member is left out (an optional one becomes None). Anything else stays TODO.
import { unwrapNode } from "./ast.mjs";
import { RUST_KEYWORDS } from "./constants.mjs";
import { bare, ownedStr, recv, rsStr, storeCode } from "../port-state.mjs";
import { late } from "./context.mjs";

const DERIVE = "#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]";
// Names the generated code uses itself (a struct with one of these names would shadow them).
const RESERVED = new Set(["Value", "Option", "Vec", "String", "HashMap", "HashSet", "Box", "Self", "Some", "None", "Ok", "Err", "Result", "Default"]);
// Library types whose JSON form is not their value: a field of one of these is not plain data.
const NOT_PLAIN = new Set(["Promise", "Function", "Map", "Set", "WeakMap", "WeakSet", "RegExp", "Date", "Error", "AbortSignal", "AbortController"]);

/** A declaration or type form that cannot be translated; the message is the reason. */
class TypeFail extends Error {}
const fail = (why) => {
  throw new TypeFail(why);
};

/** PascalCase of a name: `away-state` -> `AwayState`; a leading digit gets a `T` prefix. */
export const pascal = (s) => {
  const out = s.split(/[^A-Za-z0-9]+/).filter(Boolean).map((p) => p[0].toUpperCase() + p.slice(1)).join("");
  return /^[0-9]/.test(out) || out === "" ? `T${out}` : out;
};

/** Installs the type translators into the analysis context C. Returns the functions C uses. */
export function installTypes(C) {
  const { ts, lineOf, stmtLines, fileName } = C;
  const { valueOf, resolve } = late(C, ["valueOf", "resolve"]);
  const unwrap = (n) => unwrapNode(ts, n);
  // JS name -> {state: new|busy|done|failed, name, node, ty, reason}. A name is translated when first needed.
  C.typeNames = new Map();
  // Rust names taken in this module (declared types and the nested ones).
  const taken = new Set(RESERVED);
  // Records made by the declaration being translated; moved to `ready` when the declaration succeeds (see inFrame).
  C.typeFrame = undefined;
  C.typeReady = [];
  // The statement (or the parameter) whose declaration is translated: the header of its records.
  C.typeTop = undefined;
  // Module name -> Rust type names this module uses from it (its `use crate::<module>::{...}` line).
  C.importedTypes = new Map();

  const isUndefinedType = (n) => n.kind === ts.SyntaxKind.UndefinedKeyword;
  const stringLit = (n) => (ts.isLiteralTypeNode(n) && ts.isStringLiteral(n.literal) ? n.literal.text : undefined);

  /** The Rust name of a type that another module defines is imported by the using module (one use line). */
  const usedType = (rec) => {
    if (rec.mod !== C.moduleName) {
      if (!C.importedTypes.has(rec.mod)) C.importedTypes.set(rec.mod, new Set());
      C.importedTypes.get(rec.mod).add(rec.rust);
    }
    return rec.rust;
  };
  C.usedType = usedType;

  /** A fresh Rust name for a nested type (from a path hint); a name clash gets a number. */
  const uniqueName = (hint) => {
    let base = pascal(hint);
    if (!/[a-z]/.test(base)) base += "Type";
    let name = base;
    for (let n = 2; taken.has(name); n++) name = `${base}${n}`;
    taken.add(name);
    return name;
  };
  /** The Rust name of a declared type: its own name, unless another type already took it. */
  const claim = (name) => {
    if (taken.has(name)) fail(`the name ${name} is already used by another type`);
    taken.add(name);
    return name;
  };

  /** A field's Rust name: snake_case, with `_` for the characters Rust does not take and `_` after a keyword. */
  const fieldName = (js) => {
    let s = js.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase().replace(/[^a-z0-9_]/g, "_");
    if (/^[0-9]/.test(s) || s === "") s = `f_${s}`;
    if (RUST_KEYWORDS.has(s)) s += "_";
    return s;
  };

  /** A variant's Rust name for a string literal, or undefined when it has none. */
  const variantName = (lit) => {
    const s = lit.split(/[^A-Za-z0-9]+/).filter(Boolean).map((p) => p[0].toUpperCase() + p.slice(1)).join("");
    return s === "" || /^[0-9]/.test(s) || s === "Self" ? undefined : s;
  };

  /** Rust type text of a translated type. Records of another module are imported (usedType). */
  const rustOf = (ty) => {
    switch (ty.kind) {
      case "str": return "String";
      case "num": return "f64";
      case "bool": return "bool";
      case "value": return "serde_json::Value";
      case "vec": return `Vec<${rustOf(ty.elem)}>`;
      case "option": return `Option<${rustOf(ty.inner)}>`;
      default: return usedType(ty.rec);
    }
  };

  const structLines = (rec) => {
    const out = [`// ${rec.header}`, DERIVE, `pub struct ${rec.rust} {`];
    for (const f of rec.fields) {
      const attrs = [];
      if (f.rust !== f.js) attrs.push(`rename = ${rsStr(f.js)}`);
      if (f.ty.kind === "option") attrs.push('skip_serializing_if = "Option::is_none"');
      if (attrs.length > 0) out.push(`    #[serde(${attrs.join(", ")})]`);
      out.push(`    pub ${f.rust}: ${rustOf(f.ty)},`);
    }
    out.push("}", "");
    return out;
  };
  const enumLines = (rec) => {
    const out = [`// ${rec.header}`, DERIVE, `pub enum ${rec.rust} {`];
    for (const v of rec.variants) out.push(`    #[serde(rename = ${rsStr(v.js)})]`, `    ${v.rust},`);
    out.push("}", "");
    return out;
  };

  /** A record (struct or enum) of the frame being translated. Its lines are final when it is made. */
  const makeRec = (kind, rust, node, body) => {
    if (!C.typeFrame) throw new Error("type record made outside a frame");
    const top = C.typeTop ?? node;
    const rec = { kind, rust, mod: C.moduleName, header: `${fileName}:${lineOf(top)}: ${stmtLines(top)[0]}`, ...body };
    rec.lines = kind === "struct" ? structLines(rec) : enumLines(rec);
    C.typeFrame.push(rec);
    return rec;
  };

  /** Runs fn with a new frame. The records fn made become ready when fn returns; they are dropped when it throws. */
  const inFrame = (fn) => {
    const saved = C.typeFrame;
    const frame = [];
    C.typeFrame = frame;
    try {
      const r = fn();
      C.typeReady.push(...frame);
      return r;
    } finally {
      C.typeFrame = saved;
    }
  };

  /** Lines of the records that became ready since the last call (module.mjs puts them in the module's items). */
  C.takeTypeLines = () => {
    const lines = C.typeReady.flatMap((rec) => rec.lines);
    C.typeReady = [];
    return lines;
  };

  const memberForm = (m) => {
    if (ts.isMethodSignature(m)) return "method signature";
    if (ts.isCallSignatureDeclaration(m)) return "call signature";
    if (ts.isConstructSignatureDeclaration(m)) return "construct signature";
    if (ts.isIndexSignatureDeclaration(m)) return "index signature";
    return "member";
  };

  /** A struct from object type members. `rust` is the chosen name; `inherited` are the fields of the extended types. */
  const structTy = (members, rust, node, inherited = []) => {
    const fields = [...inherited];
    const js = new Set(inherited.map((f) => f.js));
    const rs = new Set(inherited.map((f) => f.rust));
    for (const m of members) {
      if (!ts.isPropertySignature(m)) fail(`${memberForm(m)} not translatable`);
      if (!m.name || !(ts.isIdentifier(m.name) || ts.isStringLiteral(m.name))) fail("computed member name not translatable");
      const key = m.name.text;
      const rf = fieldName(key);
      if (js.has(key) || rs.has(rf)) fail(`member ${key} is declared twice or clashes`);
      js.add(key);
      rs.add(rf);
      let ty = m.type ? typeOf(m.type, `${rust}${pascal(key)}`, false) : { kind: "value" };
      if (m.questionToken && ty.kind !== "option") ty = { kind: "option", inner: ty };
      fields.push({ js: key, rust: rf, ty });
    }
    return { kind: "struct", rec: makeRec("struct", rust, node, { fields }) };
  };

  /** A union of string literals as an enum, or undefined when it is not simple (then it is a Value). */
  const enumVariants = (literals) => {
    const out = [];
    const rs = new Set();
    for (const js of literals) {
      const rv = variantName(js);
      if (rv === undefined || rs.has(rv)) return undefined;
      rs.add(rv);
      out.push({ js, rust: rv });
    }
    return out;
  };

  /** A type node as a translated type ({kind, ...}). `top`: an object or union here takes the declared name `hint`. */
  function typeOf(node, hint, top) {
    if (ts.isParenthesizedTypeNode(node)) return typeOf(node.type, hint, top);
    switch (node.kind) {
      case ts.SyntaxKind.StringKeyword: return { kind: "str" };
      case ts.SyntaxKind.NumberKeyword: return { kind: "num" };
      case ts.SyntaxKind.BooleanKeyword: return { kind: "bool" };
      case ts.SyntaxKind.AnyKeyword:
      case ts.SyntaxKind.UnknownKeyword:
      case ts.SyntaxKind.UndefinedKeyword:
        return { kind: "value" };
      default:
        break;
    }
    if (ts.isLiteralTypeNode(node)) {
      if (ts.isStringLiteral(node.literal)) return { kind: "str" };
      if (ts.isNumericLiteral(node.literal)) return { kind: "num" };
      if (node.literal.kind === ts.SyntaxKind.TrueKeyword || node.literal.kind === ts.SyntaxKind.FalseKeyword) return { kind: "bool" };
      if (node.literal.kind === ts.SyntaxKind.NullKeyword) return { kind: "value" };
      fail("literal type not translatable");
    }
    if (ts.isArrayTypeNode(node)) return { kind: "vec", elem: typeOf(node.elementType, `${hint}Item`, false) };
    if (ts.isTypeOperatorNode(node) && node.operator === ts.SyntaxKind.ReadonlyKeyword) return typeOf(node.type, hint, top);
    if (ts.isTypeLiteralNode(node)) return structTy(node.members, top ? claim(hint) : uniqueName(hint), node);
    if (ts.isUnionTypeNode(node)) return unionOf(node, hint, top);
    if (ts.isTypeReferenceNode(node)) return refOf(node, hint);
    if (ts.isFunctionTypeNode(node) || ts.isConstructorTypeNode(node)) fail("function type not translatable");
    const words = ts.SyntaxKind[node.kind].replace(/Type$/, "").replace(/([a-z])([A-Z])/g, "$1 $2").toLowerCase();
    return fail(`${words} type not translatable`);
  }

  function unionOf(node, hint, top) {
    const hasUndef = node.types.some(isUndefinedType);
    const rest = node.types.filter((m) => !isUndefinedType(m));
    let core;
    const literals = rest.map(stringLit);
    const variants = rest.length >= 2 && literals.every((s) => s !== undefined) ? enumVariants(literals) : undefined;
    if (variants) {
      core = { kind: "enum", rec: makeRec("enum", top ? claim(hint) : uniqueName(hint), node, { variants }) };
    } else if (rest.length === 1) core = typeOf(rest[0], hint, false);
    else core = { kind: "value" };
    if (!hasUndef) return core;
    return core.kind === "option" ? core : { kind: "option", inner: core };
  }

  /** A reference to a name: Array<T>, Record<..>, a declared type, or a Value for a name the file does not declare. */
  function refOf(node, hint) {
    if (!ts.isIdentifier(node.typeName)) fail("qualified type name not translatable");
    const name = node.typeName.text;
    const args = node.typeArguments ?? [];
    if (name === "Array" && args.length === 1) return { kind: "vec", elem: typeOf(args[0], `${hint}Item`, false) };
    if (name === "Record") return { kind: "value" };
    if (NOT_PLAIN.has(name)) fail(`${name} is not plain data`);
    if (args.length > 0) fail(`${name}<...> not translatable (generic)`);
    const entry = C.typeNames.get(name);
    if (!entry) return { kind: "value" };
    lazy(entry);
    if (entry.state === "done") return entry.ty;
    if (entry.state === "busy") fail(`${name}: recursive type not translatable`);
    return fail(`${name}: ${entry.reason}`);
  }

  /** Translates a declared type when it is first needed (a use before its declaration is fine). */
  const lazy = (entry) => {
    if (entry.state === "new") translate(entry);
    return entry;
  };

  /** The type of a declaration (its name is claimed here). */
  const declTy = (entry) => {
    const { name, node } = entry;
    if (!/^[A-Z][A-Za-z0-9]*$/.test(name) || !/[a-z]/.test(name)) fail(`the name ${name} is not a Rust type name`);
    if (node.typeParameters?.length) fail("generic declaration not translatable");
    if (ts.isInterfaceDeclaration(node)) {
      const inherited = [];
      for (const clause of node.heritageClauses ?? []) {
        if (clause.token !== ts.SyntaxKind.ExtendsKeyword) fail("implements not translatable");
        for (const base of clause.types) {
          const bn = base.expression;
          if (!ts.isIdentifier(bn) || base.typeArguments) fail("extends of a non-name or generic type not translatable");
          const entry = C.typeNames.get(bn.text);
          if (!entry) fail(`extends ${bn.text}: not a declared type`);
          lazy(entry);
          if (entry.state !== "done") fail(`extends ${bn.text}: ${entry.reason ?? "recursive type"}`);
          if (entry.ty.kind !== "struct") fail(`extends ${bn.text}: not a struct`);
          inherited.push(...entry.ty.rec.fields);
        }
      }
      return structTy(node.members, claim(name), node, inherited);
    }
    return typeOf(node.type, name, true);
  };

  function translate(entry) {
    entry.state = "busy";
    const savedTop = C.typeTop;
    try {
      C.typeTop = entry.node;
      entry.ty = inFrame(() => declTy(entry));
      entry.state = "done";
    } catch (err) {
      if (!(err instanceof TypeFail)) throw err;
      entry.state = "failed";
      entry.reason = err.message;
    } finally {
      C.typeTop = savedTop;
    }
  }

  /** Declares the names of the module's interfaces and type aliases (before any translation). */
  C.reserveTypeNames = (stmts) => {
    for (const st of stmts) {
      if (!ts.isInterfaceDeclaration(st) && !ts.isTypeAliasDeclaration(st)) continue;
      const name = st.name.text;
      if (C.typeNames.has(name)) {
        C.typeNames.set(name, { state: "failed", name, reason: "declared more than once" });
      } else C.typeNames.set(name, { state: "new", name, node: st });
    }
  };

  /** The result of one declaration of this module: {ok, ty} or {ok: false, reason}. */
  C.typeDeclaration = (st) => {
    const entry = C.typeNames.get(st.name.text);
    lazy(entry);
    return entry.state === "done" ? { ok: true, ty: entry.ty } : { ok: false, reason: entry.reason };
  };

  /** A type this module imports from a followed module (its exported type). */
  C.importType = (local, ty) => {
    C.typeNames.set(local, { state: "done", name: local, ty });
    if (ty.kind === "struct" || ty.kind === "enum") usedType(ty.rec);
  };
  /** A name imported from a followed module that the module does not export: if it is a type, it did not translate. */
  C.hideTypeName = (name) => {
    if (!C.typeNames.has(name)) C.typeNames.set(name, { state: "failed", name, reason: "imported type not translated" });
  };

  /**
   * The type of a parameter or of a return type of a helper, when it is a struct (a declared or an inline object type) or
   * a scalar alias (`type Id = string`). Undefined otherwise (the helper keeps its own kind).
   */
  C.namedType = (typeNode, hint) => {
    if (!ts.isTypeReferenceNode(typeNode) && !ts.isTypeLiteralNode(typeNode)) return undefined;
    const savedTop = C.typeTop;
    C.typeTop = typeNode;
    try {
      const ty = inFrame(() => typeOf(typeNode, hint, false));
      if (ty.kind === "struct" || ty.kind === "str" || ty.kind === "num" || ty.kind === "bool") return ty;
      return undefined;
    } catch (err) {
      if (err instanceof TypeFail) return undefined;
      throw err;
    } finally {
      C.typeTop = savedTop;
    }
  };

  // ---- values ----

  const cloneIfPlace = (v) => (v.place ? `${v.code}.clone()` : v.code);
  const isUndefinedExpr = (node) => {
    const m = unwrap(node);
    return ts.isIdentifier(m) && m.text === "undefined";
  };

  /** Rust code of an expression stored in a field of type `ty`, or null. */
  const fieldCode = (ty, node, scope) => {
    const m = unwrap(node);
    if (ty.kind === "option") {
      if (isUndefinedExpr(m)) return "None";
      const c = fieldCode(ty.inner, m, scope);
      return c === null ? null : `Some(${c})`;
    }
    if (isUndefinedExpr(m)) return null;
    switch (ty.kind) {
      case "str": {
        const v = valueOf(m, scope);
        return v?.kind === "str" ? ownedStr(v.code) : null;
      }
      case "num":
      case "bool": {
        const v = valueOf(m, scope);
        return v?.kind === ty.kind ? v.code : null;
      }
      case "value": {
        const v = valueOf(m, scope);
        return v ? bare(storeCode("value", v)) : null;
      }
      case "struct": {
        if (ts.isObjectLiteralExpression(m)) return structLiteral(m, ty.rec, scope)?.code ?? null;
        const v = valueOf(m, scope);
        return v?.kind === "struct" && v.struct === ty.rec ? cloneIfPlace(v) : null;
      }
      case "enum": {
        const s = resolve(m);
        const variant = typeof s === "string" ? ty.rec.variants.find((x) => x.js === s) : undefined;
        return variant ? `${usedType(ty.rec)}::${variant.rust}` : null;
      }
      case "vec": {
        if (!ts.isArrayLiteralExpression(m)) return null;
        const parts = m.elements.map((e) => fieldCode(ty.elem, e, scope));
        if (parts.some((p) => p === null)) return null;
        return parts.length === 0 ? "Vec::new()" : `vec![${parts.join(", ")}]`;
      }
      default:
        return null;
    }
  };

  /** A struct literal of type `rec`: every member is a field, and every field is given (or optional). Null otherwise. */
  const structLiteral = (node, rec, scope) => {
    const given = new Map();
    for (const p of node.properties) {
      let key;
      let value;
      if (ts.isPropertyAssignment(p) && (ts.isIdentifier(p.name) || ts.isStringLiteral(p.name))) {
        key = p.name.text;
        value = p.initializer;
      } else if (ts.isShorthandPropertyAssignment(p)) {
        key = p.name.text;
        value = p.name;
      } else return null;
      if (given.has(key) || !rec.fields.some((f) => f.js === key)) return null;
      given.set(key, value);
    }
    const parts = [];
    for (const f of rec.fields) {
      const value = given.get(f.js);
      if (value === undefined) {
        if (f.ty.kind !== "option") return null;
        parts.push(`${f.rust}: None`);
        continue;
      }
      const c = fieldCode(f.ty, value, scope);
      if (c === null) return null;
      parts.push(`${f.rust}: ${c}`);
    }
    const body = parts.length === 0 ? "" : ` ${parts.join(", ")} `;
    return { code: `${usedType(rec)} {${body}}`, kind: "struct", struct: rec, place: false };
  };

  /** Rust code of an argument or returned value of struct type `rec` (a literal, or a value of that struct), or null. */
  C.structArg = (node, rec, scope) => {
    const m = unwrap(node);
    if (ts.isObjectLiteralExpression(m)) return structLiteral(m, rec, scope)?.code ?? null;
    const v = valueOf(m, scope);
    return v?.kind === "struct" && v.struct === rec ? cloneIfPlace(v) : null;
  };

  /** A field read of a struct value: typed by the field (see the header). */
  C.fieldValue = (base, js) => {
    const f = base.struct.fields.find((x) => x.js === js);
    if (!f) return null;
    const code = `${recv(base.code)}.${f.rust}`;
    switch (f.ty.kind) {
      case "str": return { code, kind: "str", place: true };
      case "num":
      case "bool": return { code, kind: f.ty.kind };
      case "value": return { code, kind: "value", place: true };
      case "struct": return { code, kind: "struct", struct: f.ty.rec, place: true };
      default: return { code: `serde_json::json!(${code})`, kind: "value" };
    }
  };

  // The functions above are reached through C (C.namedType, C.structArg, C.fieldValue, ...).
  return {};
}
