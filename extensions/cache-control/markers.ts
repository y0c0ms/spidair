// Anthropic cache_control breakpoints for the provider payload.
// Pi already marks the system prompt, the last tool and the last user message (pi-ai
// anthropic-messages.js, buildParams). This adds only the markers that are missing.
// Anthropic accepts at most 4 cache_control blocks per request, so the total never goes above the cap.

export const MARKER = { type: "ephemeral" } as const;
// The marker this request uses. Anthropic requires every ttl="1h" block to come before any 5-minute one, in the
// order tools, system, messages (400 "a ttl='1h' cache_control block must not come after a ttl='5m'"). Pi marks with
// ttl "1h" when PI_CACHE_RETENTION=long, so ours copy the ttl Pi already used in this payload.
let marker: { type: "ephemeral"; ttl?: string } = MARKER;
export function ttlIn(value: unknown): string | undefined {
  if (Array.isArray(value)) {
    for (const v of value) {
      const t = ttlIn(v);
      if (t) return t;
    }
    return undefined;
  }
  if (!isObj(value)) return undefined;
  const cc = value.cache_control;
  if (isObj(cc) && typeof cc.ttl === "string") return cc.ttl;
  for (const [k, v] of Object.entries(value)) {
    if (k === "cache_control") continue;
    const t = ttlIn(v);
    if (t) return t;
  }
  return undefined;
}

export interface MarkerOptions {
  maxBreakpoints: number;
  // False for Anthropic-compatible providers that reject cache_control on tools.
  markTools: boolean;
}

export interface MarkerResult {
  payload: unknown;
  added: number;
}

type Obj = Record<string, unknown>;
type Block = Obj & { type?: unknown; text?: unknown };

const MAX_ANTHROPIC_BREAKPOINTS = 4;
const MARKABLE: Record<string, true> = { text: true, image: true, tool_result: true, document: true };

export function isObj(value: unknown): value is Obj {
  return !!value && typeof value === "object" && !Array.isArray(value);
}

// Counts cache_control keys anywhere in the value.
export function countMarkers(value: unknown): number {
  if (Array.isArray(value)) return value.reduce((n: number, v: unknown) => n + countMarkers(v), 0);
  if (isObj(value)) {
    let n = 0;
    for (const [key, v] of Object.entries(value)) {
      if (key === "cache_control" && v != null) n += 1;
      n += countMarkers(v);
    }
    return n;
  }
  return 0;
}

function isMarkable(block: unknown): block is Block {
  if (!isObj(block)) return false;
  if (typeof block.type !== "string" || MARKABLE[block.type] !== true) return false;
  return !(block.type === "text" && !block.text);
}

// Priority: rolling message first. A breakpoint there caches tools, system and history together.
// Then the system prompt, then the last tool. Returns true when a marker was placed on the copy.
function markRolling(p: Obj): boolean {
  const messages = p.messages;
  if (!Array.isArray(messages)) return false;
  let i = messages.length - 1;
  while (i >= 0 && !(isObj(messages[i]) && messages[i].role === "user")) i--;
  if (i < 0) return false;
  const msg = messages[i] as Obj;
  if (countMarkers(msg) > 0) return false;

  let content: unknown[];
  if (typeof msg.content === "string") {
    if (!msg.content) return false;
    content = [{ type: "text", text: msg.content, cache_control: marker }];
  } else if (Array.isArray(msg.content)) {
    const last: unknown = msg.content[msg.content.length - 1];
    if (!isMarkable(last)) return false;
    content = [...msg.content.slice(0, -1), { ...last, cache_control: marker }];
  } else {
    return false;
  }
  const next = messages.slice();
  next[i] = { ...msg, content };
  p.messages = next;
  return true;
}

function markSystem(p: Obj): boolean {
  const system = p.system;
  if (typeof system === "string") {
    if (!system) return false;
    p.system = [{ type: "text", text: system, cache_control: marker }];
    return true;
  }
  if (!Array.isArray(system) || system.length === 0) return false;
  if (countMarkers(system) > 0) return false;
  const last: unknown = system[system.length - 1];
  if (!isMarkable(last)) return false;
  p.system = [...system.slice(0, -1), { ...last, cache_control: marker }];
  return true;
}

function markTools(p: Obj): boolean {
  const tools = p.tools;
  if (!Array.isArray(tools) || tools.length === 0) return false;
  if (countMarkers(tools) > 0) return false;
  const last: unknown = tools[tools.length - 1];
  if (!isObj(last)) return false;
  p.tools = [...tools.slice(0, -1), { ...last, cache_control: marker }];
  return true;
}

// Returns the payload unchanged when nothing is added. Never mutates the input.
export function addCacheMarkers(payload: unknown, opts: MarkerOptions): MarkerResult {
  if (!isObj(payload)) return { payload, added: 0 };
  const cap = Math.min(Math.max(0, Math.floor(opts.maxBreakpoints)), MAX_ANTHROPIC_BREAKPOINTS);
  let room = cap - countMarkers(payload);
  if (room <= 0) return { payload, added: 0 };

  const next: Obj = { ...payload };
  const ttl = ttlIn(payload);
  marker = ttl ? { type: "ephemeral", ttl } : MARKER;
  let added = 0;
  const steps: Array<() => boolean> = [
    () => markRolling(next),
    () => markSystem(next),
    () => (opts.markTools ? markTools(next) : false),
  ];
  for (const step of steps) {
    if (room <= 0) break;
    if (step()) {
      room -= 1;
      added += 1;
    }
  }
  return { payload: added > 0 ? next : payload, added };
}
