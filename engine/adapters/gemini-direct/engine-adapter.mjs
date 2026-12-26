#!/usr/bin/env node
// Engine adapter for the local gemini-direct core: runs ~/.gemini-direct/core as an external provider of the
// spidair engine over the stdio JSON-lines protocol v1 (docs/engine/EXTERNAL-PROVIDERS.md). It is the engine-side
// twin of index.ts and maps messages, tools, effort levels and usage the same way. Node built-ins only.
//
// Node: the core is TypeScript and is loaded as it is, so Node must strip types: Node >= 22.18 or >= 23.6 does it
// by default; Node 22.6 to 22.17 and 23.0 to 23.5 need --experimental-strip-types (`--declare` adds the flag to the
// declared args when the node that runs it needs it). Older Node cannot load the core.
//
// Modes:
//   (none)     serve the protocol on stdin/stdout. Without the core, `hello` fails and the process exits 0, so
//              nothing is registered.
//   --declare  print the providers.d declaration (JSON) when the core exists; print nothing, exit 0 without it.
//   --install  write the declaration to <home>/.config/spidair/providers.d/<name>.json (home: HOME, on Windows
//              USERPROFILE, as the engine's loader). Same content already there: no-op, exit 0. A different file
//              there: nothing is written, message on stderr, exit 2. Without the core: nothing is written, exit 0.
// Core dir: GEMINI_DIRECT_DIR, else ~/.gemini-direct.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { isDeepStrictEqual } from 'node:util';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { randomUUID } from 'node:crypto';

export const PROVIDER = 'gemini-enterprise-direct';
const CONTEXT_WINDOW = 1_048_576;
const MAX_TOKENS = 65_536;

export function resolveDirectDir(env = process.env) {
  return env.GEMINI_DIRECT_DIR || join(homedir(), '.gemini-direct');
}

export function hasDirectCore(dir) {
  return (
    existsSync(join(dir, 'core', 'gemini-direct.ts')) &&
    existsSync(join(dir, 'core', 'models.ts')) &&
    existsSync(join(dir, 'core', 'signin.ts')) &&
    existsSync(join(dir, 'core', 'tool-schema.ts')) &&
    existsSync(join(dir, 'opencode', 'direct-translate.ts'))
  );
}

/** Whether a node of this version must be given --experimental-strip-types to load .ts files. */
export function needsStripFlag(version = process.versions.node) {
  const [major, minor] = version.split('.').map(Number);
  if (major === 22) return minor < 18;
  if (major === 23) return minor < 6;
  return major < 22;
}

async function loadCore(dir) {
  const load = (...parts) => import(pathToFileURL(join(dir, ...parts)).href);
  const [gd, models, signin, schema, translate] = await Promise.all([
    load('core', 'gemini-direct.ts'),
    load('core', 'models.ts'),
    load('core', 'signin.ts'),
    load('core', 'tool-schema.ts'),
    load('opencode', 'direct-translate.ts'),
  ]);
  return {
    cachedModels: gd.cachedModels,
    saveModels: gd.saveModels,
    accessToken: gd.accessToken,
    generate: gd.generate,
    signIn: signin.signIn,
    baseModels: models.baseModels,
    effortFor: models.effortFor,
    modelFor: translate.modelFor,
    normalizeToolSchema: schema.normalizeToolSchema,
  };
}

// ---- engine -> core mapping (same as index.ts) ----

function textParts(content) {
  if (typeof content === 'string') return content ? [{ text: content }] : [];
  if (!Array.isArray(content)) return [];
  return content.flatMap((part) => {
    if (part?.type === 'text') return part.text ? [{ text: part.text }] : [];
    if (part?.type === 'image' && part.data) return [{ inlineData: { mimeType: part.mimeType, data: part.data } }];
    return [];
  });
}

function resultText(content) {
  if (!Array.isArray(content)) return typeof content === 'string' ? content : '';
  return content.flatMap((part) => (part?.type === 'text' && part.text ? [part.text] : [])).join('\n');
}

