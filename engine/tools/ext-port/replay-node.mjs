#!/usr/bin/env node
// Node side of the replay test for ported spidair extensions.
//
// Usage: node replay-node.mjs <extDir> <events.jsonl> [--out expected.json]
//
// Loads <extDir>/index.ts. The WHOLE extensions root (the parent directory of extDir) is transpiled into a temp
// mirror (every non-test .ts file, relative imports rewritten to .mjs), so imports such as `../_shared/config`
// resolve; index.ts is then imported from the mirror. Calls its default export with a mock `pi`, then replays the
// input file line by line and prints one object per line.
//
// Input format (JSON lines; blank lines are skipped). Two line forms:
//   EVENT line:    {"event": "<name>", "payload": {...}?, "ctx": {...}?}
//                  Calls every handler registered with pi.on(<name>, handler) with (payload, ctx).
//   COMMAND line:  {"command": "<name>", "args": "<string>", "ctx": {...}?}   (no "event" key)
//                  Calls the handler registered with pi.registerCommand(<name>, def) with (args, ctx): def.handler when
//                  def is an object, or def itself when the registration passes a function. Only the first registration
//                  of a name is kept. An unknown name records {kind:"error", detail:"unknown command <name>"} and no throw.
// Output: one entry per line. An event line gives {"event", "returns", "effects"}; a command line gives
// {"command", "returns", "effects"}. "returns" holds at most ONE value per line: the first non-null answer of its handlers
// (the Rust Extension trait gives one answer per dispatch). Every handler still runs and every handler's effects are
// recorded in order. The Rust replay test compares this output (see port.mjs and engine/crates/spidair-ext) against its
// own effects.
//
// Mock `pi` (the handed-in object). Effect kinds and fields match the Rust Effect enum (spidair-ext):
//   pi.on(name, handler)              records the handler per event name, in registration order (no effect)
//   pi.sendMessage(message, opts)     {kind:"send_message", text, trigger_turn: Boolean(opts?.triggerTurn)}
//                                     text: when message is an object with a "content" field, content (as given if a
//                                     string, else JSON.stringify(content)); when message is a string, the string;
//                                     otherwise JSON.stringify(message). Pi pilots pass {customType, content, display,
//                                     details}; only the text is recorded.
//   pi.sendUserMessage(content, opts) {kind:"send_user_message", text, deliver_as: opts?.deliverAs ?? null}
//                                     text: content if it is a string; for an array of parts, the "text" parts' text
//                                     joined with "\n"; otherwise JSON.stringify(content)
//   pi.appendEntry(type, data)        {kind:"append_entry", entry_type, data}
//   pi.registerTool(def)              {kind:"register_tool", name: def?.name ?? null}
//   pi.registerCommand(name, def)     {kind:"register_command", name}; the handler is kept for command lines
//   pi.events.emit(channel, data)     {kind:"events_emit", channel, data: data ?? null}
//   pi.events.on/off(...)             {kind:"unsupported", detail:"pi.events.<on|off>"} (no spidair counterpart)
//   pi.<any other>(...)               returns undefined, {kind:"unsupported", detail:"pi.<name>"}
//
// Mock `ctx` (passed as the 2nd argument of each handler, rebuilt per line):
//   ctx.ui.notify(message, level)     {kind:"notify", level: level ?? "info", message}
//   ctx.ui.setStatus(key, text)       {kind:"set_status", key, text: text ?? null}
//   ctx.ui.setWidget(key, lines)      {kind:"set_widget", key, lines: lines ?? null}; when lines is a function,
//                                     {kind:"unsupported", detail:"ctx.ui.setWidget:factory"} instead
//   ctx.ui.<other>(...)               returns undefined, {kind:"unsupported", detail:"ctx.ui.<name>"}
//   ctx.abort(...)                    {kind:"abort"}
//   ctx.hasUI                         always a boolean (a data member, no effect): the line's "ctx.hasUI" when that is a
//                                     boolean, else true (interactive UI, the default for these recordings)
//   ctx.<name>(...)                   a call returns the line's "ctx" member of that name when present (no effect),
//                                     else undefined with {kind:"unsupported", detail:"ctx.<name>"}
//                                     (an unknown member is a chainable stub: ctx.a.b() records "ctx.a.b")
//
// Load-time effects (calls made while the factory runs, before any line) are attributed to the first line.
// A handler that throws records {kind:"error", detail:<message>} and replay continues with the next handler.
//
// Deterministic clock (contract with the Rust replay test): Date.now is replaced for the duration of replayNode and
// restored in a finally block. It returns CLOCK_BASE_MS = 1700000000000 while the factory loads, and for line i (0-based,
// every line produces output) it returns CLOCK_BASE_MS + i * CLOCK_STEP_MS = + i * 1000 ms, for all handlers of that line.
// `new Date()` is NOT overridden: no extension under test (thinking-guard) reads it. Only Date.now is pinned.

