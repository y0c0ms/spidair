#!/usr/bin/env node
// Reference external provider for the engine (docs/engine/EXTERNAL-PROVIDERS.md): protocol v1 over stdio, JSON
// lines. It echoes the last user message, calls tools on request and fakes a sign-in. Node built-ins only.
//
// Prompts: "call <tool> <json>" streams a tool call; "fail" ends with an error; "slow" streams 50 deltas, 100 ms
// apart (until cancelled); "silent" sends nothing after its start until cancelled; "crash" exits with code 3 after one
// delta; anything else is echoed.
// Env: FAKE_PROVIDER_NAME (hello name, default "fake"), FAKE_PROVIDER_LOG (file; one "<type> <id|requestId>" line
// per received message).
import { appendFileSync } from 'node:fs';
import { createInterface } from 'node:readline';

const NAME = process.env.FAKE_PROVIDER_NAME || 'fake';
const LOG = process.env.FAKE_PROVIDER_LOG;
const MODELS = [
  { id: 'echo', name: 'Echo', contextWindow: 32000, maxTokens: 4096, reasoning: true, thinkingLevels: ['low', 'medium', 'high'], input: ['text'] },
  { id: 'echo-vision', name: 'Echo Vision', contextWindow: 32000, maxTokens: 4096, reasoning: false, input: ['text', 'image'] },
];
const USAGE = { input: 10, output: 5, cacheRead: 0, cacheWrite: 0, totalTokens: 15, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } };

const cancelled = new Set();
const waiting = new Map(); // ui request id -> resolve
let counter = 0;

const send = (obj, done) => process.stdout.write(JSON.stringify(obj) + '\n', done);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const nextId = (prefix) => `${prefix}_${++counter}`;

function textOf(content) {
  if (typeof content === 'string') return content;
  if (!Array.isArray(content)) return '';
  return content.filter((b) => b && b.type === 'text').map((b) => b.text).join('');
}

function ok(id, command, data) {
  send({ type: 'response', id, command, success: true, data });
}

async function stream(msg) {
  const rid = msg.requestId;
  const ev = (e) => send({ ...e, requestId: rid });
  const messages = (msg.context && msg.context.messages) || [];
  const last = messages[messages.length - 1] || {};
  ev({ type: 'start' });
  if (last.role === 'toolResult') {
    ev({ type: 'text_start', contentIndex: 0 });
    ev({ type: 'text_delta', contentIndex: 0, delta: 'tool result: ' + textOf(last.content).slice(0, 200) });
    ev({ type: 'text_end', contentIndex: 0 });
    ev({ type: 'usage', usage: USAGE });
    return ev({ type: 'done', reason: 'stop' });
  }
  const t = textOf(last.content);
  const reasoning = msg.options && msg.options.reasoning;
  let index = 0;
  if (reasoning && reasoning !== 'off') {
    ev({ type: 'thinking_start', contentIndex: index });
    ev({ type: 'thinking_delta', contentIndex: index, delta: 'thinking about: ' + t });
    ev({ type: 'thinking_end', contentIndex: index });
    index++;
  }
  const call = /call\s+(\S+)\s+(\{[\s\S]*\})/.exec(t);
  const word = t.trim();
  if (call) {
    let args = {};
    try { args = JSON.parse(call[2]); } catch { /* keep {} */ }
    const id = nextId('call');
    const json = JSON.stringify(args);
    const cut = Math.max(1, Math.floor(json.length / 2));
    ev({ type: 'toolcall_start', contentIndex: index, id, name: call[1] });
    ev({ type: 'toolcall_delta', contentIndex: index, delta: json.slice(0, cut) });
    ev({ type: 'toolcall_delta', contentIndex: index, delta: json.slice(cut) });
    ev({ type: 'toolcall_end', contentIndex: index, toolCall: { id, name: call[1], arguments: args } });
    ev({ type: 'usage', usage: USAGE });
    return ev({ type: 'done', reason: 'toolUse' });
  }
  ev({ type: 'text_start', contentIndex: index });
  if (word === 'fail') {
    ev({ type: 'text_delta', contentIndex: index, delta: 'partial' });
    return ev({ type: 'error', message: 'fake failure', retryable: false });
  }
  if (word === 'silent') {
    while (!cancelled.has(rid)) await sleep(50);
    return;
  }
  if (word === 'crash') {
    ev({ type: 'text_delta', contentIndex: index, delta: 'about to crash' });
    return process.stdout.write('\n', () => process.exit(3));
  }
  if (word === 'slow') {
    for (let i = 0; i < 50; i++) {
      if (cancelled.has(rid)) return ev({ type: 'error', reason: 'aborted', message: 'aborted' });
      ev({ type: 'text_delta', contentIndex: index, delta: `tick ${i} ` });
      await sleep(100);
    }
  } else {
    ev({ type: 'text_delta', contentIndex: index, delta: 'echo: ' });
    ev({ type: 'text_delta', contentIndex: index, delta: t });
  }
  ev({ type: 'text_end', contentIndex: index });
  ev({ type: 'usage', usage: USAGE });
  return ev({ type: 'done', reason: 'stop' });
}

function ask(request) {
  const id = nextId('ui');
  return new Promise((resolve) => {
    waiting.set(id, resolve);
    send({ type: 'extension_ui_request', id, ...request });
  });
}

async function login(id) {
  const account = await ask({ method: 'select', title: 'Pick an account', options: ['work', 'personal'] });
  if (account.cancelled || cancelled.has(id)) return send({ type: 'login_done', id, ok: false, message: 'cancelled' });
  const token = await ask({ method: 'input', title: 'Enter a token', placeholder: 'token', masked: true });
  if (token.cancelled || cancelled.has(id)) return send({ type: 'login_done', id, ok: false, message: 'cancelled' });
  send({ type: 'extension_ui_request', id: nextId('ui'), method: 'notify', message: 'fake: signed in', notifyType: 'info' });
  return send({ type: 'login_done', id, ok: true, message: `Signed in as ${account.value}` });
}

function handle(msg) {
  switch (msg.type) {
    case 'hello':
      return ok(msg.id, 'hello', { protocol: 1, name: NAME, capabilities: { login: true, list_models: true, images: true, reasoning: true } });
    case 'list_models':
      return ok(msg.id, 'list_models', MODELS);
    case 'stream':
      return void stream(msg);
    case 'cancel':
      return void cancelled.add(msg.requestId);
    case 'login':
      return void login(msg.id);
    case 'extension_ui_response': {
      const resolve = waiting.get(msg.id);
      waiting.delete(msg.id);
      return resolve && resolve(msg);
    }
    default:
      return undefined;
  }
}

process.stderr.write(`fake provider started pid ${process.pid}\n`);
const rl = createInterface({ input: process.stdin });
rl.on('line', (line) => {
  let msg;
  try { msg = JSON.parse(line); } catch { return; }
  if (LOG) appendFileSync(LOG, `${msg.type} ${msg.id ?? msg.requestId ?? ''}\n`);
  handle(msg);
});
rl.on('close', () => process.exit(0));
