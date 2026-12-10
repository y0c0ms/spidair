// spidair extension for `gemini-enterprise-direct`: calls the Gemini Enterprise endpoint directly
// using the local ~/.gemini-direct core modules (agy sign-in + gcloud token, no agy delegation).
// Silently no-ops on machines where ~/.gemini-direct is not installed.
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { randomUUID } from "node:crypto";
import {
  collapseSystemMessages,
  createAssistantMessageEventStream,
  getCurrentSystemPrompt,
  getCurrentTools,
  type Api,
  type AssistantMessage,
  type AssistantMessageEventStream,
  type Message,
  type Model,
  type SimpleStreamOptions,
  type Tool,
  type ToolCall,
  type ToolChoice as PiToolChoice,
  type TranscriptContext,
  type UserMessage,
} from "@earendil-works/pi-ai";
import type { ExtensionAPI, ProviderModelConfig } from "@earendil-works/pi-coding-agent";

export const PROVIDER = "gemini-enterprise-direct";
export const API = "gemini-enterprise-direct-api";
const BASE_URL = "https://businessaicode.eu.rep.googleapis.com";
const MARKER = "gcloud-managed";
const MARKER_LIFETIME_MS = 30 * 24 * 3600_000;

interface GeminiContent {
  role: "user" | "model";
  parts: Record<string, unknown>[];
}

interface GeminiTool {
  name: string;
  description: string;
  parameters: Record<string, unknown>;
}

type GeminiToolChoice = { mode: "AUTO" | "NONE" | "ANY"; allowedFunctionNames?: string[] };
type EffortLevel = "low" | "medium" | "high" | "xhigh";

interface BaseModel {
  id: string;
  name: string;
  efforts: EffortLevel[];
}

interface DirectCore {
  cachedModels(): Array<{ id: string; name: string }>;
  saveModels(models: Array<{ id: string; name: string }>): void;
  accessToken(): Promise<string>;
  generate(request: {
    model: string;
    system?: string;
    contents: GeminiContent[];
    tools?: GeminiTool[];
    toolChoice?: GeminiToolChoice;
    generation?: { temperature?: number; maxOutputTokens?: number };
    signal?: AbortSignal;
  }): AsyncGenerator<
    | { type: "text"; text: string }
    | { type: "thought"; text: string }
    | { type: "call"; id: string; name: string; args: Record<string, unknown>; signature?: string }
    | { type: "usage"; input?: number; output?: number; cached?: number; thoughts?: number }
    | { type: "finish"; reason: string }
  >;
  signIn(clientName: string, opts?: { signal?: AbortSignal }): Promise<{ models: Array<{ id: string; name: string }> }>;
  baseModels(models: Array<{ id: string; name: string }>): BaseModel[];
  effortFor(model: BaseModel, level: string | undefined): EffortLevel | undefined;
  modelFor(id: string, level: string | undefined, catalog: BaseModel[]): string;
  normalizeToolSchema(schema: unknown): unknown;
}

export function resolveDirectDir(env: Record<string, string | undefined> = process.env): string {
  return env.GEMINI_DIRECT_DIR || join(homedir(), ".gemini-direct");
}

export function hasDirectCore(dir: string): boolean {
  return (
    existsSync(join(dir, "core", "gemini-direct.ts")) &&
    existsSync(join(dir, "core", "models.ts")) &&
    existsSync(join(dir, "core", "signin.ts")) &&
    existsSync(join(dir, "core", "tool-schema.ts")) &&
    existsSync(join(dir, "opencode", "direct-translate.ts"))
  );
}

