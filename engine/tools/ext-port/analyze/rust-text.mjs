// rust-text.mjs: builds Rust source text (expressions, JSON literals, format! calls) from translated values.
// Pure: no TypeScript API, no analysis state.
import { isWrapped, numLit, ownedStr, rsStr } from "../port-state.mjs";

/** Wraps a Rust expression in parentheses when it contains whitespace (an operator or a spaced macro). */
export const paren = (code) => (/\s/.test(code) && !isWrapped(code) ? `(${code})` : code);

/** Rust code for `!c`, folding literals and double negation. */
export const notCode = (c) => {
  if (c === "true") return "false";
  if (c === "false") return "true";
  if (c.startsWith("!") && !/\s/.test(c)) return c.slice(1);
  return `!${paren(c)}`;
};

/** Four-space indentation of every line. */
export const indent = (lines) => lines.map((l) => `    ${l}`);

/** The Rust text of js_length (see calls.mjs): JavaScript's `.length` of a payload value. */
export const LENGTH_FN = [
  "/// JavaScript's `x.length` of a payload value: UTF-16 units of a string, items of an array, else the member `length`.",
  "fn js_length(value: &Value) -> Value {",
  "    match value {",
  "        Value::String(text) => serde_json::json!(text.encode_utf16().count()),",
  "        Value::Array(items) => serde_json::json!(items.len()),",
  "        other => other[\"length\"].clone(),",
  "    }",
  "}",
];

/** A JSON value (from a literal) as a serde_json::json! / Value expression. */
export const rsJson = (v) => {
  if (v === null) return "null";
  if (typeof v === "boolean") return String(v);
  if (typeof v === "number") return numLit(v);
  if (typeof v === "string") return rsStr(v);
  if (Array.isArray(v)) return `[${v.map(rsJson).join(", ")}]`;
  return `{${Object.entries(v).map(([k, x]) => `${rsStr(k)}: ${rsJson(x)}`).join(", ")}}`;
};

/** Whether a literal value can be written as JSON in Rust (finite numbers only). */
export const jsonable = (v) => {
  if (v === null || typeof v === "boolean" || typeof v === "string") return true;
  if (typeof v === "number") return numLit(v) !== undefined;
  if (Array.isArray(v)) return v.every(jsonable);
  if (typeof v === "object") return Object.values(v).every(jsonable);
  return false;
};

/** A value as a serde_json::Value expression (scalars are wrapped in json!). */
export const toValue = (v) => (v.kind === "value" ? v.code : `serde_json::json!(${v.code})`);

/** A value as the Rust expression returned or stored (strings owned, places cloned). */
export const retCode = (v) => (v.kind === "str" ? ownedStr(v.code) : (v.kind === "value" || v.kind === "struct") && v.place ? `${v.code}.clone()` : v.code);

/** One format! for a string sum. Literal parts are folded into the format string. */
export const concatCode = (vals) => {
  if (vals.every((v) => v.lit !== undefined)) {
    const s = vals.map((v) => v.lit).join("");
    return { code: rsStr(s), kind: "str", lit: s };
  }
  let fmt = "";
  const args = [];
  for (const v of vals) {
    if (v.lit !== undefined) fmt += String(v.lit).replace(/[{}]/g, (c) => c + c);
    else if (/^[a-z_][a-z0-9_]*$/.test(v.code)) fmt += `{${v.code}}`;
    else {
      fmt += "{}";
      args.push(v.code);
    }
  }
  return { code: `format!(${rsStr(fmt)}${args.map((a) => `, ${a}`).join("")})`, kind: "str" };
};

/** A `let` whose name is not used later in its block gets `let _ = name;` (no #[allow] needed). */
export const withUnusedGuards = (lines) => {
  const out = [];
  lines.forEach((line, i) => {
    out.push(line);
    const m = /^(\s*)let ([a-z_][a-z0-9_]*) = /.exec(line);
    if (!m) return;
    const [, ind, name] = m;
    const re = new RegExp(`\\b${name}\\b`);
    let used = false;
    for (let j = i + 1; j < lines.length && !used; j++) {
      const l = lines[j];
      if (l.trim() === "") continue;
      if (/^\s*/.exec(l)[0].length < ind.length) break;
      if (l.trimStart().startsWith("//")) continue;
      used = re.test(l);
    }
    if (!used) out.push(`${ind}let _ = ${name};`);
  });
  return out;
};
