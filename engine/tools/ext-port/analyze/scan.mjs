// scan.mjs: one pass over the source file before translation. Module-level consts, how often each name is declared,
// names written after their declaration, Rust binding names, and the writes made by untranslated code.
import { isWrapper, unwrapNode, walk, isAssignOp, isIncDec } from "./ast.mjs";
import { RESERVED_BINDINGS, RUST_KEYWORDS } from "./constants.mjs";

/**
 * Scans the source file. Returns the lookups the translation uses:
 * - safeConst(name): the initializer of a module-level const declared once in the file, else undefined; a list or an
 *   object that untranslated code changes (`excluded`) has no value that holds everywhere
 * - written: names written after their declaration (assignment, ++, --) anywhere; such a `let` is not translated
 * - snakeOf(name), rustName(jsName): Rust binding name, or undefined when it cannot be bound safely
 * - todoWritten: root names written by untranslated code (filled during translation)
 * - noteWrites(node): records the root names written anywhere below `node` into todoWritten
 * @param {object} ts the typescript module
 * @param {object} sf the SourceFile
 * @param {Set<string>} excluded the names written by untranslated code in an earlier pass
 */
export function scanFile(ts, sf, excluded = new Set()) {
  // Module-level consts (inlined when literal), and how often each name is declared anywhere in the file.
  const consts = new Map();
  for (const st of sf.statements) {
    if (ts.isVariableStatement(st) && st.declarationList.flags & ts.NodeFlags.Const) {
      for (const d of st.declarationList.declarations) {
        if (ts.isIdentifier(d.name) && d.initializer) consts.set(d.name.text, d.initializer);
      }
    }
  }
  const declCount = new Map();
  // Names bound to a list, an object or a collection: a callee that gets one can change it.
  const shared = new Set();
  const isShared = (init) => {
    const n = unwrapNode(ts, init);
    return ts.isArrayLiteralExpression(n) || ts.isObjectLiteralExpression(n) || ts.isNewExpression(n);
  };
  walk(ts, sf, (node) => {
    if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && node.initializer && isShared(node.initializer)) shared.add(node.name.text);
    const named =
      ts.isParameter(node) || ts.isVariableDeclaration(node) || ts.isBindingElement(node) ||
      ts.isFunctionDeclaration(node) || ts.isClassDeclaration(node);
    if (named && node.name && ts.isIdentifier(node.name)) {
      declCount.set(node.name.text, (declCount.get(node.name.text) ?? 0) + 1);
    }
  });
  const safeConst = (name) => {
    if (!consts.has(name) || declCount.get(name) !== 1 || (excluded.has(name) && shared.has(name))) return undefined;
    return consts.get(name);
  };

  // Names written after their declaration (assignment, ++, --) anywhere in the file. Such a `let` is not translated.
  const written = new Set();
  const collectIdents = (node) =>
    walk(ts, node, (n) => {
      if (ts.isIdentifier(n)) written.add(n.text);
    });
  walk(ts, sf, (n) => {
    if (ts.isBinaryExpression(n) && isAssignOp(ts, n.operatorToken.kind)) collectIdents(n.left);
    if (isIncDec(ts, n)) collectIdents(n.operand);
  });

  // Rust binding names: snake_case of the JS name. Names that cannot be bound safely are unavailable.
  const snakeOf = (name) => name.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase();
  const snakeOwners = new Map();
  for (const name of declCount.keys()) {
    const s = snakeOf(name);
    if (!snakeOwners.has(s)) snakeOwners.set(s, new Set());
    snakeOwners.get(s).add(name);
  }
  const rustName = (jsName) => {
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(jsName)) return undefined;
    const s = snakeOf(jsName);
    if (!/^[a-z_][a-z0-9_]*$/.test(s) || RUST_KEYWORDS.has(s) || RESERVED_BINDINGS.has(s)) return undefined;
    if ((snakeOwners.get(s)?.size ?? 1) > 1) return undefined;
    return s;
  };

  // Writes made by untranslated code: the root names of assignment targets (every name of a pattern), ++/--, call
  // receivers (but for the methods that only read), and the lists and objects passed to a call.
  const READS = new Set(["has", "includes", "indexOf", "join", "lastIndexOf", "toString"]);
  const todoWritten = new Set();
  const rootName = (node) => {
    let n = node;
    while (n && (isWrapper(ts, n) || ts.isPropertyAccessExpression(n) || ts.isElementAccessExpression(n))) {
      n = n.expression;
    }
    return n && ts.isIdentifier(n) ? n.text : undefined;
  };
  const noteWrites = (node) =>
    walk(ts, node, (n) => {
      if (ts.isBinaryExpression(n) && isAssignOp(ts, n.operatorToken.kind)) {
        const left = unwrapNode(ts, n.left);
        const r = rootName(left);
        if (r) todoWritten.add(r);
        else if (ts.isArrayLiteralExpression(left) || ts.isObjectLiteralExpression(left)) {
          walk(ts, left, (p) => {
            if (ts.isIdentifier(p)) todoWritten.add(p.text);
          });
        }
      }
      if (isIncDec(ts, n)) {
        const r = rootName(n.operand);
        if (r) todoWritten.add(r);
      }
      if (ts.isCallExpression(n)) {
        for (const a of n.arguments) {
          const r = rootName(a);
          if (r && shared.has(r)) todoWritten.add(r);
        }
      }
      if (ts.isCallExpression(n) && ts.isPropertyAccessExpression(n.expression) && !READS.has(n.expression.name.text)) {
        const r = rootName(n.expression.expression);
        if (r) todoWritten.add(r);
      }
    });

  return { safeConst, written, snakeOf, rustName, todoWritten, noteWrites };
}