async function loadDirectCore(dir: string): Promise<DirectCore> {
  const [gd, models, signin, schema, translate] = await Promise.all([
    import(pathToFileURL(join(dir, "core", "gemini-direct.ts")).href),
    import(pathToFileURL(join(dir, "core", "models.ts")).href),
    import(pathToFileURL(join(dir, "core", "signin.ts")).href),
    import(pathToFileURL(join(dir, "core", "tool-schema.ts")).href),
    import(pathToFileURL(join(dir, "opencode", "direct-translate.ts")).href),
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

function textParts(content: UserMessage["content"] | Message["content"]): Record<string, unknown>[] {
  if (typeof content === "string") return content ? [{ text: content }] : [];
  if (!Array.isArray(content)) return [];
  return content.flatMap((part): Record<string, unknown>[] => {
    if (part.type === "text") return part.text ? [{ text: part.text }] : [];
    if (part.type === "image" && part.data) return [{ inlineData: { mimeType: part.mimeType, data: part.data } }];
    return [];
  });
}

function resultText(content: ReadonlyArray<{ type: string; text?: string }>): string {
  return content.flatMap((part) => (part.type === "text" && part.text ? [part.text] : [])).join("\n");
}

export function contentsOf(messages: readonly Message[]): GeminiContent[] {
  const contents: GeminiContent[] = [];
  const add = (role: "user" | "model", parts: Record<string, unknown>[]) => {
    if (parts.length === 0) return;
    const last = contents.at(-1);
    if (last?.role === role) last.parts.push(...parts);
    else contents.push({ role, parts });
  };
  for (const message of messages) {
    if (message.role === "user") {
      add("user", textParts(message.content));
    } else if (message.role === "assistant") {
      const parts: Record<string, unknown>[] = [];
      for (const block of message.content) {
        if (block.type === "text" && block.text) parts.push({ text: block.text });
        else if (block.type === "toolCall") {
          parts.push({
            functionCall: { name: block.name, args: block.arguments },
            ...(block.thoughtSignature ? { thoughtSignature: block.thoughtSignature } : {}),
          });
        }
      }
      add("model", parts);
    } else if (message.role === "toolResult") {
      add("user", [{ functionResponse: { name: message.toolName, response: { output: resultText(message.content) } } }]);
    }
  }
  return contents;
}

export function levelOf(reasoning: SimpleStreamOptions["reasoning"]): EffortLevel | undefined {
  switch (reasoning) {
    case "minimal":
    case "low":
      return "low";
    case "medium":
      return "medium";
    case "high":
      return "high";
    case "xhigh":
      return "xhigh";
    default:
      return undefined;
  }
}

export function toolChoiceOf(choice: PiToolChoice | undefined): GeminiToolChoice | undefined {
  if (choice === undefined) return undefined;
  if (choice === "auto") return { mode: "AUTO" };
  if (choice === "none") return { mode: "NONE" };
  return { mode: "ANY" };
}

export function mapGeminiUsage(turn: { input?: number; output?: number; cacheRead?: number; thoughts?: number }) {
  const cacheRead = turn.cacheRead ?? 0;
  const thoughts = turn.thoughts ?? 0;
  // Gemini's promptTokenCount already includes cachedContentTokenCount; subtract it so
  // calculateContextTokens (input + output + cacheRead) does not double-count cached tokens.
  const input = Math.max(0, (turn.input ?? 0) - cacheRead);
  const output = (turn.output ?? 0) + thoughts;
  return {
    input,
    output,
    cacheRead,
    ...(turn.thoughts !== undefined ? { reasoning: thoughts } : {}),
    totalTokens: input + output + cacheRead,
  };
}

class Writer {
  readonly output: AssistantMessage;
  #stream: AssistantMessageEventStream;
  #text: number | undefined;
  #thinking: number | undefined;

  constructor(model: Model<Api>, stream: AssistantMessageEventStream) {
    this.#stream = stream;
    this.output = {
      role: "assistant",
      content: [],
      api: model.api,
      provider: model.provider,
      model: model.id,
      usage: {
        input: 0,
        output: 0,
        cacheRead: 0,
        cacheWrite: 0,
        totalTokens: 0,
        cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
      },
      stopReason: "pending",
      timestamp: Date.now(),
    };
    stream.push({ type: "start", partial: this.output });
  }

  get done(): boolean {
    return this.#stream.done;
  }

  text(delta: string): void {
    if (!delta || this.done) return;
    this.#endThinking();
    if (this.#text === undefined) {
      this.output.content.push({ type: "text", text: "" });
      this.#text = this.output.content.length - 1;
      this.#stream.push({ type: "text_start", contentIndex: this.#text, partial: this.output });
    }
    const block = this.output.content[this.#text];
    if (block?.type !== "text") return;
    block.text += delta;
    this.#stream.push({ type: "text_delta", contentIndex: this.#text, delta, partial: this.output });
  }

  thinking(delta: string): void {
    if (!delta || this.done) return;
    this.#endText();
    if (this.#thinking === undefined) {
      this.output.content.push({ type: "thinking", thinking: "" });
      this.#thinking = this.output.content.length - 1;
      this.#stream.push({ type: "thinking_start", contentIndex: this.#thinking, partial: this.output });
    }
    const block = this.output.content[this.#thinking];
    if (block?.type !== "thinking") return;
    block.thinking += delta;
    this.#stream.push({ type: "thinking_delta", contentIndex: this.#thinking, delta, partial: this.output });
  }

  toolCall(call: ToolCall): void {
    this.#endText();
    this.#endThinking();
    this.output.content.push(call);
    const contentIndex = this.output.content.length - 1;
    this.#stream.push({ type: "toolcall_start", contentIndex, partial: this.output });
    this.#stream.push({ type: "toolcall_delta", contentIndex, delta: JSON.stringify(call.arguments), partial: this.output });
    this.#stream.push({ type: "toolcall_end", contentIndex, toolCall: call, partial: this.output });
  }

  usage(turn: { input?: number; output?: number; cacheRead?: number; thoughts?: number }): void {
    const mapped = mapGeminiUsage(turn);
    const usage = this.output.usage;
    usage.input = mapped.input;
    usage.output = mapped.output;
    usage.cacheRead = mapped.cacheRead;
    if (mapped.reasoning !== undefined) usage.reasoning = mapped.reasoning;
    usage.totalTokens = mapped.totalTokens + usage.cacheWrite;
  }

  finish(reason: "stop" | "length" | "toolUse"): void {
    if (this.done) return;
    this.#endText();
    this.#endThinking();
    this.output.stopReason = reason;
    this.#stream.push({ type: "done", reason, message: this.output });
  }

  fail(reason: "aborted" | "error", message: string): void {
    if (this.done) return;
    this.#endText();
    this.#endThinking();
    this.output.stopReason = reason;
    this.output.errorMessage = message;
    this.#stream.push({ type: "error", reason, error: this.output });
  }

  #endText(): void {
    if (this.#text === undefined) return;
    const block = this.output.content[this.#text];
    if (block?.type === "text") {
      this.#stream.push({ type: "text_end", contentIndex: this.#text, content: block.text, partial: this.output });
    }
    this.#text = undefined;
  }

  #endThinking(): void {
    if (this.#thinking === undefined) return;
    const block = this.output.content[this.#thinking];
    if (block?.type === "thinking") {
      this.#stream.push({ type: "thinking_end", contentIndex: this.#thinking, content: block.thinking, partial: this.output });
    }
    this.#thinking = undefined;
  }
}

function toProviderModel(model: BaseModel): ProviderModelConfig {
  const has = (e: EffortLevel) => model.efforts.includes(e);
  return {
    id: model.id,
    name: model.name,
    reasoning: model.efforts.length > 0,
    ...(model.efforts.length > 0
      ? {
          thinkingLevelMap: {
            minimal: has("low") ? "low" : null,
            low: has("low") ? "low" : null,
            medium: has("medium") ? "medium" : null,
            high: has("high") ? "high" : null,
            xhigh: has("xhigh") ? "xhigh" : null,
          },
        }
      : {}),
    input: ["text", "image"],
    cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
    contextWindow: 1_048_576,
    maxTokens: 65_536,
  };
}

function toolsOf(tools: readonly Tool[] | undefined, normalize: (schema: unknown) => unknown): GeminiTool[] {
  return (tools ?? []).map((tool) => {
    const schema = normalize(tool.parameters);
    const params = typeof schema === "object" && schema !== null && !Array.isArray(schema) ? (schema as Record<string, unknown>) : { type: "object", properties: {} };
    return { name: tool.name, description: tool.description, parameters: params };
  });
}

export default async function geminiDirect(pi: ExtensionAPI): Promise<void> {
  const dir = resolveDirectDir();
  if (!hasDirectCore(dir)) return;

  const core = await loadDirectCore(dir);
  let catalog = core.baseModels(core.cachedModels());

  const streamDirect = (model: Model<Api>, context: TranscriptContext, options?: SimpleStreamOptions): AssistantMessageEventStream => {
    const stream = createAssistantMessageEventStream();
    void (async () => {
      const writer = new Writer(model, stream);
      let calls = 0;
      let reason: string | undefined;
      try {
        const transcript = collapseSystemMessages(context);
        const system = getCurrentSystemPrompt(transcript.messages) || undefined;
        const rawTools = getCurrentTools(transcript.messages);
        const targetModel = core.modelFor(model.id, levelOf(options?.reasoning), catalog);
        let reqPayload = {
          model: targetModel,
          system,
          contents: contentsOf(transcript.messages),
          tools: toolsOf(rawTools, core.normalizeToolSchema),
          toolChoice: toolChoiceOf(options?.toolChoice),
          generation: { temperature: options?.temperature, maxOutputTokens: options?.maxTokens },
          signal: options?.signal,
        };
        if (options?.onPayload) {
          const replaced = await options.onPayload(reqPayload, model);
          if (replaced && typeof replaced === "object") reqPayload = replaced as typeof reqPayload;
        }
        const usage: { input?: number; output?: number; cacheRead?: number; thoughts?: number } = {};
        for await (const event of core.generate(reqPayload)) {
          switch (event.type) {
            case "text":
              writer.text(event.text);
              break;
            case "thought":
              writer.thinking(event.text);
              break;
            case "call":
              calls += 1;
              writer.toolCall({
                type: "toolCall",
                id: randomUUID(),
                name: event.name,
                arguments: event.args as ToolCall["arguments"],
                thoughtSignature: event.signature,
              });
              break;
            case "usage":
              usage.input = event.input ?? usage.input;
              usage.output = event.output ?? usage.output;
              usage.cacheRead = event.cached ?? usage.cacheRead;
              usage.thoughts = event.thoughts ?? usage.thoughts;
              break;
            case "finish":
              reason = event.reason;
              break;
          }
        }
        writer.usage(usage);
        writer.finish(calls > 0 ? "toolUse" : reason === "MAX_TOKENS" ? "length" : "stop");
      } catch (error) {
        if (options?.signal?.aborted) writer.fail("aborted", "Request was aborted");
        else writer.fail("error", error instanceof Error ? error.message : String(error));
      }
    })();
    return stream;
  };

  pi.registerProvider(PROVIDER, {
    name: "Gemini Enterprise Direct",
    baseUrl: BASE_URL,
    apiKey: MARKER,
    api: API,
    streamSimple: streamDirect,
    models: catalog.map(toProviderModel),
    oauth: {
      name: "Gemini Enterprise direct (agy sign-in, gcloud token)",
      async login(callbacks) {
        callbacks.onProgress?.("Checking the Gemini Enterprise tier through agy (it opens a browser only if a sign-in is needed)...");
        const { models } = await core.signIn("spidair-direct", { signal: callbacks.signal });
        core.saveModels(models);
        catalog = core.baseModels(models);
        await core.accessToken();
        return { access: MARKER, refresh: MARKER, expires: Date.now() + MARKER_LIFETIME_MS };
      },
      async refreshToken(credentials) {
        return { ...credentials, expires: Date.now() + MARKER_LIFETIME_MS };
      },
      getApiKey: () => MARKER,
    },
  });
}
