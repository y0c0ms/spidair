// expressions.mjs: translatable expressions (valueOf) and conditions (condCode). Operators, ternaries, templates,
// object literals and variable reads. Calls and property reads are in calls.mjs.
import { unwrapNode } from "./ast.mjs";
import { copyKind } from "./scope.mjs";
import { notCode, paren, concatCode, toValue } from "./rust-text.mjs";
import { SCALAR_KINDS, SCALAR_OR_VALUE, TERNARY_KINDS } from "./constants.mjs";
import { late } from "./context.mjs";
import { bare, ownedStr, recv, rsStr } from "../port-state.mjs";

/** Installs the expression translators into the analysis context C. Returns the functions. */
export function installExpressions(C) {
  const { ts } = C;
  const { resolve, literalOf } = late(C, ["resolve", "literalOf"]);
  const { callValue, propValue, collectionValue } = late(C, ["callValue", "propValue", "collectionValue"]);
  const unwrap = (n) => unwrapNode(ts, n);

  const COMPARE_OPS = new Map([
    [ts.SyntaxKind.EqualsEqualsEqualsToken, "==="],
    [ts.SyntaxKind.ExclamationEqualsEqualsToken, "!=="],
    [ts.SyntaxKind.EqualsEqualsToken, "=="],
    [ts.SyntaxKind.ExclamationEqualsToken, "!="],
    [ts.SyntaxKind.LessThanToken, "<"],
    [ts.SyntaxKind.GreaterThanToken, ">"],
    [ts.SyntaxKind.LessThanEqualsToken, "<="],
    [ts.SyntaxKind.GreaterThanEqualsToken, ">="],
  ]);

  /** A payload field read: `event.payload["field"]`. */
  const payloadRef = (field) => ({ code: `event.payload[${rsStr(field)}]`, kind: "value", place: true });

  /**
   * Rust code of a translatable expression, as {code, kind, lit?, place?}, or null. Part 2 forms are tried first
   * (ternary, template, property reads on values, calls on Math, JSON, strings and arrays); the rest is valueOfBase.
   */
  const valueOf = (node, scope, depth = 0) => {
    if (!node || depth > 40) return null;
    const m = unwrap(node);
    if (ts.isConditionalExpression(m)) return ternaryValue(m, scope, depth + 1);
    if (ts.isTemplateExpression(m)) return templateValue(m, scope, depth + 1);
    if (ts.isObjectLiteralExpression(m)) return objectValue(m, scope, depth + 1);
    if (ts.isCallExpression(m)) {
      const v = callValue(m, scope, depth + 1);
      if (v) return v;
    }
    if (ts.isPropertyAccessExpression(m)) {
      const v = propValue(m, scope, depth + 1);
      if (v) return v;
    }
    return valueOfBase(node, scope, depth);
  };

  /** `c ? a : b` as a Rust if expression; both arms have the same kind (str, num, bool or value). */
  const ternaryValue = (m, scope, depth) => {
    const c = condCode(m.condition, scope, depth + 1);
    if (c === null) return null;
    const a = valueOf(m.whenTrue, scope, depth + 1);
    const b = valueOf(m.whenFalse, scope, depth + 1);
    if (!a || !b || a.kind !== b.kind || !TERNARY_KINDS.has(a.kind)) return null;
    const arm = (v) => (v.kind === "str" ? ownedStr(v.code) : v.kind === "value" && v.place ? `${v.code}.clone()` : v.code);
    return { code: `(if ${c} { ${bare(arm(a))} } else { ${bare(arm(b))} })`, kind: a.kind };
  };

  /** A template literal with substitutions: format! with str, num or bool parts. */
  const templateValue = (m, scope, depth) => {
    const parts = [{ lit: m.head.text }];
    for (const span of m.templateSpans) {
      const v = valueOf(span.expression, scope, depth + 1);
      if (!v || !SCALAR_KINDS.has(v.kind)) return null;
      parts.push(v, { lit: span.literal.text });
    }
    return concatCode(parts);
  };

  /** An object literal with translatable members, as serde_json::json!. */
  const objectValue = (m, scope, depth) => {
    const fields = [];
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
      const v = valueOf(valueNode, scope, depth + 1);
      if (!v || (!SCALAR_OR_VALUE.has(v.kind) && v.kind !== "struct")) return null;
      fields.push(`${rsStr(key)}: ${toValue(v)}`);
    }
    return { code: `serde_json::json!({${fields.join(", ")}})`, kind: "value" };
  };

  /** `a ?? b` (value left side), `-`, `*`, `/`, `%` on numbers, `+` on numbers, and `typeof x === "t"`. */
  const binaryExtra = (node, scope, depth) => {
    const op = node.operatorToken.kind;
    if (op === ts.SyntaxKind.QuestionQuestionToken) {
      const l = valueOf(node.left, scope, depth + 1);
      const r = valueOf(node.right, scope, depth + 1);
      if (!l || !r || l.kind !== "value" || !SCALAR_OR_VALUE.has(r.kind)) return null;
      const own = l.place ? `${l.code}.clone()` : l.code;
      return { code: `match ${own} { Value::Null => ${toValue(r)}, other => other }`, kind: "value" };
    }
    if (op === ts.SyntaxKind.MinusToken || op === ts.SyntaxKind.AsteriskToken || op === ts.SyntaxKind.SlashToken || op === ts.SyntaxKind.PercentToken) {
      const l = valueOf(node.left, scope, depth + 1);
      const r = valueOf(node.right, scope, depth + 1);
      if (!l || !r || l.kind !== "num" || r.kind !== "num") return null;
      const sym = { [ts.SyntaxKind.MinusToken]: "-", [ts.SyntaxKind.AsteriskToken]: "*", [ts.SyntaxKind.SlashToken]: "/", [ts.SyntaxKind.PercentToken]: "%" }[op];
      return { code: `(${paren(l.code)} ${sym} ${paren(r.code)})`, kind: "num" };
    }
    if (op === ts.SyntaxKind.PlusToken) {
      const leaves = [];
      const collect = (n) => {
        const m = unwrap(n);
        if (ts.isBinaryExpression(m) && m.operatorToken.kind === ts.SyntaxKind.PlusToken) {
          collect(m.left);
          collect(m.right);
        } else leaves.push(n);
      };
      collect(node);
      const vals = leaves.map((l) => valueOf(l, scope, depth + 1));
      if (vals.every((v) => v && v.kind === "num")) {
        return { code: `(${vals.map((v) => paren(v.code)).join(" + ")})`, kind: "num" };
      }
      return undefined;
    }
    const eq = op === ts.SyntaxKind.EqualsEqualsEqualsToken || op === ts.SyntaxKind.EqualsEqualsToken;
    const ne = op === ts.SyntaxKind.ExclamationEqualsEqualsToken || op === ts.SyntaxKind.ExclamationEqualsToken;
    if (eq || ne) {
      const tl = unwrap(node.left);
      const tr = unwrap(node.right);
      const tnode = ts.isTypeOfExpression(tl) ? tl : ts.isTypeOfExpression(tr) ? tr : undefined;
      if (!tnode) return undefined;
      const want = resolve(tnode === tl ? node.right : node.left);
      if (typeof want !== "string") return null;
      const v = valueOf(tnode.expression, scope, depth + 1);
      if (!v) return null;
      let truth;
      if (v.kind === "str" || v.kind === "num" || v.kind === "bool") {
        const jsType = { str: "string", num: "number", bool: "boolean" }[v.kind];
        truth = want === jsType ? "true" : "false";
      } else if (v.kind === "value") {
        const test = { string: "is_string", number: "is_number", boolean: "is_boolean" }[want];
        if (!test) return null;
        truth = `${recv(v.code)}.${test}()`;
      } else return null;
      if (truth === "true" || truth === "false") {
        const flip = ne ? (truth === "true" ? "false" : "true") : truth;
        return { code: flip, kind: "bool", lit: flip === "true" };
      }
      return { code: ne ? `!${truth}` : truth, kind: "bool" };
    }
    return undefined;
  };

  /** Rust code of a translatable expression (base forms), or null. */
  const valueOfBase = (node, scope, depth = 0) => {
    if (!node || depth > 40) return null;
    const lit = literalOf(node);
    if (lit) return lit;
    const m = unwrap(node);
    if (ts.isIdentifier(m)) {
      const e = scope.get(m.text);
      if (e?.kind === "let") return e.struct ? { code: e.rust, kind: e.vkind, place: e.place, struct: e.struct } : { code: e.rust, kind: e.vkind, place: e.place };
      if (e?.kind === "payload") return payloadRef(e.field);
      if (e?.kind === "modconst") return e.value; // a literal const of an imported module, inlined (module.mjs)
      if (e?.kind === "field" && !e.coll) return { code: `self.${e.rust}`, kind: e.vkind, place: !copyKind(e.vkind) };
      return null;
    }
    if (ts.isPropertyAccessExpression(m) && ts.isIdentifier(m.expression)) {
      const e = scope.get(m.expression.text);
      if (e?.kind === "root") return payloadRef(m.name.text);
      if (e?.kind === "field" && e.coll) {
        const name = m.name.text;
        if ((name === "length" && e.coll === "array") || (name === "size" && e.coll !== "array")) {
          return { code: `(self.${e.rust}.len() as f64)`, kind: "num" };
        }
      }
      return null;
    }
    if (ts.isPrefixUnaryExpression(m) && m.operator === ts.SyntaxKind.ExclamationToken) {
      const c = condCode(m.operand, scope, depth + 1);
      return c === null ? null : { code: notCode(c), kind: "bool" };
    }
    if (ts.isBinaryExpression(m)) return binaryValue(m, scope, depth + 1);
    if (ts.isCallExpression(m)) return collectionValue(m, scope);
    return null;
  };

  const binaryValue = (node, scope, depth) => {
    const extra = binaryExtra(node, scope, depth);
    if (extra !== undefined) return extra;
    const op = node.operatorToken.kind;
    if (op === ts.SyntaxKind.PlusToken) {
      const leaves = [];
      const collect = (n) => {
        const m = unwrap(n);
        if (ts.isBinaryExpression(m) && m.operatorToken.kind === ts.SyntaxKind.PlusToken) {
          collect(m.left);
          collect(m.right);
        } else leaves.push(n);
      };
      collect(node);
      const vals = leaves.map((l) => valueOf(l, scope, depth + 1));
      if (vals.some((v) => !v || v.kind !== "str")) return null;
      return concatCode(vals);
    }
    if (op === ts.SyntaxKind.AmpersandAmpersandToken || op === ts.SyntaxKind.BarBarToken) {
      const l = valueOf(node.left, scope, depth + 1);
      const r = valueOf(node.right, scope, depth + 1);
      if (!l || !r || l.kind !== "bool" || r.kind !== "bool") return null;
      return { code: `${paren(l.code)} ${op === ts.SyntaxKind.AmpersandAmpersandToken ? "&&" : "||"} ${paren(r.code)}`, kind: "bool" };
    }
    const cmp = COMPARE_OPS.get(op);
    if (cmp) return compareCode(cmp, node.left, node.right, scope, depth + 1);
    return null;
  };

  /** A comparison as a bool value. Loose equality is only translated for same-kind operands or a null operand. */
  const compareCode = (op, lnode, rnode, scope, depth) => {
    const L = valueOf(lnode, scope, depth + 1);
    const R = valueOf(rnode, scope, depth + 1);
    if (!L || !R || L.kind === "struct" || R.kind === "struct") return null;
    if (op === "===" || op === "!==" || op === "==" || op === "!=") {
      const strict = op === "===" || op === "!==";
      const negate = op.startsWith("!");
      if (!strict && !((L.kind === R.kind && L.kind !== "value") || L.lit === null || R.lit === null)) return null;
      const eq = negate ? "!=" : "==";
      if (L.kind === "num" && R.kind === "num") return { code: `${L.code} ${eq} ${R.code}`, kind: "bool" };
      if (L.kind === "num" || R.kind === "num") {
        if (L.kind === "value" || R.kind === "value") {
          const [v, n] = L.kind === "value" ? [L, R] : [R, L];
          const test = `${v.code}.as_f64().is_some_and(|jsn| jsn == ${n.code})`;
          return { code: negate ? `!${test}` : test, kind: "bool" };
        }
      }
      if (L.kind === "str" && R.kind === "str") return { code: `${L.code} ${eq} ${R.code}`, kind: "bool" };
      if (L.kind === "value" && R.kind === "value") return { code: `${L.code} ${eq} ${R.code}`, kind: "bool" };
      return { code: `${toValue(L)} ${eq} ${toValue(R)}`, kind: "bool" };
    }
    // Ordered comparison: numbers only (a payload value is compared through as_f64, which is None for non-numbers).
    if (L.kind === "num" && R.kind === "num") return { code: `${L.code} ${op} ${R.code}`, kind: "bool" };
    if (L.kind === "value" && R.kind === "num") {
      return { code: `${L.code}.as_f64().is_some_and(|jsn| jsn ${op} ${R.code})`, kind: "bool" };
    }
    if (L.kind === "num" && R.kind === "value") {
      return { code: `${R.code}.as_f64().is_some_and(|jsn| ${L.code} ${op} jsn)`, kind: "bool" };
    }
    return null;
  };

  /** A condition as Rust bool code (JavaScript truthiness), or null. */
  function condCode(node, scope, depth = 0) {
    if (!node || depth > 40) return null;
    const m = unwrap(node);
    if (ts.isPrefixUnaryExpression(m) && m.operator === ts.SyntaxKind.ExclamationToken) {
      const c = condCode(m.operand, scope, depth + 1);
      return c === null ? null : notCode(c);
    }
    if (ts.isBinaryExpression(m) && (m.operatorToken.kind === ts.SyntaxKind.AmpersandAmpersandToken ||
      m.operatorToken.kind === ts.SyntaxKind.BarBarToken)) {
      const l = condCode(m.left, scope, depth + 1);
      const r = condCode(m.right, scope, depth + 1);
      if (l === null || r === null) return null;
      const op = m.operatorToken.kind === ts.SyntaxKind.AmpersandAmpersandToken ? "&&" : "||";
      return `${paren(l)} ${op} ${paren(r)}`;
    }
    const v = valueOf(m, scope, depth + 1);
    if (!v) return null;
    switch (v.kind) {
      case "bool":
        return v.code;
      case "str":
        if (v.lit !== undefined) return v.lit.length > 0 ? "true" : "false";
        return `!${recv(v.code)}.is_empty()`;
      case "num":
        if (v.lit === undefined) return null;
        return v.lit !== 0 && !Number.isNaN(v.lit) ? "true" : "false";
      case "value":
        if (v.lit !== undefined) return "false";
        return `truthy(&${v.code})`;
      default:
        return null;
    }
  }

  return { valueOf, condCode };
}
