// Dispatcher for models without native mid-conversation tool changes (docs/CACHE-BUSTS.md B1). Such a model cannot
// receive a tool added mid-session without rewriting the request's tool list, so a tool loaded mid-session is not
// declared until the next compaction. The model calls it through one fixed declared tool, `use_tool`, and the tool's
// name, description and JSON Schema reach the model in the result of the call that loaded it. Pure: no Pi imports
// except types, so the tests load it directly.
import { Type, type TSchema } from "typebox";
import { Errors } from "typebox/value";

export const USE_TOOL = "use_tool";

// The description and schema are the ones measured in tools/bench/dispatcher-recall.mjs (DISPATCHER).
export const USE_TOOL_DESCRIPTION =
  "Call a tool that was loaded during this session. Loaded tools, their rules and their argument schemas are announced in the conversation. " +
  "Pass the tool's name and its arguments object exactly as its schema requires.";
export const USE_TOOL_PARAMETERS = Type.Object({
  name: Type.String(),
  arguments: Type.Object({}, { additionalProperties: true }),
});

export interface UseToolInput {
  name: string;
  arguments: Record<string, unknown>;
}

/** The fields of a loaded tool that the announcement and the argument check read. */
export interface LoadedTool {
  name: string;
  description: string;
  parameters: TSchema;
}

interface NativeToolChangeCompat {
  supportsMidConvoSystemMessages?: boolean;
  supportsMidConvoToolChanges?: boolean;
}

/**
 * Whether Pi declares tools to this model with mid-conversation tool_addition blocks. Pi's anthropic-messages request
 * builder adds the hidden placeholder under the same two flags (pi-ai api/anthropic-messages.js, nativeToolChanges), so
 * the placeholder and this check agree. Every other model gets the dispatcher.
 */
export function usesNativeToolChanges(model: { api: string; compat?: unknown } | undefined): boolean {
  const compat = model?.compat as NativeToolChangeCompat | undefined;
  return model?.api === "anthropic-messages" && compat?.supportsMidConvoSystemMessages === true && compat?.supportsMidConvoToolChanges === true;
}

/**
 * The arguments object of a use_tool call. The model may send it as a JSON string; Pi validates the call against the
 * use_tool schema, so the string is parsed before that (prepareUseToolArguments).
 */
export function toolArguments(raw: unknown): Record<string, unknown> {
  let value = raw;
  if (typeof raw === "string") {
    try {
      value = JSON.parse(raw);
    } catch (error) {
      throw new Error(`"arguments" is not valid JSON: ${error instanceof Error ? error.message : String(error)}`);
    }
  }
  if (value === undefined) return {};
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw new Error(`"arguments" must be a JSON object`);
  return value as Record<string, unknown>;
}

/** Pi's prepareArguments hook for use_tool: a JSON string in `arguments` becomes the object it encodes. */
export function prepareUseToolArguments(args: unknown): UseToolInput {
  const input = args as Partial<UseToolInput> | null | undefined;
  if (input === null || typeof input !== "object" || typeof input.arguments !== "string") return args as UseToolInput;
  return { ...input, arguments: toolArguments(input.arguments) } as UseToolInput;
}

/** Why the arguments do not match the tool's schema, one entry per problem. Empty when they match. */
export function argumentProblems(schema: TSchema, args: Record<string, unknown>): string[] {
  return [...Errors(schema, args)].map((error) => `${error.instancePath ? error.instancePath.replace(/^\//, "") : "arguments"}: ${error.message}`);
}

/** The announcement of loaded tools: per tool its name, description and JSON Schema, and how to call it. */
export function announcement(tools: readonly LoadedTool[]): string {
  const names = tools.map((tool) => tool.name).join(", ");
  const blocks = tools.map(
    (tool) => `${tool.name}\nDescription: ${tool.description}\nArguments (JSON Schema): ${JSON.stringify(tool.parameters)}`,
  );
  return (
    `[spidair] Tools loaded: ${names}. Call each one through use_tool: "name" is the tool's name and "arguments" is an ` +
    `object that matches its JSON Schema.\n\n${blocks.join("\n\n")}`
  );
}

export function unknownToolMessage(name: string, loaded: readonly string[]): string {
  if (loaded.length === 0) {
    return `"${name}" is not a loaded tool, and no tool is loaded. enable_tools and tool_search load tools; a prompt that names a bundle loads it too.`;
  }
  return `"${name}" is not a loaded tool. Loaded tools: ${loaded.join(", ")}.`;
}

export function invalidArgumentsMessage(tool: LoadedTool, problems: readonly string[]): string {
  return (
    `Invalid arguments for "${tool.name}": ${problems.join("; ")}. ` +
    `Its arguments must match this JSON Schema: ${JSON.stringify(tool.parameters)}`
  );
}
