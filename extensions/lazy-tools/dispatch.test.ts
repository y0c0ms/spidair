import { test } from "node:test";
import assert from "node:assert/strict";
import { Type } from "typebox";
import {
  announcement,
  argumentProblems,
  prepareUseToolArguments,
  toolArguments,
  usesNativeToolChanges,
  USE_TOOL_PARAMETERS,
} from "./dispatch.ts";

// Pi's model catalog: Claude Opus 5.5 has native mid-conversation tool changes; Haiku 4.5 does not; a local
// openai-completions model never does.
const CLAUDE_5 = { api: "anthropic-messages", compat: { supportsMidConvoSystemMessages: true, supportsMidConvoToolChanges: true } };
const CLAUDE_4 = { api: "anthropic-messages", compat: { supportsStrictTools: true } };
const LOCAL = { api: "openai-completions", compat: undefined };

test("usesNativeToolChanges is true only for an anthropic model with both mid-conversation flags", () => {
  assert.equal(usesNativeToolChanges(CLAUDE_5), true);
  assert.equal(usesNativeToolChanges(CLAUDE_4), false, "a model without the flags is dispatched");
  assert.equal(usesNativeToolChanges(LOCAL), false);
  assert.equal(usesNativeToolChanges({ api: "openai-completions", compat: CLAUDE_5.compat }), false, "the flags mean nothing for another api");
  assert.equal(usesNativeToolChanges(undefined), false, "no model selected: dispatcher");
});

test("toolArguments takes an object, a JSON object string, or nothing", () => {
  assert.deepEqual(toolArguments({ query: "a" }), { query: "a" });
  assert.deepEqual(toolArguments('{"query":"a"}'), { query: "a" });
  assert.deepEqual(toolArguments(undefined), {});
  assert.throws(() => toolArguments("{bad"), /"arguments" is not valid JSON/);
  assert.throws(() => toolArguments("[1]"), /"arguments" must be a JSON object/);
  assert.throws(() => toolArguments(7), /"arguments" must be a JSON object/);
});

test("prepareUseToolArguments parses a string arguments field and leaves an object as it is", () => {
  const object = { name: "web_search", arguments: { query: "a" } };
  assert.equal(prepareUseToolArguments(object), object, "an object passes through unchanged");
  assert.deepEqual(prepareUseToolArguments({ name: "web_search", arguments: '{"query":"a"}' }), { name: "web_search", arguments: { query: "a" } });
});

test("argumentProblems names each field that does not match the schema", () => {
  const schema = Type.Object({ query: Type.String(), limit: Type.Optional(Type.Number()) }, { additionalProperties: false });
  assert.deepEqual(argumentProblems(schema, { query: "a" }), []);
  assert.deepEqual(argumentProblems(schema, { query: 5 }), ["query: must be string"]);
  // typebox reports an unknown property twice: the property, then the object that forbids it.
  assert.deepEqual(argumentProblems(schema, { query: "a", extra: true }), ["extra: schema is false", "arguments: must not have additional properties"]);
  assert.deepEqual(argumentProblems(schema, {}), ["arguments: must have required properties query"], "a missing required field is reported");
});

test("the use_tool schema takes a name and an arguments object", () => {
  assert.equal(USE_TOOL_PARAMETERS.type, "object");
  assert.deepEqual([...USE_TOOL_PARAMETERS.required].sort(), ["arguments", "name"]);
  assert.equal(USE_TOOL_PARAMETERS.properties.arguments.type, "object");
});

test("the announcement gives each tool its name, description and JSON Schema, and says to call it through use_tool", () => {
  const parameters = Type.Object({ query: Type.String({ description: "What to search for" }) });
  const text = announcement([
    { name: "web_search", description: "Search the web for pages.", parameters },
    { name: "fetch_content", description: "Fetch a URL.", parameters: Type.Object({ url: Type.String() }) },
  ]);
  assert.match(text, /Tools loaded: web_search, fetch_content\./);
  assert.match(text, /use_tool/);
  assert.match(text, /web_search\nDescription: Search the web for pages\.\nArguments \(JSON Schema\): \{/);
  assert.ok(text.includes(JSON.stringify(parameters)), "the first tool's schema is in full");
  assert.match(text, /fetch_content\nDescription: Fetch a URL\./);
});
