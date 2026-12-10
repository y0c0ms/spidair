// handlers.mjs: handler and factory bodies. pi.on subscriptions become handler methods, pi.registerCommand becomes a
// command handler, the factory body feeds load(), and module-level statements feed the header (TODO).
import { containsHandler, declaredNames, dotted, hasDefault, isFnNode, outermostBlocks, unwrapNode, exitsFactory } from "./ast.mjs";
import { Scope, UNAVAILABLE, unavailable } from "./scope.mjs";
import { mergeInto, statsOf } from "./stats.mjs";
import { withUnusedGuards } from "./rust-text.mjs";
import { late } from "./context.mjs";
import { rsStr } from "../port-state.mjs";

/** Installs the handler and factory translators into the analysis context C. Returns the functions. */
export function installHandlers(C) {
  const { ts, sf, events, lineOf, stmtLines, written, handlers, commands, loadLines, moduleTodo, totals, tsEvents, unknownEvents, translated, count } = C;
  const { resolve, propOf, statementCode, returnValue, todoStmt, translateBlock, translateStatement, categoryOf } = late(C, [
    "resolve", "propOf", "statementCode", "returnValue", "todoStmt", "translateBlock", "translateStatement", "categoryOf",
  ]);
  const { declareState, isInlinedConst } = late(C, ["declareState", "isInlinedConst"]);
  const { declareHelpers, ensureHelper, paramRoleOf } = late(C, ["declareHelpers", "ensureHelper", "paramRoleOf"]);
  const { bindModuleImport } = late(C, ["bindModuleImport"]);
  const unwrap = (n) => unwrapNode(ts, n);
  const isFn = (n) => isFnNode(ts, n);

  /** Binds the parameters of a handler (or command: args, ctx). The first handler parameter is the payload. */
  const bindParams = (fn, root, ctxNames, isCommand) => {
    const [p0, p1] = fn.parameters;
    if (p0) {
      if (ts.isIdentifier(p0.name)) {
        if (written.has(p0.name.text)) root.set(p0.name.text, UNAVAILABLE);
        else if (isCommand) root.set(p0.name.text, { kind: "let", rust: "args.to_string()", vkind: "str", place: false });
        else root.set(p0.name.text, { kind: "root" });
      } else if (ts.isObjectBindingPattern(p0.name) && !isCommand) {
        for (const el of p0.name.elements) {
          const ok = ts.isBindingElement(el) && !el.dotDotDotToken && !el.initializer && ts.isIdentifier(el.name) &&
            (!el.propertyName || ts.isIdentifier(el.propertyName) || ts.isStringLiteral(el.propertyName));
          if (ok && !written.has(el.name.text)) {
            root.set(el.name.text, { kind: "payload", field: el.propertyName ? el.propertyName.text : el.name.text });
          } else {
            for (const n of declaredNames(ts, el)) root.set(n, UNAVAILABLE);
          }
        }
      } else {
        for (const n of declaredNames(ts, p0)) root.set(n, UNAVAILABLE);
      }
    }
    if (p1) {
      if (ts.isIdentifier(p1.name)) {
        ctxNames.add(p1.name.text);
        root.set(p1.name.text, { kind: "ctx" });
      }
      else for (const n of declaredNames(ts, p1)) root.set(n, UNAVAILABLE);
    }
    for (const p of fn.parameters.slice(2)) for (const n of declaredNames(ts, p)) root.set(n, UNAVAILABLE);
  };

  /** Translates one handler (event or command) function. Returns {lines, stats}; the last line is the handler's value. */
  function buildHandler(fn, event, parent) {
    const root = new Scope(parent);
    const ctxNames = new Set();
    bindParams(fn, root, ctxNames, event === "command");
    const opts = { tail: true, event, ctxNames, factory: false };
    if (ts.isBlock(fn.body)) {
      const r = translateBlock(fn.body.statements, new Scope(root), opts);
      return { lines: r.lines, stats: r.stats };
    }
    // Expression body: one statement-level call (an effect) or one value (the answer).
    const sc = new Scope(root);
    if (ts.isCallExpression(fn.body)) {
      const r = statementCode(fn.body, sc, opts);
      if (!r) {
        const t = todoStmt(fn.body, sc, undefined);
        return { lines: [...t.lines, "Value::Null"], stats: t.stats };
      }
      const stats = statsOf({ mapped: 1, effects: r.api ? { [r.api]: 1 } : {}, unsupported: r.detail ? { [r.detail]: 1 } : {} });
      return { lines: [r.code, "Value::Null"], stats };
    }
    const code = returnValue(fn.body, sc, event);
    if (code === null) {
      const r = todoStmt(fn.body, sc, "return value not translatable");
      return { lines: [...r.lines, "Value::Null"], stats: r.stats };
    }
    return { lines: [code], stats: statsOf({ mapped: 1, returns: 1 }) };
  }

  /** pi.on(...) statements: a handler method per subscription. Anything else is untranslated. */
  const addHandler = (stmt, scope, moduleLevel) => {
    const call = stmt.expression;
    const evNode = call.arguments[0];
    const fn = call.arguments[1];
    const ev = evNode === undefined ? undefined : resolve(evNode);
    if (typeof ev !== "string" || !events.has(ev) || call.arguments.length !== 2 || !isFn(fn)) {
      if (typeof ev === "string" && !events.has(ev)) unknownEvents.add(ev);
      place(todoStmt(stmt, scope, "subscription not translatable"), moduleLevel);
      return;
    }
    const body = buildHandler(unwrap(fn), ev, scope);
    tsEvents.add(ev);
    handlers.push({
      event: ev,
      fnName: `${ev}_${handlers.filter((h) => h.event === ev).length}`,
      header: `index.ts:${lineOf(stmt)}: ${stmtLines(stmt)[0]}`,
      bodyLines: withUnusedGuards(body.lines),
    });
    mergeInto(totals, body.stats);
    totals.mapped += 1; // the subscription itself
    translated.on++;
    for (const [api, n] of Object.entries(body.stats.effects)) count(api, n);
  };

  /** `pi.registerCommand(name, {handler})` at factory level: the effect, and the handler as a command. */
  const registerCommandStmt = (stmt, scope) => {
    const call = stmt.expression;
    if (call.arguments.length !== 2) return null;
    const nameNode = call.arguments[0];
    const s = resolve(nameNode);
    if (typeof s !== "string") return null;
    const def = unwrap(call.arguments[1]);
    let fn;
    if (isFn(def)) fn = unwrap(def);
    else if (ts.isObjectLiteralExpression(def)) {
      const h = propOf(def, "handler");
      if (!h || !isFn(h)) return null;
      fn = unwrap(h);
      if (def.properties.some((p) => !["handler", "description"].includes(p.name?.text))) return null;
    } else return null;
    const body = buildHandler(fn, "command", scope);
    commands.push({ name: s, fnName: `command_${commands.length}`, header: `index.ts:${lineOf(stmt)}: ${stmtLines(stmt)[0]}`, bodyLines: withUnusedGuards(body.lines) });
    mergeInto(totals, body.stats);
    return {
      lines: [`cx.effects.push(Effect::RegisterCommand { name: ${rsStr(s)}.to_string() });`],
      stats: statsOf({ mapped: 1, effects: { "pi.registerCommand": 1 } }),
      done: false,
    };
  };

  /** Puts the TODO result of a module-level statement into the module header, else into the load body. */
  const place = (r, moduleLevel) => {
    if (moduleLevel) moduleTodo.push(...r.lines);
    else loadLines.push(...r.lines);
    mergeInto(totals, r.stats);
  };

  const isHandlerCall = (stmt) =>
    ts.isExpressionStatement(stmt) && ts.isCallExpression(stmt.expression) && dotted(ts, stmt.expression.expression) === "pi.on";

  /** Parameters of a wrapper (a function that subscribes): pi is the extension API, others are not translated. */
  const bindWrapperParams = (fn, scope) => {
    for (const p of fn.parameters ?? []) {
      if (!ts.isIdentifier(p.name)) {
        for (const n of declaredNames(ts, p)) scope.set(n, UNAVAILABLE);
        continue;
      }
      const js = p.name.text;
      if (paramRoleOf(p) === "pi") scope.set(js, { kind: "pi" });
      else if (p.initializer && /Date\.now/.test(p.initializer.getText(sf))) {
        scope.set(js, unavailable(`host clock: ${js}() = Date.now (the spidair Cx has no clock)`));
      } else scope.set(js, UNAVAILABLE);
    }
    return scope;
  };

  /**
   * Module and factory statements that need no translation: type-only imports, erased types, literal consts (inlined where
   * used), the default export of the entry point, and imports of other modules (a TODO that names the import). Returns
   * true when the statement is handled here.
   */
  const plainStatement = (stmt, scope, moduleLevel) => {
    const note = (line) => (moduleLevel ? moduleTodo : loadLines).push(line);
    if (ts.isImportDeclaration(stmt)) {
      const spec = stmt.moduleSpecifier.text;
      if (stmt.importClause?.isTypeOnly) {
        note(`// type-only import from "${spec}": no runtime code`);
        bindModuleImport(stmt, scope, () => {}); // the types of a followed module are bound (types.mjs)
        return true;
      }
      // An import of a followed module binds the names it translated (module.mjs); the rest stays TODO.
      if (bindModuleImport(stmt, scope, (reason) => place(todoStmt(stmt, scope, reason), moduleLevel))) return true;
      place(todoStmt(stmt, scope, `import from "${spec}" (another module, not ported)`), moduleLevel);
      const names = [];
      if (stmt.importClause?.name) names.push(stmt.importClause.name.text);
      const nb = stmt.importClause?.namedBindings;
      if (nb && ts.isNamespaceImport(nb)) names.push(nb.name.text);
      if (nb && ts.isNamedImports(nb)) for (const el of nb.elements) names.push(el.name.text);
      for (const n of names) scope.set(n, unavailable(`import from "${spec}" (another module, not ported)`));
      return true;
    }
    if (ts.isTypeAliasDeclaration(stmt) || ts.isInterfaceDeclaration(stmt)) {
      note(`// type ${stmt.name.text}: erased, no runtime code`);
      return true;
    }
    if (moduleLevel && isInlinedConst(stmt)) {
      note(`// const ${stmt.declarationList.declarations[0].name.text}: module-level literal, inlined where used`);
      return true;
    }
    if (ts.isFunctionDeclaration(stmt) && hasDefault(ts, stmt) && !containsHandler(ts, stmt)) {
      note("// export default: the entry point. PortedExt is registered instead, so this is not ported");
      return true;
    }
    return false;
  };

  /**
   * Processes one statement list (module level, or a factory body). Declares its state first, so handlers see every
   * field whatever their position. Factory-level statements feed load(); module-level ones feed the header.
   */
  const processBlock = (stmts, scope, moduleLevel) => {
    const stateStmts = declareState(stmts, scope, moduleLevel);
    const helperStmts = declareHelpers(stmts, scope);
    let dead = false;
    let deadCause;
    for (const stmt of stmts) {
      if (stateStmts.has(stmt) || helperStmts.has(stmt)) continue;
      if (plainStatement(stmt, scope, moduleLevel)) continue;
      if (dead) {
        place(todoStmt(stmt, scope, "after an untranslated return or exit (factory)", { cause: deadCause }), moduleLevel);
        continue;
      }
      if (isHandlerCall(stmt)) {
        addHandler(stmt, scope, moduleLevel);
        continue;
      }
      // A registration statement is translated as one statement (its handler is a command), not as a wrapper.
      const isRegistration = ts.isExpressionStatement(stmt) && ts.isCallExpression(stmt.expression) &&
        ["pi.registerCommand", "pi.registerTool"].includes(dotted(ts, stmt.expression.expression));
      if (!isRegistration && containsHandler(ts, stmt)) {
        const blocks = outermostBlocks(ts, stmt);
        if (blocks.length > 0) {
          moduleTodo.push(`// wrapper ${stmtLines(stmt)[0]}: its handlers are translated below`);
          for (const block of blocks) processBlock(block.statements, bindWrapperParams(block.parent, new Scope(scope)), false);
          continue;
        }
      }
      if (moduleLevel) {
        place(todoStmt(stmt, scope, "module-level statement (not translated)"), true);
        continue;
      }
      const r = translateStatement(stmt, scope, { event: "load", ctxNames: new Set(), tail: false, factory: true });
      loadLines.push(...r.lines);
      mergeInto(totals, r.stats);
      // A helper cannot exit the factory, so only a return or throw written in the factory body makes the rest dead.
      if (r.stats.todoStatements > 0 && exitsFactory(ts, stmt)) {
        dead = true;
        deadCause = categoryOf(stmt, undefined, scope);
      }
      if (r.done) dead = true;
    }
    for (const rec of helperStmts.values()) ensureHelper(rec);
  };

  return { processBlock, registerCommandStmt, plainStatement };
}
