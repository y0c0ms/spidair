// state.mjs: closure state of the factory and module level (let/const), as fields of the generated struct.
import { topDeclaredNames } from "./ast.mjs";
import { NOPE } from "./constants.mjs";
import { UNAVAILABLE } from "./scope.mjs";
import { late } from "./context.mjs";
import { fieldShape } from "../port-state.mjs";

/** Installs the state declaration into the analysis context C. Returns the functions. */
export function installState(C) {
  const { ts, safeConst, excluded, rustName, fields, usedFields } = C;
  const { resolve } = late(C, ["resolve"]);

  /** A module-level `const x = <literal>` with one declaration, whose value is inlined wherever x is read. */
  const isInlinedConst = (st) => {
    if (!ts.isVariableStatement(st) || st.declarationList.declarations.length !== 1) return false;
    const d = st.declarationList.declarations[0];
    return (st.declarationList.flags & ts.NodeFlags.Const) !== 0 && ts.isIdentifier(d.name) &&
      safeConst(d.name.text) !== undefined && resolve(d.initializer) !== NOPE;
  };

  /**
   * Declares the state of one statement list (module level or a factory body). Translatable `let`/`const` become fields
   * in `scope`; the statements that became fields are returned (they emit no code); every other declared name is
   * unavailable.
   */
  const declareState = (stmts, scope, moduleLevel) => {
    const stateStmts = new Set();
    for (const st of stmts) {
      if (ts.isVariableStatement(st) && st.declarationList.declarations.length === 1) {
        const list = st.declarationList;
        const d = list.declarations[0];
        const isConst = (list.flags & ts.NodeFlags.Const) !== 0;
        const isLet = (list.flags & ts.NodeFlags.Let) !== 0;
        const literalConst = moduleLevel && isConst && resolve(d.initializer) !== NOPE;
        if ((isConst || isLet) && ts.isIdentifier(d.name) && !literalConst && !excluded.has(d.name.text)) {
          const shape = fieldShape(ts, d, resolve);
          const rust = shape ? rustName(d.name.text) : undefined;
          if (shape && rust && !usedFields.has(rust)) {
            usedFields.add(rust);
            fields.push({ js: d.name.text, rust, type: shape.rust, init: shape.init, coll: shape.coll });
            scope.set(d.name.text, { kind: "field", rust, vkind: shape.vkind, coll: shape.coll, vt: shape.vt });
            stateStmts.add(st);
            continue;
          }
        }
      }
      if (moduleLevel && isInlinedConst(st)) continue;
      for (const n of topDeclaredNames(ts, st)) scope.set(n, UNAVAILABLE);
    }
    return stateStmts;
  };

  return { isInlinedConst, declareState };
}
