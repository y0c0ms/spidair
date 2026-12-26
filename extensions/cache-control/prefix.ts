// Prompt-prefix fingerprints and cache accounting.
// A provider cache reuses the longest unchanged prefix of the previous request. The request is split
// into components in cache order: settings, tools, system, then one component per message.
// A change in an early component reprocesses everything after it.
// cache_control keys are ignored, so Pi moving its own markers never looks like a change.
import { createHash } from "node:crypto";
import { isObj } from "./markers.ts";

// A change within this many tokens of the end of the previous request costs little. It is not reported.
export const STABILITY_TAIL_TOKENS = 1024;

export interface Component {
  kind: "settings" | "tools" | "system" | "message";
  index: number;
  role?: string;
  hash: string;
  tokens: number;
}

export interface Fingerprint {
  components: Component[];
  // Details for explaining a bust: each setting as canonical JSON, the tool names in order, the system text.
  settings?: Record<string, string>;
  toolNames?: string[];
  systemText?: string;
  // Canonical text of each message, so a message bust can show where the two versions first differ.
  messageTexts?: string[];
}

export interface Bust {
  reason: string;
  reprocessedTokens: number;
}

export interface Usage {
  input: number;
  cacheRead: number;
  cacheWrite: number;
}

export interface CacheStat extends Usage {
  seq: number;
  model: string;
  hitPct: number | null;
  bust?: Bust;
}

export interface CacheTotals {
  requests: number;
  busts: number;
}

// Rough estimate: about four characters per token.
export function estimateTokens(text: string): number {
  return Math.ceil(text.length / 4);
}