import { copyFileSync, existsSync, mkdtempSync, mkdirSync, readFileSync, readdirSync, statSync, symlinkSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, relative, resolve, sep } from "node:path";
import { pathToFileURL, fileURLToPath } from "node:url";
import { transpileTs } from "./load-ts.mjs";

/**
 * Nearest ancestor of `ext` holding a `.git` entry (the repo root), or the extensions root (its parent) when none.
 * An ancestor is skipped when `ext` sits under a dot-directory of it, because the mirror never copies those.
 */
function findRepoRoot(ext) {
  for (let dir = ext; ; dir = dirname(dir)) {
    const inside = relative(dir, ext).split(sep);
    if (existsSync(join(dir, ".git")) && !inside.some((part) => part.startsWith("."))) return dir;
    if (dirname(dir) === dir) return dirname(ext);
  }
}

/**
 * Mirrors `rootDir` into `outDir`: .ts files are transpiled to .mjs (relative import specifiers rewritten), and
 * .mjs, .js and .json files are copied as-is. Skips node_modules, dot-directories, .d.ts and .test.ts files.
 * Symlinks the root's node_modules into `outDir` so bare imports resolve.
 */
function mirrorRoot(rootDir, outDir) {
  const walk = (dir) => {
    for (const entry of readdirSync(dir)) {
      if (entry === "node_modules" || entry.startsWith(".")) continue;
      const full = join(dir, entry);
      const stat = statSync(full, { throwIfNoEntry: false });
      if (!stat) continue; // a dangling link
      if (stat.isDirectory()) {
        walk(full);
        continue;
      }
      const rel = relative(rootDir, full);
      if (/\.(mjs|js|json)$/.test(entry)) {
        mkdirSync(dirname(join(outDir, rel)), { recursive: true });
        copyFileSync(full, join(outDir, rel));
        continue;
      }
      if (!entry.endsWith(".ts") || entry.endsWith(".d.ts") || entry.endsWith(".test.ts")) continue;
      const js = transpileTs(readFileSync(full, "utf8"), entry).replace(
        /(\bfrom\s+|\bimport\s*\(\s*|\bimport\s+)(["'])(\.{1,2}\/[^"']*?)\2/g,
        (match, lead, quote, spec) => {
          if (/\.(m?js|json)$/.test(spec)) return match;
          return `${lead}${quote}${spec.replace(/\.ts$/, "")}.mjs${quote}`;
        },
      );
      const out = join(outDir, rel.slice(0, -3) + ".mjs");
      mkdirSync(dirname(out), { recursive: true });
      writeFileSync(out, js);
    }
  };
  walk(rootDir);
  const modules = join(rootDir, "node_modules");
  if (existsSync(modules)) symlinkSync(modules, join(outDir, "node_modules"), "dir");
}

/**
 * Loads the extension factory from `<extDir>/index.ts`, importing it from a mirror of the repo root. The caller removes the
 * mirror (`tmp`) after the replay: a handler may import another file of it.
 */
async function loadFactory(extDir, tmp) {
  const ext = resolve(extDir);
  const entry = join(ext, "index.ts");
  if (!statSync(entry, { throwIfNoEntry: false })?.isFile()) {
    throw new Error(`no index.ts in ${extDir}`);
  }
  const root = findRepoRoot(ext);
  mirrorRoot(root, tmp);
  const mod = await import(pathToFileURL(join(tmp, relative(root, ext), "index.mjs")).href);
  if (typeof mod.default !== "function") {
    throw new Error(`${basename(entry)} has no default-export function`);
  }
  return mod.default;
}

/** A recording stub: pushes an unsupported effect and returns undefined. */
function unsupportedStub(effects, detail, args) {
  void args;
  effects.push({ kind: "unsupported", detail });
  return undefined;
}

/**
 * A callable, chainable stub for an unknown ctx member: a call records {kind:"unsupported", detail:<path>} and returns
 * undefined; a property read returns a deeper stub, so `ctx.sessionManager.getBranch()` records its full path.
 */
function unknownStub(effects, path) {
  const target = function () {};
  return new Proxy(target, {
    get(_t, name) {
      if (typeof name !== "string" || name === "then") return undefined;
      return unknownStub(effects, `${path}.${name}`);
    },
    apply() {
      effects.push({ kind: "unsupported", detail: path });
      return undefined;
    },
  });
}

/** Records a `kind` effect (plus fields) and returns undefined. */
function recordStub(effects, record) {
  effects.push(record);
  return undefined;
}

/** Text recorded for pi.sendMessage: the content of a {content} message object, the string itself, or JSON. */
function messageText(message) {
  if (message && typeof message === "object" && "content" in message) {
    const { content } = message;
    return typeof content === "string" ? content : JSON.stringify(content);
  }
  return typeof message === "string" ? message : JSON.stringify(message);
}

/** Text recorded for pi.sendUserMessage: a string as is, an array of parts as its text parts joined, else JSON. */
function userMessageText(content) {
  if (typeof content === "string") return content;
  if (Array.isArray(content)) {
    return content
      .filter((part) => part?.type === "text" && typeof part.text === "string")
      .map((part) => part.text)
      .join("\n");
  }
  return JSON.stringify(content);
}

/**
 * Builds the mock pi. `effects` collects effects in order; `handlers` maps event name to handler list; `commands` maps
 * command name to its handler (first registration wins).
 */
function makePi(effects, handlers, commands) {
  const known = {
    on(name, handler) {
      if (!handlers.has(name)) handlers.set(name, []);
      handlers.get(name).push(handler);
    },
    sendMessage(message, opts) {
      effects.push({ kind: "send_message", text: messageText(message), trigger_turn: Boolean(opts?.triggerTurn) });
    },
    sendUserMessage(content, opts) {
      effects.push({ kind: "send_user_message", text: userMessageText(content), deliver_as: opts?.deliverAs ?? null });
    },
    appendEntry(entryType, data) {
      effects.push({ kind: "append_entry", entry_type: entryType, data });
    },
    registerTool(def) {
      return recordStub(effects, { kind: "register_tool", name: def?.name ?? null });
    },
    registerCommand(name, def) {
      const handler = typeof def === "function" ? def : def?.handler;
      if (typeof handler === "function" && !commands.has(name)) commands.set(name, handler);
      return recordStub(effects, { kind: "register_command", name });
    },
    events: {
      emit: (channel, data) => recordStub(effects, { kind: "events_emit", channel, data: data ?? null }),
      on: (...args) => unsupportedStub(effects, "pi.events.on", args),
      off: (...args) => unsupportedStub(effects, "pi.events.off", args),
    },
  };
  return new Proxy(known, {
    get(target, name) {
      if (typeof name !== "string" || name === "then") return undefined;
      if (name in target) return target[name];
      return (...args) => unsupportedStub(effects, `pi.${name}`, args);
    },
  });
}

/** Builds the mock ctx for one line. `lineCtx` supplies plain members such as cwd or model. */
function makeCtx(effects, lineCtx) {
  const ui = new Proxy(
    {
      notify(message, level) {
        effects.push({ kind: "notify", level: level ?? "info", message });
      },
      setStatus(key, text) {
        return recordStub(effects, { kind: "set_status", key, text: text ?? null });
      },
      setWidget(key, lines) {
        if (typeof lines === "function") {
          return recordStub(effects, { kind: "unsupported", detail: "ctx.ui.setWidget:factory" });
        }
        return recordStub(effects, { kind: "set_widget", key, lines: lines ?? null });
      },
    },
    {
      get(target, name) {
        if (typeof name !== "string" || name === "then") return undefined;
        if (name in target) return target[name];
        return (...args) => {
          void args;
          effects.push({ kind: "unsupported", detail: `ctx.ui.${name}` });
          return undefined;
        };
      },
    },
  );
  return new Proxy(
    {},
    {
      get(_target, name) {
        if (name === "ui") return ui;
        if (typeof name !== "string" || name === "then") return undefined;
        if (name === "abort") return () => recordStub(effects, { kind: "abort" });
        if (name === "hasUI") return typeof lineCtx.hasUI === "boolean" ? lineCtx.hasUI : true;
        if (Object.prototype.hasOwnProperty.call(lineCtx, name)) return lineCtx[name];
        return unknownStub(effects, `ctx.${name}`);
      },
    },
  );
}

/** Errors thrown by handlers become {kind:"error"} effects with the message only. */
function errorDetail(error) {
  return error instanceof Error ? error.message : String(error);
}

/** Replay clock (contract with the Rust replay test): Date.now is CLOCK_BASE_MS while the factory loads; line i (0-based) sees CLOCK_BASE_MS + i * CLOCK_STEP_MS for all its handlers. */
export const CLOCK_BASE_MS = 1700000000000;
export const CLOCK_STEP_MS = 1000;

/**
 * Replays `eventsText` (JSON lines: event lines and command lines, see the header) through the extension in `extDir`.
 * @returns {Promise<Array<{event?: string, command?: string, returns: unknown[], effects: object[]}>>} returns has at most
 *   one element: the first non-null handler answer for that line.
 */
export async function replayNode(extDir, eventsText) {
  const realNow = Date.now;
  const clock = { ms: CLOCK_BASE_MS };
  Date.now = () => clock.ms;
  const tmp = mkdtempSync(join(tmpdir(), "replay-node-"));
  try {
    return await replay(extDir, eventsText, clock, tmp);
  } finally {
    Date.now = realNow;
    rmSync(tmp, { recursive: true, force: true });
  }
}

/** The replay body. `clock.ms` is the value Date.now returns; it is set per line (see replayNode). */
async function replay(extDir, eventsText, clock, tmp) {
  const effects = [];
  const handlers = new Map();
  const commands = new Map();
  const factory = await loadFactory(extDir, tmp);
  await factory(makePi(effects, handlers, commands));
  const loadEffects = effects.splice(0, effects.length);

  const lines = eventsText.split("\n").map((text) => text.trim()).filter((text) => text.length > 0);
  const out = [];
  for (const [index, text] of lines.entries()) {
    clock.ms = CLOCK_BASE_MS + index * CLOCK_STEP_MS;
    let line;
    try {
      line = JSON.parse(text);
    } catch (error) {
      throw new Error(`events line ${index + 1}: invalid JSON (${error.message})`);
    }
    const ctx = makeCtx(effects, line.ctx && typeof line.ctx === "object" ? line.ctx : {});
    const returns = [];
    if (typeof line?.event !== "string" && typeof line?.command === "string") {
      const handler = commands.get(line.command);
      if (!handler) {
        effects.push({ kind: "error", detail: `unknown command ${line.command}` });
      } else {
        try {
          const answer = await handler(typeof line.args === "string" ? line.args : "", ctx);
          if (answer !== undefined && answer !== null) returns.push(answer);
        } catch (error) {
          effects.push({ kind: "error", detail: errorDetail(error) });
        }
      }
      const produced = effects.splice(0, effects.length);
      if (index === 0) produced.unshift(...loadEffects);
      out.push({ command: line.command, returns, effects: produced });
      continue;
    }
    if (typeof line?.event !== "string") {
      throw new Error(`events line ${index + 1}: missing "event" name`);
    }
    for (const handler of handlers.get(line.event) ?? []) {
      try {
        const answer = await handler(line.payload, ctx);
        if (returns.length === 0 && answer !== undefined && answer !== null) returns.push(answer);
      } catch (error) {
        effects.push({ kind: "error", detail: errorDetail(error) });
      }
    }
    const produced = effects.splice(0, effects.length);
    if (index === 0) produced.unshift(...loadEffects);
    out.push({ event: line.event, returns, effects: produced });
  }
  // Normalise to plain JSON (drops undefined fields, converts nested values the way the file format does).
  return JSON.parse(JSON.stringify(out));
}

async function main(argv) {
  const args = argv.slice(2);
  const outIndex = args.indexOf("--out");
  let outPath;
  if (outIndex !== -1) {
    outPath = args[outIndex + 1];
    args.splice(outIndex, 2);
  }
  if (args.length !== 2 || (outIndex !== -1 && !outPath)) {
    process.stderr.write("usage: node replay-node.mjs <extDir> <events.jsonl> [--out expected.json]\n");
    return 2;
  }
  const [extDir, eventsPath] = args;
  const result = await replayNode(extDir, readFileSync(eventsPath, "utf8"));
  const json = `${JSON.stringify(result, null, 2)}\n`;
  if (outPath) writeFileSync(outPath, json);
  else await new Promise((done) => process.stdout.write(json, done));
  return 0;
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  main(process.argv).then(
    // The output is written: a timer the extension left running would keep the process for ever.
    (code) => process.exit(code),
    (error) => {
      process.stderr.write(`replay-node: ${error.message}\n`);
      process.exitCode = 1;
    },
  );
}
