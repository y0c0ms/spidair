// calls.mjs: calls and property reads as values. Math and JSON functions, string and array methods, `.length`,
// collection reads (has, get), and array callbacks (some, every, filter). Operators are in expressions.mjs.
import { dotted, unwrapNode, isFnNode } from "./ast.mjs";
import { copyKind, isField, Scope } from "./scope.mjs";
import { paren } from "./rust-text.mjs";
import { late } from "./context.mjs";
import { bare, numLit, ownedStr, recv, rsStr, storeCode } from "../port-state.mjs";

/** Installs the call and property translators into the analysis context C. Returns the functions. */
export function installCalls(C) {
  const { ts, rustName, written } = C;
  const { valueOf, condCode, resolve, helperValue } = late(C, ["valueOf", "condCode", "resolve", "helperValue"]);
  const unwrap = (n) => unwrapNode(ts, n);
  const isFn = (n) => isFnNode(ts, n);

  /** Math.floor / round / max / min on numbers. Literal arguments are folded. */
  const mathValue = (fn, args, scope, depth) => {
    const vals = args.map((a) => valueOf(a, scope, depth + 1));
    if (vals.length === 0 || vals.some((v) => !v || v.kind !== "num")) return null;
    if (vals.every((v) => v.lit !== undefined)) {
      const nums = vals.map((v) => v.lit);
      const folded = fn === "floor" ? Math.floor(nums[0]) : fn === "round" ? Math.floor(nums[0] + 0.5)
        : fn === "max" ? Math.max(...nums) : Math.min(...nums);
      const c = numLit(folded);
      return c === undefined ? null : { code: c, kind: "num", lit: folded };
    }
    if (fn === "floor" && vals.length === 1) return { code: `f64::floor(${bare(vals[0].code)})`, kind: "num" };
    if (fn === "round" && vals.length === 1) return { code: `f64::floor(${paren(vals[0].code)} + 0.5)`, kind: "num" };
    if ((fn === "max" || fn === "min") && vals.length >= 1) {
      const f = fn === "max" ? "f64::max" : "f64::min";
      const parts = vals.map((v) => bare(v.code));
      return { code: parts.slice(1).reduce((acc, c) => `${f}(${acc}, ${c})`, parts[0]), kind: "num" };
    }
    return null;
  };

  /** Key of a collection lookup: a literal (&str) or a borrowed String. Null when not a str value. */
  const keyRef = (node, scope) => {
    const v = valueOf(node, scope);
    if (!v || v.kind !== "str") return null;
    return v.lit !== undefined ? v.code : `&${v.code}`;
  };

  /** Owned key for insert and add. Null when not a str value. */
  const keyOwned = (node, scope) => {
    const v = valueOf(node, scope);
    return v && v.kind === "str" ? ownedStr(v.code) : null;
  };

  /** `m.has(k)`, `s.has(k)`, `m.get(k)` (value maps only) as a value. */
  const collectionValue = (call, scope) => {
    const pa = unwrap(call.expression);
    if (!pa || !ts.isPropertyAccessExpression(pa) || !ts.isIdentifier(pa.expression)) return null;
    const e = scope.get(pa.expression.text);
    if (e?.kind !== "field" || !e.coll || call.arguments.length !== 1) return null;
    const target = `self.${e.rust}`;
    const method = pa.name.text;
    if (method === "has") {
      const k = keyRef(call.arguments[0], scope);
      if (k === null) return null;
      return { code: `${target}.${e.coll === "map" ? "contains_key" : "contains"}(${k})`, kind: "bool" };
    }
    if (method === "get" && e.coll === "map" && e.vt === "value") {
      const k = keyRef(call.arguments[0], scope);
      if (k === null) return null;
      return { code: `${target}.get(${k}).cloned().unwrap_or(Value::Null)`, kind: "value" };
    }
    return null;
  };

  /** Property reads: `x.y` on a value (serde_json index, null when missing), `s.length` on a str, `a.length` on an array field. */
  const propValue = (m, scope, depth) => {
    const name = m.name.text;
    const base = valueOf(m.expression, scope, depth + 1);
    if (base && base.kind === "struct") return C.fieldValue(base, name);
    // JavaScript's length of a string or an array: serde_json gives Null for a member of either, so a check on it never held.
    if (name === "length" && base && base.kind === "value") return { code: `js_length(&${base.code})`, kind: "value" };
    if (base && base.kind === "value") return { code: `${recv(base.code)}[${rsStr(name)}]`, kind: "value", place: true };
    if (name === "length" && base && base.kind === "str") {
      return { code: `(${recv(base.code)}.encode_utf16().count() as f64)`, kind: "num" };
    }
    if (name === "length") {
      const inner = unwrap(m.expression);
      if (ts.isCallExpression(inner)) {
        const pa = unwrap(inner.expression);
        // "a,b".split(",").length (a non-empty literal separator, so the counts agree)
        if (ts.isPropertyAccessExpression(pa) && pa.name.text === "split" && inner.arguments.length === 1) {
          const sep = resolve(inner.arguments[0]);
          const recvV = valueOf(pa.expression, scope, depth + 1);
          if (typeof sep === "string" && sep.length > 0 && recvV?.kind === "str") {
            return { code: `(${recv(recvV.code)}.split(${rsStr(sep)}).count() as f64)`, kind: "num" };
          }
        }
        // array.filter(pred).length
        const filt = arrayCallback(inner, scope, depth, "filter");
        if (filt) return { code: `(${filt.iter}.filter(|${filt.bind}| ${filt.pred}).count() as f64)`, kind: "num" };
      }
    }
    return null;
  };

  /**
   * An array-field callback `arr.<method>(x => P)` (method: some, every or filter): {iter, bind, pred, e} with the
   * predicate as Rust bool code over the cloned element `bind`, or null.
   */
  const arrayCallback = (call, scope, depth, method) => {
    const pa = unwrap(call.expression);
    if (!ts.isPropertyAccessExpression(pa) || pa.name.text !== method || call.arguments.length !== 1) return null;
    const arr = unwrap(pa.expression);
    if (!ts.isIdentifier(arr)) return null;
    const e = scope.get(arr.text);
    if (!isField(e) || e.coll !== "array") return null;
    const fn = unwrap(call.arguments[0]);
    if (!isFn(fn) || fn.parameters.length !== 1 || !ts.isIdentifier(fn.parameters[0].name)) return null;
    const pname = fn.parameters[0].name.text;
    const bind = rustName(pname);
    if (!bind || written.has(pname)) return null;
    const inner = new Scope(scope);
    inner.set(pname, { kind: "let", rust: bind, vkind: e.vt, place: !copyKind(e.vt) });
    const body = ts.isBlock(fn.body)
      ? fn.body.statements.length === 1 && ts.isReturnStatement(fn.body.statements[0]) ? fn.body.statements[0].expression : undefined
      : fn.body;
    if (!body) return null;
    const pred = condCode(body, inner, depth + 1);
    if (pred === null) return null;
    // Strings are compared by reference; numbers and values are cloned for the predicate.
    const iter = e.vt === "str" ? `self.${e.rust}.iter()` : `self.${e.rust}.iter().cloned()`;
    return { iter, bind, pred };
  };

  /** Calls: helpers, Math, JSON.stringify, string methods, array some/every/includes. Null when not translatable. */
  const callValue = (call, scope, depth) => {
    const callee = unwrap(call.expression);
    if (ts.isIdentifier(callee) && scope.get(callee.text)?.kind === "helper") return helperValue(call, scope);
    if (!ts.isPropertyAccessExpression(callee)) return null;
    const dn = dotted(ts, callee);
    if (call.arguments.some((a) => ts.isSpreadElement(a))) return null;
    if (dn === "Math.floor" || dn === "Math.round" || dn === "Math.max" || dn === "Math.min") {
      return mathValue(dn.slice(5), call.arguments, scope, depth);
    }
    if (dn === "JSON.stringify" && call.arguments.length === 1) {
      const v = valueOf(call.arguments[0], scope, depth + 1);
      if (!v || !(["str", "bool", "value"].includes(v.kind))) return null;
      return { code: `serde_json::to_string(&${v.code}).unwrap_or_default()`, kind: "str" };
    }
    const method = callee.name.text;
    const coll = unwrap(callee.expression);
    if (ts.isIdentifier(coll) && isField(scope.get(coll.text)) && scope.get(coll.text).coll === "array") {
      const e = scope.get(coll.text);
      if (method === "some" || method === "every") {
        const cb = arrayCallback(call, scope, depth, method);
        if (!cb) return null;
        return { code: `${cb.iter}.${method === "some" ? "any" : "all"}(|${cb.bind}| ${cb.pred})`, kind: "bool" };
      }
      if (method === "includes" && call.arguments.length === 1) {
        const v = valueOf(call.arguments[0], scope, depth + 1);
        const s = storeCode(e.vt, v);
        return s === null ? null : { code: `self.${e.rust}.contains(&${recv(s)})`, kind: "bool" };
      }
      return null;
    }
    const recvV = valueOf(callee.expression, scope, depth + 1);
    if (!recvV || recvV.kind !== "str") return null;
    const r = recv(recvV.code);
    if ((method === "includes" || method === "startsWith" || method === "endsWith") && call.arguments.length === 1) {
      const a = valueOf(call.arguments[0], scope, depth + 1);
      if (!a || a.kind !== "str") return null;
      const pat = a.lit !== undefined ? rsStr(a.lit) : `&${recv(a.code)}`;
      const rustMethod = method === "includes" ? "contains" : method === "startsWith" ? "starts_with" : "ends_with";
      return { code: `${r}.${rustMethod}(${pat})`, kind: "bool" };
    }
    if (call.arguments.length === 0 && method === "trim") return { code: `${r}.trim().to_string()`, kind: "str" };
    // trimStart/trimEnd: the same whitespace rule as trim (Rust White_Space; JS also strips U+FEFF, as for trim).
    if (call.arguments.length === 0 && method === "trimStart") return { code: `${r}.trim_start().to_string()`, kind: "str" };
    if (call.arguments.length === 0 && method === "trimEnd") return { code: `${r}.trim_end().to_string()`, kind: "str" };
    if (call.arguments.length === 0 && method === "toLowerCase") return { code: `${r}.to_lowercase()`, kind: "str" };
    if (call.arguments.length === 0 && method === "toUpperCase") return { code: `${r}.to_uppercase()`, kind: "str" };
    return null;
  };

  return { keyRef, keyOwned, collectionValue, propValue, callValue };
}
