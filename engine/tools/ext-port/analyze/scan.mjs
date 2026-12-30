// scan.mjs: one pass over the source file before translation. Module-level consts, how often each name is declared,
// names written after their declaration, Rust binding names, and the writes made by untranslated code.
import { isWrapper, walk, isAssignOp, isIncDec } from "./ast.mjs";
import { RESERVED_BINDINGS, RUST_KEYWORDS } from "./constants.mjs";

/**
 * Scans the source file. Returns the lookups the translation uses:
 * - safeConst(name): the initializer of a module-level const declared once in the file, else undefined
 * - written: names written after their declaration (assignment, ++, --) anywhere; such a `let` is not translated
 * - snakeOf(name), rustName(jsName): Rust binding name, or undefined when it cannot be bound safely
 * - todoWritten: root names written by untranslated code (filled during translation)
 * - noteWrites(node): records the root names written anywhere below `node` into todoWritten
 * @param {object} ts the typescript module
 * @param {object} sf the SourceFile
 */
export function scanFile(ts, sf) {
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
  walk(ts, sf, (node) => {
    const named =
      ts.isParameter(node) || ts.isVariableDeclaration(node) || ts.isBindingElement(node) ||
      ts.isFunctionDeclaration(node) || ts.isClassDeclaration(node);
    if (named && node.name && ts.isIdentifier(node.name)) {
      declCount.set(node.name.text, (declCount.get(node.name.text) ?? 0) + 1);
    }
  });
  const safeConst = (name) => {
    if (!consts.has(name) || declCount.get(name) !== 1) return undefined;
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

  // Writes made by untranslated code: the root names of assignment targets, ++/--, and call receivers.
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
        const r = rootName(n.left);
        if (r) todoWritten.add(r);
      }
      if (isIncDec(ts, n)) {
        const r = rootName(n.operand);
        if (r) todoWritten.add(r);
      }
      if (ts.isCallExpression(n) && ts.isPropertyAccessExpression(n.expression)) {
        const r = rootName(n.expression.expression);
        if (r) todoWritten.add(r);
      }
    });

  return { safeConst, written, snakeOf, rustName, todoWritten, noteWrites };
}
