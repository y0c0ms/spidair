// Messages the provider has already received this session. The provider caches the request by prefix, so a message
// that was sent is never redacted again: rewriting it would bust the cache from that message on (cache D1).
// A value learned later applies to new messages only. An old message that holds it was sent with it and stays so;
// the guard warns once (index.ts).
import { createHash } from "node:crypto";
import type { KnownScanner } from "./registry.ts";
import { scrubDeep } from "./registry.ts";

interface Sent {
  // Identity of the message, so the same position holds the same message across requests.
  identity: string;
  body: unknown;
}

type Obj = Record<string, unknown>;

const isRecord = (v: unknown): v is Obj => typeof v === "object" && v !== null && !Array.isArray(v);

// The conversation in the payload: messages (Anthropic, OpenAI chat) or contents (Gemini).
export function conversationKey(payload: unknown): "messages" | "contents" | undefined {
  if (!isRecord(payload)) return undefined;
  if (Array.isArray(payload.messages)) return "messages";
  if (Array.isArray(payload.contents)) return "contents";
  return undefined;
}

// cache_control is left out: Pi moves its markers from one request to the next.
function identityOf(message: unknown): string {
  const json = JSON.stringify(message, (key, value: unknown) => (key === "cache_control" ? undefined : value));
  return createHash("sha256").update(json ?? "").digest("hex");
}

// The frozen body with the cache_control markers of the current message. A marker copied from an earlier request
// would add a breakpoint this request does not ask for.
function withMarkersOf(message: unknown, body: unknown): unknown {
  if (Array.isArray(message) && Array.isArray(body)) return body.map((b, i) => withMarkersOf(message[i], b));
  if (isRecord(message) && isRecord(body)) {
    const out: Obj = {};
    for (const [key, value] of Object.entries(body)) {
      if (key !== "cache_control") out[key] = withMarkersOf(message[key], value);
    }
    if (message.cache_control !== undefined) out.cache_control = message.cache_control;
    return out;
  }
  return body;
}

export class SentMessages {
  // The messages of the latest request, as they were sent.
  #sent: Sent[] = [];

  // Scrubs a request. The conversation is scrubbed message by message: a message at the same position with the same
  // identity as in the latest request is reused in the form it was sent. Other messages go through scrub.
  // Everything else in the payload is scrubbed as before. Returns the names of known values that the reused
  // messages hold: they were sent before those values were known.
  scrubRequest(
    payload: unknown,
    scrub: (text: string) => string,
    scanner: KnownScanner,
  ): { payload: unknown; exposed: string[] } {
    const key = conversationKey(payload);
    if (!isRecord(payload) || key === undefined) return { payload: scrubDeep(payload, scrub), exposed: [] };
    const messages = payload[key] as unknown[];
    const exposed = new Set<string>();
    const previous = this.#sent;
    const sent: Sent[] = [];
    const scrubbed = messages.map((message, i) => {
      const identity = identityOf(message);
      const before = previous[i];
      let body: unknown;
      if (before && before.identity === identity) {
        body = withMarkersOf(message, before.body);
        scrubDeep(before.body, (text) => {
          scanner.redact(text, (name) => exposed.add(name));
          return text;
        });
      } else {
        body = scrubDeep(message, scrub);
      }
      sent.push({ identity, body });
      return body;
    });
    this.#sent = sent;
    const out: Obj = {};
    for (const [k, v] of Object.entries(payload)) out[k] = k === key ? scrubbed : scrubDeep(v, scrub);
    return { payload: out, exposed: [...exposed] };
  }

  // Drops the record. Called on session shutdown with the other session data.
  clear(): void {
    this.#sent = [];
  }
}
