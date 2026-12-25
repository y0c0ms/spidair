// ast.mjs: walks and node tests over the TypeScript AST. Every function takes the typescript module `ts` first.

/** Parentheses, `as`, `!` and `satisfies` wrappers (transparent for translation). */
export const isWrapper = (ts, n) =>
  ts.isParenthesizedExpression(n) || ts.isAsExpression(n) || ts.isNonNullExpression(n) ||
  (ts.isSatisfiesExpression && ts.isSatisfiesExpression(n));

/** The node below any wrappers. */
export function unwrapNode(ts, node) {
  let n = node;
  while (n && isWrapper(ts, n)) n = n.expression;
  return n;
}

/** Whether a node is `undefined` (through wrappers). */
export function isUndefinedIdentNode(ts, node) {
  const m = node && unwrapNode(ts, node);
  return m !== undefined && ts.isIdentifier(m) && m.text === "undefined";
}

/** Whether a node is an arrow or function expression (through wrappers). */
export function isFnNode(ts, node) {
  const m = node && unwrapNode(ts, node);
  return m !== undefined && (ts.isArrowFunction(m) || ts.isFunctionExpression(m));
}

/** The operand of `await` chains (through wrappers). */
export function unwrapAwaitNode(ts, n) {
  let m = unwrapNode(ts, n);
  while (ts.isAwaitExpression(m)) m = unwrapNode(ts, m.expression);
  return m;
}

/** Dotted name of an identifier or property chain (`ctx?.ui?.notify` gives "ctx.ui.notify"), else undefined. */
export function dotted(ts, node) {
  if (ts.isIdentifier(node)) return node.text;
  if (ts.isPropertyAccessExpression(node)) {
    const left = dotted(ts, node.expression);
    return left === undefined ? undefined : `${left}.${node.name.text}`;
  }
  return undefined;
}

/** Visits every node of `root` (depth first), calling `fn(node)`. */
export function walk(ts, root, fn) {
  const visit = (node) => {
    fn(node);
    ts.forEachChild(node, visit);
  };
  visit(root);
}

/** The outermost Block nodes below `node` (a Block is not descended into). */
export function outermostBlocks(ts, node) {
  const out = [];
  const visit = (n) => {
    ts.forEachChild(n, (child) => {
      if (ts.isBlock(child)) out.push(child);
      else visit(child);
    });
  };
  visit(node);
  return out;
}

/** The statements of a block, or the single statement as a list. */
export const blockStmts = (ts, node) => (ts.isBlock(node) ? [...node.statements] : [node]);

/** Names declared anywhere below `node`. */
export function declaredNames(ts, node) {
  const names = new Set();
  walk(ts, node, (n) => {
    if ((ts.isVariableDeclaration(n) || ts.isBindingElement(n) || ts.isParameter(n) ||
      ts.isFunctionDeclaration(n) || ts.isClassDeclaration(n)) && n.name && ts.isIdentifier(n.name)) {
      names.add(n.name.text);
    }
  });
  return names;
}

/** Names a statement declares at its own level (not inside nested functions or blocks). */
export function topDeclaredNames(ts, st) {
  const names = new Set();
  if (ts.isVariableStatement(st)) {
    for (const d of st.declarationList.declarations) {
      if (ts.isIdentifier(d.name)) names.add(d.name.text);
      else for (const n of declaredNames(ts, d.name)) names.add(n);
    }
  } else if ((ts.isFunctionDeclaration(st) || ts.isClassDeclaration(st)) && st.name) names.add(st.name.text);
  return names;
}

/** Whether a statement is a translated helper declaration, or the default export of the entry point. */
export const hasDefault = (ts, st) =>
  ts.canHaveModifiers(st) && (ts.getModifiers(st) ?? []).some((m) => m.kind === ts.SyntaxKind.DefaultKeyword);

/** Assignment operators (=, +=, ...). */
export const isAssignOp = (ts, k) => k >= ts.SyntaxKind.FirstAssignment && k <= ts.SyntaxKind.LastAssignment;

/** `++` and `--`, prefix or postfix. */
export const isIncDec = (ts, n) =>
  (ts.isPrefixUnaryExpression(n) || ts.isPostfixUnaryExpression(n)) &&
  (n.operator === ts.SyntaxKind.PlusPlusToken || n.operator === ts.SyntaxKind.MinusMinusToken);

// Calls that make a function a factory body (a subscription or a registration).
const FACTORY_CALLS = new Set(["pi.on", "pi.registerCommand", "pi.registerTool"]);

/** Whether a node contains a factory call (pi.on, pi.registerCommand, pi.registerTool). */
export function containsHandler(ts, node) {
  let found = false;
  walk(ts, node, (n) => {
    if (!found && ts.isCallExpression(n) && FACTORY_CALLS.has(dotted(ts, n.expression))) found = true;
  });
  return found;
}

/** Whether a statement can leave the factory body: a return or throw outside nested functions. */
export function exitsFactory(ts, stmt) {
  let found = false;
  const visit = (n) => {
    if (found || ts.isFunctionLike(n) || ts.isClassLike(n)) return;
    if (ts.isReturnStatement(n) || ts.isThrowStatement(n)) found = true;
    ts.forEachChild(n, visit);
  };
  visit(stmt);
  return found;
}
