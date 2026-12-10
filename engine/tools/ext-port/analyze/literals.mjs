// literals.mjs: literal values (resolve, literalOf) and the string and JSON arguments of effects.
import { isUndefinedIdentNode, isWrapper, unwrapNode } from "./ast.mjs";
import { NOPE } from "./constants.mjs";
import { jsonable, rsJson } from "./rust-text.mjs";
import { late } from "./context.mjs";
import { numLit, ownedStr, rsStr } from "../port-state.mjs";

/** Installs the literal and argument translators into the analysis context C. Returns the functions. */
export function installLiterals(C) {
  const { ts, safeConst } = C;
  const { valueOf, condCode } = late(C, ["valueOf", "condCode"]);
  const unwrap = (n) => unwrapNode(ts, n);
  const isUndefinedIdent = (n) => isUndefinedIdentNode(ts, n);

  /** Resolves a literal-like expression to a JS value, or NOPE. */
  const resolve = (node, depth = 0) => {
    if (!node || depth > 25) return NOPE;
    if (isWrapper(ts, node)) return resolve(node.expression, depth + 1);
    if (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node)) return node.text;
    if (ts.isNumericLiteral(node)) return Number(node.text);
    if (node.kind === ts.SyntaxKind.TrueKeyword) return true;
    if (node.kind === ts.SyntaxKind.FalseKeyword) return false;
    if (node.kind === ts.SyntaxKind.NullKeyword) return null;
    if (ts.isPrefixUnaryExpression(node) && node.operator === ts.SyntaxKind.MinusToken && ts.isNumericLiteral(node.operand)) {
      return -Number(node.operand.text);
    }
    if (ts.isIdentifier(node)) {
      const init = safeConst(node.text);
      return init === undefined ? NOPE : resolve(init, depth + 1);
    }
    if (ts.isTemplateExpression(node)) {
      let out = node.head.text;
      for (const span of node.templateSpans) {
        const v = resolve(span.expression, depth + 1);
        if (v === NOPE || v === null || typeof v === "object") return NOPE;
        out += String(v) + span.literal.text;
      }
      return out;
    }
    if (ts.isArrayLiteralExpression(node)) {
      const out = [];
      for (const el of node.elements) {
        const v = resolve(el, depth + 1);
        if (v === NOPE) return NOPE;
        out.push(v);
      }
      return out;
    }
    if (ts.isObjectLiteralExpression(node)) {
      const out = {};
      for (const p of node.properties) {
        if (!ts.isPropertyAssignment(p) || !(ts.isIdentifier(p.name) || ts.isStringLiteral(p.name))) return NOPE;
        const v = resolve(p.initializer, depth + 1);
        if (v === NOPE) return NOPE;
        out[p.name.text] = v;
      }
      return out;
    }
    return NOPE;
  };

  // A literal expression as a typed Rust value, or undefined.
  const literalOf = (node) => {
    const v = resolve(node);
    if (typeof v === "string") return { code: rsStr(v), kind: "str", lit: v };
    if (typeof v === "boolean") return { code: String(v), kind: "bool", lit: v };
    if (typeof v === "number") {
      const c = numLit(v);
      return c === undefined ? undefined : { code: c, kind: "num", lit: v };
    }
    if (v === null) return { code: "Value::Null", kind: "value", lit: null };
    return undefined;
  };

  /** String argument: a static string, or a translatable string expression. Returns Rust code or null. */
  const strArg = (node, scope) => {
    const s = resolve(node);
    if (typeof s === "string") return rsStr(s);
    const v = valueOf(node, scope);
    return v && v.kind === "str" ? v.code : null;
  };

  /** pi.sendMessage options: {triggerTurn} only. Returns the Rust bool code (default false), or null. */
  const triggerArg = (node, scope) => {
    if (isUndefinedIdent(node)) return "false";
    const o = resolve(node);
    if (o === null) return "false";
    if (o !== NOPE) {
      if (typeof o !== "object" || Array.isArray(o) || !Object.keys(o).every((k) => k === "triggerTurn")) return null;
      return String(Boolean(o.triggerTurn));
    }
    const m = unwrap(node);
    if (!ts.isObjectLiteralExpression(m)) return null;
    let out = "false";
    for (const p of m.properties) {
      let key;
      let valueNode;
      if (ts.isPropertyAssignment(p) && (ts.isIdentifier(p.name) || ts.isStringLiteral(p.name))) {
        key = p.name.text;
        valueNode = p.initializer;
      } else if (ts.isShorthandPropertyAssignment(p)) {
        key = p.name.text;
        valueNode = p.name;
      } else return null;
      if (key !== "triggerTurn") return null;
      const c = condCode(valueNode, scope);
      if (c === null) return null;
      out = c;
    }
    return out;
  };

  /** The initializer of property `key` of an object literal, or undefined. */
  const propOf = (obj, key) => {
    for (const p of obj.properties) {
      if (ts.isPropertyAssignment(p) && (ts.isIdentifier(p.name) || ts.isStringLiteral(p.name)) && p.name.text === key) {
        return p.initializer;
      }
    }
    return undefined;
  };

  /** A JSON value as Rust code (serde_json::Value), for data arguments. undefined becomes Null. Null when not translatable. */
  const jsonOf = (node, scope) => {
    if (isUndefinedIdent(node)) return "Value::Null";
    const s = resolve(node);
    if (s !== NOPE) {
      if (!jsonable(s)) return null;
      return s === null ? "Value::Null" : `serde_json::json!(${rsJson(s)})`;
    }
    const v = valueOf(node, scope);
    if (!v) return null;
    if (v.kind === "value") return v.place ? `${v.code}.clone()` : v.code;
    return `serde_json::json!(${v.code})`;
  };

  /** pi.sendUserMessage deliver option: {deliverAs} only. Returns Rust Option code, or null. */
  const deliverArg = (node, scope) => {
    if (isUndefinedIdent(node) || resolve(node) === null) return "None";
    const m = unwrap(node);
    if (!ts.isObjectLiteralExpression(m) || m.properties.length !== 1) return null;
    const dv = propOf(m, "deliverAs");
    if (!dv) return null;
    const s = strArg(dv, scope);
    return s === null ? null : `Some(${ownedStr(s)})`;
  };

  return { resolve, literalOf, strArg, triggerArg, propOf, jsonOf, deliverArg };
}