export function contentsOf(messages) {
  const contents = [];
  const add = (role, parts) => {
    if (parts.length === 0) return;
    const last = contents.at(-1);
    if (last?.role === role) last.parts.push(...parts);
    else contents.push({ role, parts });
  };
  for (const message of messages) {
    if (message.role === 'user') {
      add('user', textParts(message.content));
    } else if (message.role === 'assistant') {
      const parts = [];
      for (const block of message.content ?? []) {
        if (block.type === 'text' && block.text) parts.push({ text: block.text });
        else if (block.type === 'toolCall') {
          parts.push({
            functionCall: { name: block.name, args: block.arguments },
            ...(block.thoughtSignature ? { thoughtSignature: block.thoughtSignature } : {}),
          });
        }
      }
      add('model', parts);
    } else if (message.role === 'toolResult') {
      add('user', [{ functionResponse: { name: message.toolName, response: { output: resultText(message.content) } } }]);
    }
  }
  return contents;
}

/** The engine's reasoning (off, minimal, low, medium, high, xhigh, max) as the core's effort level. */
export function levelOf(reasoning) {
  switch (reasoning) {
    case 'minimal':
    case 'low':
      return 'low';
    case 'medium':
      return 'medium';
    case 'high':
      return 'high';
    case 'xhigh':
    case 'max':
      return 'xhigh';
    default:
      return undefined;
  }
}

export function toolChoiceOf(choice) {
  if (choice === undefined || choice === null) return undefined;
  if (choice === 'auto') return { mode: 'AUTO' };
  if (choice === 'none') return { mode: 'NONE' };
  return { mode: 'ANY' };
}

export function mapGeminiUsage(turn) {
  const cacheRead = turn.cacheRead ?? 0;
  const thoughts = turn.thoughts ?? 0;
  // promptTokenCount already includes the cached tokens; subtract them so the engine does not count them twice.
  const input = Math.max(0, (turn.input ?? 0) - cacheRead);
  const output = (turn.output ?? 0) + thoughts;
  return { input, output, cacheRead, totalTokens: input + output + cacheRead };
}

export function toolsOf(tools, normalize) {
  return (tools ?? []).map((tool) => {
    const schema = normalize(tool.parameters);
    const params = typeof schema === 'object' && schema !== null && !Array.isArray(schema) ? schema : { type: 'object', properties: {} };
    return { name: tool.name, description: tool.description, parameters: params };
  });
}

function listedModel(model) {
  const efforts = model.efforts ?? [];
  return {
    id: model.id,
    name: model.name,
    contextWindow: CONTEXT_WINDOW,
    maxTokens: MAX_TOKENS,
    reasoning: efforts.length > 0,
    ...(efforts.length > 0 ? { thinkingLevels: efforts } : {}),
    input: ['text', 'image'],
  };
}

/** The models the engine lists: the core's cached models (no sign-in needed) as base models. */
export function modelList(core) {
  return core.baseModels(core.cachedModels()).map(listedModel);
}

// ---- declaration ----

// Where this script was until the Node harness was removed (#109). A declaration written then names that path.
const OLD_PLACE = /extensions[\\/]gemini-direct[\\/]engine-adapter\.mjs$/;

/** The declaration with the old script path replaced by this one, or undefined when it does not name a moved script. */
export function moved(existing) {
  const at = Array.isArray(existing?.args) ? existing.args.findIndex((a) => typeof a === 'string' && OLD_PLACE.test(a)) : -1;
  if (at < 0 || existsSync(existing.args[at])) return undefined;
  return { ...existing, args: existing.args.with(at, fileURLToPath(import.meta.url)) };
}

export function declaration(core) {
  const args = [];
  if (needsStripFlag()) args.push('--experimental-strip-types');
  args.push(fileURLToPath(import.meta.url));
  return { name: PROVIDER, command: 'node', args, models: modelList(core) };
}

async function declare(dir) {
  if (!hasDirectCore(dir)) return undefined;
  return declaration(await loadCore(dir));
}

async function runDeclare() {
  const decl = await declare(resolveDirectDir());
  if (decl) process.stdout.write(JSON.stringify(decl, null, 2) + '\n');
  return 0;
}

