// Fake of the core's request module: cached model list, token, and generate() driven by the request.
import { appendFileSync } from "node:fs";

type Model = { id: string; name: string };
type Part = Record<string, any>;
type Request = { model: string; contents: { role: string; parts: Part[] }[]; signal?: AbortSignal };

let saved: Model[] | undefined;
const DEFAULT_MODELS: Model[] = [
  { id: "echo", name: "Echo" },
  { id: "echo-vision", name: "Echo Vision" },
];

process.stderr.write(`fake core started pid ${process.pid}\n`);

const log = (line: string): void => {
  if (process.env.FAKE_CORE_LOG) appendFileSync(process.env.FAKE_CORE_LOG, `${line}\n`);
};
const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

export function cachedModels(): Model[] {
  return saved ?? DEFAULT_MODELS;
}

export function saveModels(models: Model[]): void {
  saved = models;
}

export async function accessToken(): Promise<string> {
  return "fake-token";
}

export async function* generate(request: Request): AsyncGenerator<Record<string, any>> {
  log(`stream ${request.model}`);
  request.signal?.addEventListener("abort", () => log(`cancel ${request.model}`), { once: true });
  const last = request.contents.at(-1);
  const response = last?.parts.find((p) => p.functionResponse)?.functionResponse;
  const text = (last?.parts ?? []).map((p) => p.text ?? "").join("");
  const usage = { type: "usage", input: 10, output: 5, cached: 0 };
  if (response) {
    yield { type: "text", text: `tool result: ${String(response.response?.output ?? "").slice(0, 200)}` };
    yield usage;
    yield { type: "finish", reason: "STOP" };
    return;
  }
  if (request.model.includes("@")) yield { type: "thought", text: `thinking about: ${text}` };
  const call = /call\s+(\S+)\s+(\{[\s\S]*\})/.exec(text);
  if (call) {
    let args = {};
    try {
      args = JSON.parse(call[2]);
    } catch {
      // keep {}
    }
    yield { type: "call", id: "c1", name: call[1], args };
    yield usage;
    yield { type: "finish", reason: "STOP" };
    return;
  }
  const word = text.trim();
  if (word === "fail") {
    yield { type: "text", text: "partial" };
    throw new Error("fake failure");
  }
  if (word === "crash") {
    yield { type: "text", text: "about to crash" };
    await sleep(50);
    process.exit(3);
  }
  if (word === "slow") {
    for (let i = 0; i < 50 && !request.signal?.aborted; i++) {
      yield { type: "text", text: `tick ${i} ` };
      await sleep(100);
    }
  } else {
    yield { type: "text", text: "echo: " };
    yield { type: "text", text };
  }
  yield usage;
  yield { type: "finish", reason: "STOP" };
}