// Canonical JSON: sorted keys, undefined dropped, cache_control dropped at every depth.
function stable(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(stable).join(",")}]`;
  if (isObj(value)) {
    const keys = Object.keys(value)
      .filter((k) => k !== "cache_control" && value[k] !== undefined)
      .sort();
    return `{${keys.map((k) => `${JSON.stringify(k)}:${stable(value[k])}`).join(",")}}`;
  }
  const json = JSON.stringify(value);
  return json === undefined ? "null" : json;
}

function component(kind: Component["kind"], index: number, role: string | undefined, value: unknown): Component {
  const text = stable(value);
  return {
    kind,
    index,
    role,
    hash: createHash("sha384").update(text).digest("hex"),
    tokens: estimateTokens(text),
  };
}

// Anthropic reads a plain string and a single text block as the same content. Pi sends the last user message as
// a text block (it carries cache_control) and sends it as a plain string once it is no longer last. Both forms
// are the string. Any other block (images, tool results, several blocks) stays as it is.
function plainText(content: unknown): string | undefined {
  if (!Array.isArray(content) || content.length !== 1) return undefined;
  const [block] = content;
  if (!isObj(block) || block.type !== "text" || typeof block.text !== "string") return undefined;
  const onlyTextKeys = Object.keys(block).every((k) => k === "type" || k === "text" || k === "cache_control");
  return onlyTextKeys ? block.text : undefined;
}

// The message as the provider reads it for the prefix: a single text block becomes its plain string.
function prefixForm(message: unknown): unknown {
  if (!isObj(message)) return message;
  const text = plainText(message.content);
  return text === undefined ? message : { ...message, content: text };
}

function roleOf(message: unknown): string | undefined {
  if (!isObj(message)) return undefined;
  return typeof message.role === "string" ? message.role : undefined;
}

const NOT_IN_PREFIX = ["max_tokens", "max_output_tokens", "max_completion_tokens", "maxOutputTokens", "generationConfig", "temperature", "top_p", "top_k", "stop_sequences", "stream", "metadata"];

export function fingerprint(payload: unknown): Fingerprint {
  const obj = isObj(payload) ? payload : { payload };
  // Thinking and effort are not part of the cached prefix: a level change does not rewrite the cache
  // (measured: low to high on the same prefix read 51,334 tokens from cache, 0 written). Leave them out.
  // Gemini-style payloads (custom providers) carry the conversation as `contents`; an abort signal is not a setting.
  const { tools, system, messages: msgs, contents, thinking, output_config, signal, ...all } = obj as Record<string, unknown>;
  // Sampling and output limits are not part of the cached prefix: Pi trims max_tokens as the context fills
  // (64000 -> 63958 -> 63380) and the provider still reads the whole prefix from cache (measured: ~810k cacheRead,
  // a few hundred cacheWrite on each of those turns). They are left out so they never raise a false bust.
  const settings: Record<string, unknown> = { ...all };
  for (const k of NOT_IN_PREFIX) delete settings[k];
  const messages = msgs ?? contents;
  const components: Component[] = [
    component("settings", -1, undefined, settings),
    component("tools", -1, undefined, tools ?? null),
    component("system", -1, undefined, system ?? null),
  ];
  const messageTexts: string[] = [];
  if (Array.isArray(messages)) {
    messages.forEach((m: unknown, i: number) => {
      const form = prefixForm(m);
      components.push(component("message", i, roleOf(m), form));
      messageTexts.push(stable(form));
    });
  }
  const settingValues: Record<string, string> = {};
  for (const [k, v] of Object.entries(settings)) if (v !== undefined) settingValues[k] = stable(v);
  return { components, settings: settingValues, toolNames: toolNamesOf(tools), systemText: stable(system ?? null), messageTexts };
}

function toolNamesOf(tools: unknown): string[] {
  if (!Array.isArray(tools)) return [];
  return tools.map((t) => {
    if (!isObj(t)) return "?";
    if (typeof t.name === "string") return t.name;
    const fn = t.function;
    if (isObj(fn) && typeof fn.name === "string") return fn.name;
    // Gemini groups tools as { functionDeclarations: [...] }.
    const decls = t.functionDeclarations;
    if (Array.isArray(decls)) return decls.map((d) => (isObj(d) && typeof d.name === "string" ? d.name : "?")).join(",");
    return "?";
  });
}

const short = (v: string | undefined, n = 40): string => (v === undefined ? "(unset)" : v.length > n ? `${v.slice(0, n - 1)}…` : v);

// Which request settings differ, as "key: old → new".
export function settingsDiff(a: Record<string, string> = {}, b: Record<string, string> = {}): string[] {
  const keys = [...new Set([...Object.keys(a), ...Object.keys(b)])].sort();
  return keys.filter((k) => a[k] !== b[k]).map((k) => `${k}: ${short(a[k])} → ${short(b[k])}`);
}

export function toolsDiff(a: string[] = [], b: string[] = []): string {
  const added = b.filter((n) => !a.includes(n));
  const removed = a.filter((n) => !b.includes(n));
  const parts: string[] = [];
  if (added.length) parts.push(`added ${added.join(", ")}`);
  if (removed.length) parts.push(`removed ${removed.join(", ")}`);
  if (parts.length === 0) {
    if (a.join() !== b.join()) return "tool order changed";
    return "a tool's description or schema changed";
  }
  return parts.join("; ");
}

// Where two system prompts first differ, with a little text from each side.
export function systemDiff(a = "", b = ""): string {
  let i = 0;
  while (i < a.length && i < b.length && a[i] === b[i]) i++;
  const clip = (s: string) => JSON.stringify(s.slice(i, i + 40));
  return `first difference at char ${i} of ${a.length}: ${clip(a)} → ${clip(b)}`;
}

function reason(old: Component, now: Component | undefined, prev?: Fingerprint, next?: Fingerprint): string {
  switch (old.kind) {
    case "settings": {
      const diff = settingsDiff(prev?.settings, next?.settings);
      return diff.length ? `request settings changed (${diff.join("; ")})` : "request settings changed";
    }
    case "tools":
      return `tool list changed (${toolsDiff(prev?.toolNames, next?.toolNames)})`;
    case "system":
      return `system prompt changed (${systemDiff(prev?.systemText, next?.systemText)})`;
    case "message":
      if (!now) return `conversation shortened at message ${old.index} (${old.role})`;
      return `message ${old.index} of ${prev?.messageTexts?.length ?? "?"} (${old.role}) changed (${systemDiff(prev?.messageTexts?.[old.index], next?.messageTexts?.[old.index])})`;
  }
}

// Compares the new request with the previous one. Returns a bust only when the reprocessed part is larger
// than the tail tolerance. A normal append (every earlier component unchanged) is never a bust.
export function findBust(prev: Fingerprint, next: Fingerprint): Bust | undefined {
  const a = prev.components;
  const b = next.components;
  let i = 0;
  while (i < a.length && i < b.length && a[i].hash === b[i].hash) i++;
  if (i === a.length) return undefined;
  const reprocessedTokens = a.slice(i).reduce((n, c) => n + c.tokens, 0);
  if (reprocessedTokens <= STABILITY_TAIL_TOKENS) return undefined;
  return { reason: reason(a[i], b[i], prev, next), reprocessedTokens };
}

// Share of input tokens served from the cache. Null when the request had no input tokens at all.
export function hitRate(u: Usage): number | null {
  const total = u.input + u.cacheRead + u.cacheWrite;
  return total > 0 ? (u.cacheRead / total) * 100 : null;
}

function pct(v: number | null): string {
  return v === null ? "n/a" : `${v.toFixed(1)}%`;
}

export function formatReport(recent: CacheStat[], totals: CacheTotals): string {
  if (recent.length === 0) return "Prompt cache: no requests recorded yet.";
  const sum = recent.reduce(
    (acc, s) => ({
      input: acc.input + s.input,
      cacheRead: acc.cacheRead + s.cacheRead,
      cacheWrite: acc.cacheWrite + s.cacheWrite,
    }),
    { input: 0, cacheRead: 0, cacheWrite: 0 },
  );
  const lines = [
    `Prompt cache: last ${recent.length} requests, hit rate ${pct(hitRate(sum))}. ` +
      `Total ${totals.requests} requests, ${totals.busts} busts.`,
  ];
  for (const s of recent) {
    let line = `#${s.seq} ${s.model}  hit ${pct(s.hitPct)}  input ${s.input}  read ${s.cacheRead}  write ${s.cacheWrite}`;
    if (s.bust) line += `  BUST: ${s.bust.reason} (about ${s.bust.reprocessedTokens} tokens reprocessed)`;
    lines.push(line);
  }
  return lines.join("\n");
}