async function runInstall() {
  const decl = await declare(resolveDirectDir());
  if (!decl) {
    process.stderr.write('gemini-direct core not found: nothing installed\n');
    return 0;
  }
  const dir = join(homedir(), '.config', 'spidair', 'providers.d');
  const file = join(dir, `${decl.name}.json`);
  if (existsSync(file)) {
    let existing;
    try {
      existing = JSON.parse(readFileSync(file, 'utf8'));
    } catch {
      existing = undefined;
    }
    const updated = moved(existing);
    if (updated) {
      writeFileSync(file, JSON.stringify(updated, null, 2) + '\n');
      process.stdout.write(`updated the adapter path: ${file}\n`);
      return 0;
    }
    if (isDeepStrictEqual(existing, decl)) {
      process.stdout.write(`already installed: ${file}\n`);
      return 0;
    }
    process.stderr.write(`${file} exists with different content: not overwritten (remove it to install)\n`);
    return 2;
  }
  mkdirSync(dir, { recursive: true });
  writeFileSync(file, JSON.stringify(decl, null, 2) + '\n', { mode: 0o644 });
  process.stdout.write(`installed: ${file}\n`);
  return 0;
}

// ---- protocol ----

const send = (obj, done) => process.stdout.write(JSON.stringify(obj) + '\n', done);
const ok = (id, command, data) => send({ type: 'response', id, command, success: true, data });
const fail = (id, command, error) => send({ type: 'response', id, command, success: false, error });

const ZERO_COST = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 };

class Session {
  constructor(core) {
    this.core = core;
    this.catalog = core.baseModels(core.cachedModels());
    this.aborts = new Map(); // requestId or login id -> AbortController
  }

  async stream(msg) {
    const rid = msg.requestId;
    const controller = new AbortController();
    this.aborts.set(rid, controller);
    const ev = (e) => send({ ...e, requestId: rid });
    let index = -1;
    let open; // 'text' | 'thinking' | undefined
    const close = () => {
      if (open) ev({ type: open === 'text' ? 'text_end' : 'thinking_end', contentIndex: index });
      open = undefined;
    };
    const block = (kind, delta) => {
      if (!delta) return;
      if (open !== kind) {
        close();
        index += 1;
        open = kind;
        ev({ type: `${kind}_start`, contentIndex: index });
      }
      ev({ type: `${kind}_delta`, contentIndex: index, delta });
    };
    let calls = 0;
    let reason;
    const usage = {};
    try {
      const context = msg.context ?? {};
      const options = msg.options ?? {};
      const model = msg.model ?? {};
      const request = {
        model: this.core.modelFor(model.id, levelOf(options.reasoning), this.catalog),
        system: context.systemPrompt || undefined,
        contents: contentsOf(context.messages ?? []),
        tools: toolsOf(context.tools, this.core.normalizeToolSchema),
        toolChoice: toolChoiceOf(options.toolChoice),
        generation: { temperature: options.temperature ?? undefined, maxOutputTokens: options.maxTokens ?? undefined },
        signal: controller.signal,
      };
      ev({ type: 'start' });
      for await (const event of this.core.generate(request)) {
        if (controller.signal.aborted) break;
        switch (event.type) {
          case 'text':
            block('text', event.text);
            break;
          case 'thought':
            block('thinking', event.text);
            break;
          case 'call': {
            close();
            calls += 1;
            index += 1;
            const id = randomUUID();
            const json = JSON.stringify(event.args ?? {});
            ev({ type: 'toolcall_start', contentIndex: index, id, name: event.name });
            ev({ type: 'toolcall_delta', contentIndex: index, delta: json });
            ev({
              type: 'toolcall_end',
              contentIndex: index,
              toolCall: { id, name: event.name, arguments: event.args ?? {}, ...(event.signature ? { thoughtSignature: event.signature } : {}) },
            });
            break;
          }
          case 'usage':
            usage.input = event.input ?? usage.input;
            usage.output = event.output ?? usage.output;
            usage.cacheRead = event.cached ?? usage.cacheRead;
            usage.thoughts = event.thoughts ?? usage.thoughts;
            break;
          case 'finish':
            reason = event.reason;
            break;
          default:
            break;
        }
      }
      close();
      if (controller.signal.aborted) {
        ev({ type: 'error', reason: 'aborted', message: 'Request was aborted' });
      } else {
        ev({ type: 'usage', usage: { ...mapGeminiUsage(usage), cacheWrite: 0, cost: ZERO_COST } });
        ev({ type: 'done', reason: calls > 0 ? 'toolUse' : reason === 'MAX_TOKENS' ? 'length' : 'stop' });
      }
    } catch (error) {
      close();
      if (controller.signal.aborted) ev({ type: 'error', reason: 'aborted', message: 'Request was aborted' });
      else ev({ type: 'error', reason: 'error', message: error instanceof Error ? error.message : String(error), retryable: false });
    } finally {
      this.aborts.delete(rid);
    }
  }

