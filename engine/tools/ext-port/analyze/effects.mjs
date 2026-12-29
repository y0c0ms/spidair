// effects.mjs: maps pi.* and ctx.* calls and assignments used as statements to Rust effect pushes, collection methods
// and scalar field writes. Each mapping returns {code, api?, detail?, partial?} or null (untranslated).
import { dotted, isAssignOp, isFnNode, isIncDec, isUndefinedIdentNode, unwrapNode } from "./ast.mjs";
import { isField } from "./scope.mjs";
import { late } from "./context.mjs";
import { ownedStr, rsStr, storeCode } from "../port-state.mjs";

/** Installs the effect mappings into the analysis context C. Returns the functions. */
export function installEffects(C) {
  const { ts, noteWrites } = C;
  const { valueOf, keyRef, keyOwned, helperCallCode } = late(C, ["valueOf", "keyRef", "keyOwned", "helperCallCode"]);
  const { resolve, strArg, triggerArg, deliverArg, jsonOf, propOf } = late(C, ["resolve", "strArg", "triggerArg", "deliverArg", "jsonOf", "propOf"]);
  const unwrap = (n) => unwrapNode(ts, n);
  const isFn = (n) => isFnNode(ts, n);
  const isUndefinedIdent = (n) => isUndefinedIdentNode(ts, n);

  // Effects. Each returns {code, api?, detail?, partial?} (api: an applied mapping; detail: Unsupported; partial: a TODO
  // reason for the untranslated part of the same statement) or null.
  const unsupportedEffect = (detail, call, scope) => {
    noteWrites(call);
    void scope;
    return { code: `cx.effects.push(Effect::Unsupported { detail: ${rsStr(detail)}.to_string() });`, detail };
  };

  const piEffect = (name, call, scope) => {
    const args = call.arguments;
    switch (name) {
      case "on":
      case "registerCommand":
        return null;
      case "sendMessage": {
        if (args.length < 1 || args.length > 2) return null;
        let text = null;
        const a0 = unwrap(args[0]);
        if (ts.isObjectLiteralExpression(a0)) {
          const content = propOf(a0, "content");
          text = content === undefined ? null : strArg(content, scope);
        } else text = strArg(args[0], scope);
        if (text === null) return null;
        const trigger = args.length === 2 ? triggerArg(args[1], scope) : "false";
        if (trigger === null) return null;
        return {
          code: `cx.effects.push(Effect::SendMessage { text: ${ownedStr(text)}, trigger_turn: ${trigger} });`,
          api: "pi.sendMessage",
        };
      }
      case "sendUserMessage": {
        if (args.length < 1 || args.length > 2) return null;
        const text = strArg(args[0], scope);
        if (text === null) return null;
        let deliver = "None";
        if (args.length === 2) {
          deliver = deliverArg(args[1], scope);
          if (deliver === null) return null;
        }
        return {
          code: `cx.effects.push(Effect::SendUserMessage { text: ${ownedStr(text)}, deliver_as: ${deliver} });`,
          api: "pi.sendUserMessage",
        };
      }
      case "appendEntry": {
        if (args.length !== 2 || isUndefinedIdent(args[1])) return null;
        const entryType = strArg(args[0], scope);
        const data = jsonOf(args[1], scope);
        if (entryType === null || data === null) return null;
        return {
          code: `cx.effects.push(Effect::AppendEntry { entry_type: ${ownedStr(entryType)}, data: ${data} });`,
          api: "pi.appendEntry",
        };
      }
      case "events.emit": {
        if (args.length !== 2) return null;
        const channel = strArg(args[0], scope);
        const data = jsonOf(args[1], scope);
        if (channel === null || data === null) return null;
        return {
          code: `cx.effects.push(Effect::EventsEmit { channel: ${ownedStr(channel)}, data: ${data} });`,
          api: "pi.events.emit",
        };
      }
      case "events.on":
      case "events.off":
        return unsupportedEffect(`pi.${name}`, call, scope);
      case "registerTool": {
        // The tool body (execute, parameters) has no hook in spidair-ext yet: only the name is mapped.
        if (args.length !== 1) return null;
        const def = unwrap(args[0]);
        if (!ts.isObjectLiteralExpression(def)) return null;
        const nameNode = propOf(def, "name");
        const name2 = nameNode === undefined ? null : strArg(nameNode, scope);
        if (name2 === null) return null;
        const extra = def.properties.some((p) => {
          const key = p.name && (ts.isIdentifier(p.name) || ts.isStringLiteral(p.name)) ? p.name.text : undefined;
          return !["name", "label", "description", "promptSnippet"].includes(key);
        });
        return {
          code: `cx.effects.push(Effect::RegisterTool { name: ${ownedStr(name2)} });`,
          api: "pi.registerTool",
          partial: extra ? "tool body (execute, parameters) not ported: spidair-ext has no tool hook yet" : undefined,
        };
      }
      default:
        return unsupportedEffect(`pi.${name}`, call, scope);
    }
  };

  const ctxEffect = (name, call, scope) => {
    const args = call.arguments;
    if (name === "ui.notify") {
      if (args.length < 1 || args.length > 2) return null;
      const message = strArg(args[0], scope);
      if (message === null) return null;
      let level = rsStr("info");
      if (args.length === 2 && resolve(args[1]) !== null) {
        if (isUndefinedIdent(args[1])) level = rsStr("info");
        else {
          level = strArg(args[1], scope);
          if (level === null) return null;
        }
      }
      return {
        code: `cx.effects.push(Effect::Notify { level: ${ownedStr(level)}, message: ${ownedStr(message)} });`,
        api: "ctx.ui.notify",
      };
    }
    if (name === "ui.setStatus") {
      if (args.length < 1 || args.length > 2) return null;
      const key = strArg(args[0], scope);
      if (key === null) return null;
      let text = "None";
      if (args.length === 2 && !isUndefinedIdent(args[1]) && resolve(args[1]) !== null) {
        const t = strArg(args[1], scope);
        if (t === null) return null;
        text = `Some(${ownedStr(t)})`;
      }
      return {
        code: `cx.effects.push(Effect::SetStatus { key: ${ownedStr(key)}, text: ${text} });`,
        api: "ctx.ui.setStatus",
      };
    }
    if (name === "ui.setWidget") {
      if (args.length !== 2) return null;
      if (isFn(args[1])) return unsupportedEffect("ctx.ui.setWidget:factory", call, scope);
      const key = strArg(args[0], scope);
      const lines = jsonOf(args[1], scope);
      if (key === null || lines === null) return null;
      return {
        code: `cx.effects.push(Effect::SetWidget { key: ${ownedStr(key)}, lines: ${lines} });`,
        api: "ctx.ui.setWidget",
      };
    }
    if (name === "abort") {
      if (args.length !== 0) return null;
      return { code: "cx.effects.push(Effect::Abort {});", api: "ctx.abort" };
    }
    return unsupportedEffect(`ctx.${name}`, call, scope);
  };

  /** Maps one call used as a statement to an effect push. Returns the mapping or null. */
  const mapEffect = (call, scope, ctxNames) => {
    if (!ts.isCallExpression(call) || call.arguments.some((a) => ts.isSpreadElement(a))) return null;
    const name = dotted(ts, call.expression);
    if (name === undefined) return null;
    const root = name.split(".")[0];
    const bound = scope.get(root);
    if (root === "pi" && (!bound || bound.kind === "pi")) return piEffect(name.slice(3), call, scope);
    if (ctxNames.has(root) && (!bound || bound.kind === "ctx")) return ctxEffect(name.slice(root.length + 1), call, scope);
    return null;
  };

  /** A collection method used as a statement (map set/delete/clear, set add/delete/clear, array push). */
  const collectionStatement = (call, scope) => {
    const pa = unwrap(call.expression);
    if (!pa || !ts.isPropertyAccessExpression(pa) || !ts.isIdentifier(pa.expression)) return null;
    const e = scope.get(pa.expression.text);
    if (!isField(e) || !e.coll) return null;
    const target = `self.${e.rust}`;
    const method = pa.name.text;
    const args = call.arguments;
    if (e.coll === "map") {
      if (method === "set" && args.length === 2) {
        const k = keyOwned(args[0], scope);
        const s = storeCode(e.vt, valueOf(args[1], scope));
        return k && s !== null ? `${target}.insert(${k}, ${s});` : null;
      }
      if (method === "delete" && args.length === 1) {
        const k = keyRef(args[0], scope);
        return k !== null ? `${target}.remove(${k});` : null;
      }
    }
    if (e.coll === "set") {
      if (method === "add" && args.length === 1) {
        const k = keyOwned(args[0], scope);
        return k ? `${target}.insert(${k});` : null;
      }
      if (method === "delete" && args.length === 1) {
        const k = keyRef(args[0], scope);
        return k !== null ? `${target}.remove(${k});` : null;
      }
    }
    if (method === "clear" && args.length === 0 && e.coll !== "array") return `${target}.clear();`;
    if (e.coll === "array" && method === "push" && args.length === 1) {
      const s = storeCode(e.vt, valueOf(args[0], scope));
      return s !== null ? `${target}.push(${s});` : null;
    }
    return null;
  };

  /** `x = v`, `x += v`, `x -= v` on a scalar field. Returns the Rust statement or null. */
  const assignCode = (expr, scope) => {
    const op = expr.operatorToken.kind;
    const lhs = unwrap(expr.left);
    if (!ts.isIdentifier(lhs)) return null;
    const e = scope.get(lhs.text);
    if (!isField(e) || e.coll) return null;
    const target = `self.${e.rust}`;
    if (op === ts.SyntaxKind.EqualsToken) {
      const code = storeCode(e.vkind, valueOf(expr.right, scope));
      return code === null ? null : `${target} = ${code};`;
    }
    if ((op === ts.SyntaxKind.PlusEqualsToken || op === ts.SyntaxKind.MinusEqualsToken) && e.vkind === "num") {
      const v = valueOf(expr.right, scope);
      if (!v || v.kind !== "num") return null;
      return `${target} ${op === ts.SyntaxKind.PlusEqualsToken ? "+=" : "-="} ${v.code};`;
    }
    return null;
  };

  /** `x++` / `x--` on a numeric field. */
  const incCode = (expr, scope) => {
    const operand = unwrap(expr.operand);
    if (!ts.isIdentifier(operand)) return null;
    const e = scope.get(operand.text);
    if (!isField(e) || e.coll || e.vkind !== "num") return null;
    return `self.${e.rust} ${expr.operator === ts.SyntaxKind.PlusPlusToken ? "+=" : "-="} 1.0;`;
  };

  /** A statement-level expression: assignment, ++/--, collection method, or effect. Null when not translatable. */
  const statementCode = (expr, scope, opts) => {
    if (ts.isCallExpression(expr)) {
      const callee = unwrap(expr.expression);
      if (ts.isIdentifier(callee) && scope.get(callee.text)?.kind === "helper") {
        const code = helperCallCode(expr, scope);
        return code === null ? null : { code: `${code};` };
      }
    }
    return statementCodeBase(expr, scope, opts);
  };

  const statementCodeBase = (expr, scope, opts) => {
    if (ts.isBinaryExpression(expr) && isAssignOp(ts, expr.operatorToken.kind)) {
      const code = assignCode(expr, scope);
      return code === null ? null : { code };
    }
    if (isIncDec(ts, expr)) {
      const code = incCode(expr, scope);
      return code === null ? null : { code };
    }
    if (!ts.isCallExpression(expr)) return null;
    const coll = collectionStatement(expr, scope);
    if (coll !== null) return { code: coll };
    return mapEffect(expr, scope, opts.ctxNames);
  };

  return { statementCode };
}
