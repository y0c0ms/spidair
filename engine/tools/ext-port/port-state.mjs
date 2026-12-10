// port-state.mjs: closure state of an extension factory, as fields of the generated Rust struct (used by port-analyze.mjs).
//
// Rules (EXT.md section 8):
// - A `let`, or a `const` whose value is not a module-level literal (those are inlined), becomes a field when its type
//   and initializer are translatable:
//     boolean -> bool, number -> f64, string -> String (initializer must be a literal);
//     new Map() / new Set(), optionally typed  -> HashMap<String, V> / HashSet<String>;
//     [] , optionally typed                    -> Vec<T>.
//   V and T come from the annotation or type argument: string, number, boolean map to String, f64, bool. Anything
//   else (objects, unions, any) maps to serde_json::Value.
// - Anything else (objects, calls, unions, `let x;`) is not a field: its name is unavailable in the translated code.
// - A field written by an untranslated statement is unavailable too. port-analyze.mjs decides that (excludeFields).

export const RUST_TYPE = { str: "String", num: "f64", bool: "bool", value: "serde_json::Value" };

/** Rust string literal for a JS string (quotes included). ASCII-only output. */
export function rsStr(s) {
  let out = "";
  for (const ch of s) {
    const code = ch.codePointAt(0);
    if (ch === '"') out += '\\"';
    else if (ch === "\\") out += "\\\\";
    else if (code >= 0x20 && code < 0x7f) out += ch;
    else out += `\\u{${code.toString(16)}}`;
  }
  return `"${out}"`;
}

/** A Rust f64 literal for a finite JS number of moderate size, else undefined. */
export function numLit(n) {
  if (!Number.isFinite(n) || Math.abs(n) >= 1e15) return undefined;
  let s = String(n);
  if (!/[.eE]/.test(s)) s += ".0";
  return n < 0 ? `(${s})` : s;
}

/** Element kind of a type node: "str", "num", "bool", or "value" for anything else (and for no annotation). */
export function kindOfType(ts, node) {
  if (!node) return "value";
  if (node.kind === ts.SyntaxKind.StringKeyword) return "str";
  if (node.kind === ts.SyntaxKind.NumberKeyword) return "num";
  if (node.kind === ts.SyntaxKind.BooleanKeyword) return "bool";
  return "value";
}

const typeName = (ts, node) =>
  node && ts.isTypeReferenceNode(node) && ts.isIdentifier(node.typeName) ? node.typeName.text : undefined;

/** Rust receiver code: simple paths and literals are kept, anything else is parenthesised. */
export const recv = (code) =>
  /^("(?:[^"\\]|\\.)*"|[A-Za-z_][\w.]*|format!\(.*\))$/.test(code) || isWrapped(code) ? code : `(${code})`;

/** Whether `code` is one parenthesised group, e.g. `(if c { a } else { b })`. Parentheses inside string literals are ignored. */
export function isWrapped(code) {
  if (!code.startsWith("(") || !code.endsWith(")")) return false;
  let depth = 0;
  let quoted = false;
  for (let i = 0; i < code.length; i++) {
    const ch = code[i];
    if (quoted) {
      if (ch === "\\") i++;
      else if (ch === '"') quoted = false;
      continue;
    }
    if (ch === '"') quoted = true;
    else if (ch === "(") depth++;
    else if (ch === ")") {
      depth--;
      if (depth === 0 && i < code.length - 1) return false;
    }
  }
  return depth === 0;
}

/** Removes one enclosing pair of parentheses (for let, return and argument positions, where rustc flags them). */
export const bare = (code) => (isWrapped(code) ? code.slice(1, -1) : code);

/** Rust code of an owned String made from a str-kind code (no second to_string). */
export function ownedStr(code) {
  if (code.endsWith(".to_string()") || code.startsWith("format!(")) return code;
  return `${recv(code)}.to_string()`;
}

/** Rust code storing value `v` (a port-analyze value {code, kind, place}) as element kind `vt`, or null. */
export function storeCode(vt, v) {
  if (!v) return null;
  if (vt === "value") {
    if (v.kind === "value") return v.place ? `${v.code}.clone()` : v.code;
    return `serde_json::json!(${v.code})`;
  }
  if (v.kind !== vt) return null;
  return vt === "str" ? ownedStr(v.code) : v.code;
}

function collection(coll, vt) {
  if (coll === "map") return { coll, vt, rust: `HashMap<String, ${RUST_TYPE[vt]}>`, init: "HashMap::new()" };
  if (coll === "set") return { coll, vt: "str", rust: "HashSet<String>", init: "HashSet::new()" };
  return { coll, vt, rust: `Vec<${RUST_TYPE[vt]}>`, init: "Vec::new()" };
}

/**
 * The field shape of a variable declaration, or undefined when it cannot be a field.
 * @param {object} ts the TypeScript module
 * @param {object} decl a VariableDeclaration with an identifier name
 * @param {(node: object) => unknown} resolve literal resolver of port-analyze.mjs (returns a non-JS marker for non-literals)
 * @returns {{coll?: string, vt: string, vkind?: string, rust: string, init: string} | undefined}
 */
export function fieldShape(ts, decl, resolve) {
  const init = decl.initializer;
  const type = decl.type;
  if (!init) return undefined;
  if (ts.isNewExpression(init) && ts.isIdentifier(init.expression)) {
    const cls = init.expression.text;
    if (cls !== "Map" && cls !== "Set") return undefined;
    if ((init.arguments?.length ?? 0) > 0) return undefined;
    if (type && typeName(ts, type) !== cls) return undefined;
    const targs = type ? (type.typeArguments ?? []) : (init.typeArguments ?? []);
    if (cls === "Map") {
      if (targs.length === 0) return collection("map", "value");
      if (targs.length !== 2 || kindOfType(ts, targs[0]) !== "str") return undefined;
      return collection("map", kindOfType(ts, targs[1]));
    }
    if (targs.length > 1 || (targs.length === 1 && kindOfType(ts, targs[0]) !== "str")) return undefined;
    return collection("set", "str");
  }
  if (ts.isArrayLiteralExpression(init)) {
    if (init.elements.length > 0) return undefined;
    let elem;
    if (type) {
      if (ts.isArrayTypeNode(type)) elem = type.elementType;
      else if (typeName(ts, type) === "Array" && type.typeArguments?.length === 1) elem = type.typeArguments[0];
      else return undefined;
    }
    return collection("array", kindOfType(ts, elem));
  }
  const v = resolve(init);
  let kind;
  let code;
  if (typeof v === "boolean") {
    kind = "bool";
    code = String(v);
  } else if (typeof v === "number") {
    kind = "num";
    code = numLit(v);
    if (code === undefined) return undefined;
  } else if (typeof v === "string") {
    kind = "str";
    code = `${rsStr(v)}.to_string()`;
  } else return undefined;
  if (type && kindOfType(ts, type) !== kind) return undefined;
  return { vt: kind, vkind: kind, rust: RUST_TYPE[kind], init: code };
}