  cancel(id) {
    this.aborts.get(id)?.abort();
  }

  async login(id) {
    const controller = new AbortController();
    this.aborts.set(id, controller);
    const notify = (message, notifyType = 'info') =>
      send({ type: 'extension_ui_request', id: `ui_${randomUUID()}`, method: 'notify', message, notifyType });
    try {
      notify('Checking the Gemini Enterprise tier through agy (it opens a browser only if a sign-in is needed)...');
      const { models } = await this.core.signIn('spidair-direct', { signal: controller.signal });
      this.core.saveModels(models);
      this.catalog = this.core.baseModels(models);
      await this.core.accessToken();
      send({ type: 'login_done', id, ok: true, message: 'Signed in to Gemini Enterprise direct' });
    } catch (error) {
      const message = controller.signal.aborted ? 'cancelled' : error instanceof Error ? error.message : String(error);
      send({ type: 'login_done', id, ok: false, message });
    } finally {
      this.aborts.delete(id);
    }
  }

  abortAll() {
    for (const c of this.aborts.values()) c.abort();
  }
}

function serve() {
  const dir = resolveDirectDir();
  let session;
  let helloDone; // lines that arrive while hello loads the core wait for it
  const hello = async (msg) => {
    if (!hasDirectCore(dir)) {
      process.stderr.write(`gemini-direct core not found in ${dir}: nothing to register\n`);
      fail(msg.id, 'hello', `gemini-direct core not found in ${dir}`);
      return void process.stdout.write('', () => process.exit(0));
    }
    try {
      session = new Session(await loadCore(dir));
    } catch (error) {
      fail(msg.id, 'hello', `cannot load the gemini-direct core: ${error instanceof Error ? error.message : String(error)}`);
      return void process.stdout.write('', () => process.exit(0));
    }
    return ok(msg.id, 'hello', {
      protocol: 1,
      name: PROVIDER,
      capabilities: { login: true, list_models: true, images: true, reasoning: true },
    });
  };
  const handle = async (msg) => {
    if (msg.type === 'hello') {
      helloDone = hello(msg);
      return helloDone;
    }
    await helloDone;
    if (!session) return fail(msg.id, msg.type, 'hello first');
    switch (msg.type) {
      case 'list_models':
        try {
          return ok(msg.id, 'list_models', modelList(session.core));
        } catch (error) {
          return fail(msg.id, 'list_models', error instanceof Error ? error.message : String(error));
        }
      case 'stream':
        return session.stream(msg);
      case 'cancel':
        return session.cancel(msg.requestId);
      case 'login':
        return session.login(msg.id);
      default:
        return undefined;
    }
  };
  const rl = createInterface({ input: process.stdin });
  rl.on('line', (line) => {
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      return;
    }
    handle(msg).catch((error) => process.stderr.write(`adapter error: ${error instanceof Error ? error.stack : String(error)}\n`));
  });
  rl.on('close', () => {
    session?.abortAll();
    process.exit(0);
  });
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  const mode = process.argv[2];
  if (mode === '--declare' || mode === '--install') {
    (mode === '--declare' ? runDeclare() : runInstall()).then(
      (code) => process.exit(code),
      (error) => {
        process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`);
        process.exit(1);
      },
    );
  } else {
    serve();
  }
}
