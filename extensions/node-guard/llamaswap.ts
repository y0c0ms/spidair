// llama-swap HTTP client. Only two endpoints are used: GET /running and GET /unload.
// Both are plain HTTP on the node URL, for example http://198.51.100.3:11435.
export interface RunningModel {
  model: string;
  // "ready" | "starting" | "stopping" as llama-swap reports them.
  state: string;
  ttl?: number;
  cmd?: string;
}

export const DEFAULT_TIMEOUT_MS = 3000;

export interface CallOptions {
  signal?: AbortSignal;
  timeoutMs?: number;
}

// Reads one property of an untyped JSON value. Returns undefined when the value is not an object.
export function field(value: unknown, key: string): unknown {
  return typeof value === "object" && value !== null && key in value ? value[key] : undefined;
}

// Throws on a malformed payload. A missing or wrong `running` array is a protocol error, not an empty list.
export function parseRunning(json: unknown): RunningModel[] {
  const list = field(json, "running");
  if (!Array.isArray(list)) throw new Error("llama-swap: /running has no running array");
  return list.map((entry) => {
    const model = field(entry, "model");
    const state = field(entry, "state");
    if (typeof model !== "string" || typeof state !== "string") {
      throw new Error("llama-swap: /running entry without model or state");
    }
    const row: RunningModel = { model, state };
    const ttl = field(entry, "ttl");
    const cmd = field(entry, "cmd");
    if (typeof ttl === "number") row.ttl = ttl;
    if (typeof cmd === "string") row.cmd = cmd;
    return row;
  });
}

async function call(baseUrl: string, path: string, opts: CallOptions): Promise<Response> {
  const timeout = AbortSignal.timeout(opts.timeoutMs ?? DEFAULT_TIMEOUT_MS);
  const signal = opts.signal ? AbortSignal.any([opts.signal, timeout]) : timeout;
  const url = `${baseUrl.replace(/\/+$/, "")}${path}`;
  const res = await fetch(url, { signal });
  if (!res.ok) throw new Error(`llama-swap ${path}: HTTP ${res.status}`);
  return res;
}

export async function running(baseUrl: string, opts: CallOptions = {}): Promise<RunningModel[]> {
  const res = await call(baseUrl, "/running", opts);
  return parseRunning(await res.json());
}

// llama-swap answers "OK". The body is not checked; a non-2xx status throws.
export async function unload(baseUrl: string, opts: CallOptions = {}): Promise<void> {
  await call(baseUrl, "/unload", opts);
}
