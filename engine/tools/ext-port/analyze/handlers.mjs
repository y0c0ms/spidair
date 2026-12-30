// handlers.mjs: handler and factory bodies. pi.on subscriptions become handler methods, pi.registerCommand becomes a
// command handler, the factory body feeds load(), and module-level statements feed the header (TODO).
import { containsHandler, declaredNames, dotted, hasDefault, isFnNode, outermostBlocks, unwrapAwaitNode, unwrapNode, walk, exitsFactory } from "./ast.mjs";
import { Scope, UNAVAILABLE, unavailable } from "./scope.mjs";
import { mergeInto, statsOf } from "./stats.mjs";
import { withUnusedGuards } from "./rust-text.mjs";
import { late } from "./context.mjs";
import { rsStr } from "../port-state.mjs";

/** Installs the handler and factory translators into the analysis context C. Returns the functions. */
export function installHandlers(C) {
  const { ts, sf, events, lineOf, stmtLines, written, handlers, commands, loadLines, moduleTodo, totals, tsEvents, unknownEvents, translated, count } = C;
  const { resolve, propOf, statementCode, returnValue, todoStmt, headTodo, translateBlock, translateStatement, categoryOf, failClosed } = late(C, [
    "resolve", "propOf", "statementCode", "returnValue", "todoStmt", "headTodo", "translateBlock", "translateStatement", "categoryOf", "failClosed",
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
    // Expression body: the answer when it is a value, else one statement-level call (an effect, which answers nothing).
    const sc = new Scope(root);
    const code = returnValue(fn.body, sc, event);
    if (code !== null) return { lines: [code], stats: statsOf({ mapped: 1, returns: 1 }) };
    const r = ts.isCallExpression(fn.body) ? statementCode(fn.body, sc, opts) : null;
    // The answer of a call the port does not have (a dialog) may be the decision of a guard.
    if (r && !(event === "tool_call" && r.detail)) {
      const stats = statsOf({ mapped: 1, effects: r.api ? { [r.api]: 1 } : {}, unsupported: r.detail ? { [r.detail]: 1 } : {} });
      return { lines: [r.code, "Value::Null"], stats };
    }
    const t = todoStmt(fn.body, sc, ts.isCallExpression(fn.body) ? undefined : "return value not translatable");
    if (event !== "tool_call") return { lines: [...t.lines, "Value::Null"], stats: t.stats };
    const guard = failClosed(fn.body, sc, true);
    return { lines: [...t.lines, ...guard.lines], stats: mergeInto(guard.stats, t.stats) };
  }

  /** Registers one handler method of `event`, for the pi.on at `node`. */
  const register = (event, node, body) => {
    tsEvents.add(event);
    handlers.push({
      event,
      fnName: `${event}_${handlers.filter((h) => h.event === event).length}`,
      header: `index.ts:${lineOf(node)}: ${stmtLines(node)[0]}`,
      bodyLines: withUnusedGuards(body.lines),
    });
    mergeInto(totals, body.stats);
  };

  /** Whether `n` subscribes: `x.on(...)`, `x["on"](...)` or a bare `on(...)` taken out of `pi`. */
  const isOnCall = (n) => {
    if (!ts.isCallExpression(n)) return false;
    const e = n.expression;
    if (ts.isPropertyAccessExpression(e)) return e.name.text === "on";
    if (ts.isElementAccessExpression(e)) return resolve(e.argumentExpression) === "on";
    return ts.isIdentifier(e) && e.text === "on";
  };

  /**
   * A subscription to tool_call that stays TODO (anywhere below `node`) becomes a handler that blocks every call. So does
   * one whose event name cannot be read here (a loop variable, an imported constant): it may be tool_call.
   */
  const blockUnregistered = (node, scope) =>
    walk(ts, node, (n) => {
      if (!isOnCall(n) || n.arguments.length < 2) return;
      const event = resolve(n.arguments[0]);
      if (typeof event !== "string" || event === "tool_call") register("tool_call", n, failClosed(n, scope, true));
    });

  /** The function a handler argument names: a function declared in a scope that is visible here. */
  const namedHandler = (node, scope) => {
    const n = node && unwrap(node);
    const e = n && ts.isIdentifier(n) ? scope.get(n.text) : undefined;
    return e?.kind === "helper" ? e.rec : undefined;
  };

  /** pi.on(...) statements: a handler method per subscription. Anything else is untranslated. */
  const addHandler = (stmt, scope, moduleLevel) => {
    const call = stmt.expression;
    const evNode = call.arguments[0];
    const fn = call.arguments[1];
    const ev = evNode === undefined ? undefined : resolve(evNode);
    const rec = namedHandler(fn, scope);
    if (typeof ev !== "string" || !events.has(ev) || call.arguments.length !== 2 || !(isFn(fn) || rec)) {
      if (typeof ev === "string" && !events.has(ev)) unknownEvents.add(ev);
      placeTodo(stmt, todoStmt(stmt, scope, "subscription not translatable"), scope, moduleLevel);
      return;
    }
    if (rec) rec.asHandler = true;
    const node = rec ? rec.node : unwrap(fn);
    const body = buildHandler(node, ev, rec ? rec.declScope : scope);
    register(ev, stmt, body);
    if (body.stats.todoStatements > 0) blockUnregistered(node.body, scope);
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

  /** As `place`, for a statement whose text stays TODO: a guard subscribed in it blocks. */
  const placeTodo = (stmt, r, scope, moduleLevel) => {
    place(r, moduleLevel);
    blockUnregistered(stmt, scope);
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
    // The entry point without a subscription. One that only calls the functions of this file that subscribe needs no port. Any
    // other does something this does not see (an API parameter with another name than pi), and in a followed module a default
    // export is an ordinary function: both stay TODO.
    if (ts.isFunctionDeclaration(stmt) && hasDefault(ts, stmt) && !containsHandler(ts, stmt) && !C.moduleMode) {
      const delegates = containsHandler(ts, sf) && stmt.body?.statements.every((s) => {
        const e = (ts.isExpressionStatement(s) || ts.isReturnStatement(s)) && s.expression && unwrapAwaitNode(ts, s.expression);
        return e && ts.isCallExpression(e) && ts.isIdentifier(e.expression);
      });
      if ((stmt.body?.statements.length ?? 0) > 0 && !delegates) {
        placeTodo(stmt, todoStmt(stmt, scope, "default export with no pi.on, pi.registerCommand or pi.registerTool"), scope, moduleLevel);
      } else note("// export default: the entry point. PortedExt is registered instead, so this is not ported");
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
        placeTodo(stmt, todoStmt(stmt, scope, "after an untranslated return or exit (factory)", { cause: deadCause }), scope, moduleLevel);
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
        // The body of the function given to `.on(` is the guard itself, not a wrapper around a subscription.
        const guard = (block) => ts.isFunctionLike(block.parent) && isOnCall(block.parent.parent);
        const blocks = outermostBlocks(ts, stmt).filter((block) => !guard(block));
        if (blocks.length > 0) {
          if (blocks.every((block) => ts.isFunctionLike(block.parent))) {
            moduleTodo.push(`// wrapper ${stmtLines(stmt)[0]}: its handlers are translated below`);
          } else {
            const r = headTodo(stmt, "condition or loop around a subscription (its handlers are registered without it)", scope);
            moduleTodo.push(...r.lines);
            mergeInto(totals, r.stats);
          }
          for (const block of blocks) processBlock(block.statements, bindWrapperParams(block.parent, new Scope(scope)), false);
          continue;
        }
      }
      if (moduleLevel) {
        placeTodo(stmt, todoStmt(stmt, scope, "module-level statement (not translated)"), scope, true);
        continue;
      }
      const r = translateStatement(stmt, scope, { event: "load", ctxNames: new Set(), tail: false, factory: true });
      loadLines.push(...r.lines);
      mergeInto(totals, r.stats);
      if (!isRegistration && r.stats.todoStatements > 0) blockUnregistered(stmt, scope);
      // A helper cannot exit the factory, so only a return or throw written in the factory body makes the rest dead.
      if (r.stats.todoStatements > 0 && exitsFactory(ts, stmt)) {
        dead = true;
        deadCause = categoryOf(stmt, undefined, scope);
      }
      if (r.done) dead = true;
    }
    // A function that is only given to pi.on is its handler, not a helper too.
    for (const rec of helperStmts.values()) if (!rec.asHandler) ensureHelper(rec);
  };

  return { processBlock, registerCommandStmt, plainStatement };
}
