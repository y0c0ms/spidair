// Generates the strict JSON-schema golden fixtures from Pi itself.
//   PI_ROOT=/path/to/node_modules node generate.mjs     (default: engine/tools/pi-ref after `npm ci` there)
// Writes <tool>.input.json (Pi tool `parameters`), <tool>.strict.json (Pi makeStrictJsonSchema with the Anthropic
// predicate) for read, bash, edit, write, and cases.json (hand-written edge schemas, with Pi's output or error text).
// Re-run only when Pi is upgraded; the Rust tests in src/strict.rs compare against these files.
import { writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const piRoot = process.env.PI_ROOT ?? fileURLToPath(new URL("../../../../../tools/pi-ref/node_modules", import.meta.url));
const pi = (rel) => import(pathToFileURL(join(piRoot, "@earendil-works", rel)).href);

const { makeStrictJsonSchema } = await pi("pi-ai/dist/api/constrained-sampling.js");
const readTool = await pi("pi-coding-agent/dist/core/tools/read.js");
const bashTool = await pi("pi-coding-agent/dist/core/tools/bash.js");
const editTool = await pi("pi-coding-agent/dist/core/tools/edit.js");
const writeTool = await pi("pi-coding-agent/dist/core/tools/write.js");

// Copied from Pi's pi-ai/dist/api/anthropic-messages.js (module-private there, lines ~1364-1399).
const ANTHROPIC_STRICT_UNSUPPORTED_KEYWORDS = new Set([
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "maxItems",
    "uniqueItems",
    "minContains",
    "maxContains",
    "minProperties",
    "maxProperties",
]);
const ANTHROPIC_STRICT_STRING_FORMATS = new Set([
    "date-time",
    "time",
    "date",
    "duration",
    "email",
    "hostname",
    "uri",
    "ipv4",
    "ipv6",
    "uuid",
]);
const isAnthropicStrictUnsupportedKeyword = (key, value) => {
    if (ANTHROPIC_STRICT_UNSUPPORTED_KEYWORDS.has(key))
        return true;
    if (key === "minItems")
        return value !== 0 && value !== 1;
    if (key === "format")
        return typeof value !== "string" || !ANTHROPIC_STRICT_STRING_FORMATS.has(value);
    return false;
};
const neverUnsupported = () => false;
const predicates = { anthropic: isAnthropicStrictUnsupportedKeyword, none: neverUnsupported };

const cwd = process.cwd();
const tools = {
    read: readTool.createReadToolDefinition(cwd),
    bash: bashTool.createBashToolDefinition(cwd),
    edit: editTool.createEditToolDefinition(cwd),
    write: writeTool.createWriteToolDefinition(cwd),
};
const json = (v) => `${JSON.stringify(v, null, 2)}\n`;

for (const [name, def] of Object.entries(tools)) {
    const input = JSON.parse(JSON.stringify(def.parameters));
    const strict = makeStrictJsonSchema(def.parameters, isAnthropicStrictUnsupportedKeyword);
    writeFileSync(join(here, `${name}.input.json`), json(input));
    writeFileSync(join(here, `${name}.strict.json`), json(JSON.parse(JSON.stringify(strict))));
}

// Edge cases. `predicate`: "anthropic" (Pi's Anthropic keyword check) or "none" (always false: pure rules only).
const object = (properties, required = [], extra = {}) => ({ type: "object", properties, required, ...extra });
const cases = [
    { name: "optional-property-wrapped-in-null-anyOf", predicate: "anthropic",
      schema: object({ a: { type: "string" }, b: { type: "string" } }, ["a"]) },
    { name: "optional-type-array-with-null-not-wrapped", predicate: "anthropic",
      schema: object({ a: { type: "string" }, b: { type: ["string", "null"] } }, ["a"]) },
    { name: "optional-const-null-not-wrapped", predicate: "anthropic",
      schema: object({ b: { type: "string", const: null } }) },
    { name: "optional-enum-with-null-not-wrapped", predicate: "anthropic",
      schema: object({ b: { type: "string", enum: ["x", null] } }) },
    { name: "optional-anyOf-with-null-not-wrapped", predicate: "anthropic",
      schema: object({ b: { anyOf: [{ type: "string" }, { type: "null" }] } }) },
    { name: "optional-enum-without-null-wrapped", predicate: "anthropic",
      schema: object({ b: { enum: ["x", "y"] } }) },
    { name: "nested-object-recursion", predicate: "anthropic",
      schema: object({ o: object({ x: { type: "integer" } }) }, ["o"]) },
    { name: "array-items-object-recursion", predicate: "anthropic",
      schema: object({ arr: { type: "array", items: object({ k: { type: "string" } }) } }, ["arr"]) },
    { name: "anyOf-scalars-allowed", predicate: "anthropic",
      schema: object({ v: { anyOf: [{ type: "string" }, { type: "integer" }] } }, ["v"]) },
    { name: "anyOf-empty-rejected", predicate: "anthropic",
      schema: object({ v: { anyOf: [] } }, ["v"]) },
    { name: "anyOf-object-variant-rejected", predicate: "anthropic",
      schema: object({ v: { anyOf: [{ type: "string" }, { type: "object", properties: {} }] } }, ["v"]) },
    { name: "minItems-0-allowed", predicate: "anthropic",
      schema: object({ arr: { type: "array", items: { type: "string" }, minItems: 0 } }, ["arr"]) },
    { name: "minItems-1-allowed", predicate: "anthropic",
      schema: object({ arr: { type: "array", items: { type: "string" }, minItems: 1 } }, ["arr"]) },
    { name: "minItems-2-rejected", predicate: "anthropic",
      schema: object({ arr: { type: "array", items: { type: "string" }, minItems: 2 } }, ["arr"]) },
    { name: "maximum-rejected", predicate: "anthropic",
      schema: object({ n: { type: "integer", maximum: 5 } }, ["n"]) },
    { name: "format-date-time-allowed", predicate: "anthropic",
      schema: object({ t: { type: "string", format: "date-time" } }, ["t"]) },
    { name: "format-foo-rejected", predicate: "anthropic",
      schema: object({ t: { type: "string", format: "foo" } }, ["t"]) },
    { name: "ref-rejected", predicate: "anthropic",
      schema: object({ r: { $ref: "#/$defs/x" } }, ["r"]) },
    { name: "allOf-rejected", predicate: "anthropic",
      schema: object({ a: { allOf: [{ type: "string" }] } }, ["a"]) },
    { name: "oneOf-rejected", predicate: "anthropic",
      schema: object({ a: { oneOf: [{ type: "string" }, { type: "integer" }] } }, ["a"]) },
    { name: "not-rejected", predicate: "anthropic",
      schema: object({ a: { type: "string", not: { const: "x" } } }, ["a"]) },
    { name: "no-type-rejected", predicate: "anthropic",
      schema: object({ a: { description: "untyped" } }, ["a"]) },
    { name: "enum-only-allowed", predicate: "anthropic",
      schema: object({ a: { enum: ["a", "b"] } }, ["a"]) },
    { name: "additionalProperties-true-rejected", predicate: "anthropic",
      schema: object({ a: { type: "string" } }, ["a"], { additionalProperties: true }) },
    { name: "additionalProperties-false-allowed", predicate: "anthropic",
      schema: object({ a: { type: "string" } }, ["a"], { additionalProperties: false }) },
    { name: "additionalProperties-absent-becomes-false", predicate: "anthropic",
      schema: object({ a: { type: "string" } }, ["a"]) },
    { name: "required-unknown-property-rejected", predicate: "anthropic",
      schema: object({ a: { type: "string" } }, ["zzz"]) },
    { name: "required-not-string-array-rejected", predicate: "anthropic",
      schema: object({ a: { type: "string" } }, "a") },
    { name: "tuple-items-rejected", predicate: "anthropic",
      schema: object({ t: { type: "array", items: [{ type: "string" }] } }, ["t"]) },
    { name: "non-object-root-rejected", predicate: "anthropic",
      schema: { type: "string" } },
    { name: "root-type-array-with-null-rejected", predicate: "anthropic",
      schema: { type: ["object", "null"] } },
    { name: "properties-on-non-object-rejected", predicate: "anthropic",
      schema: object({ p: { type: "string", properties: {} } }, ["p"]) },
    { name: "properties-null-rejected", predicate: "anthropic",
      schema: { type: "object", properties: null, required: [] } },
    { name: "boolean-root-rejected", predicate: "anthropic",
      schema: true },
    { name: "boolean-property-rejected", predicate: "anthropic",
      schema: object({ p: true }, ["p"]) },
    { name: "pure-rules-maximum-kept-without-predicate", predicate: "none",
      schema: object({ n: { type: "integer", maximum: 5 } }, ["n"]) },
    { name: "pure-rules-minItems-2-kept-without-predicate", predicate: "none",
      schema: object({ arr: { type: "array", items: { type: "string" }, minItems: 2 } }, ["arr"]) },
    { name: "pure-rules-ref-still-rejected-without-predicate", predicate: "none",
      schema: object({ r: { $ref: "#/x" } }, ["r"]) },
];

const expected = cases.map((c) => {
    const pred = predicates[c.predicate];
    if (!pred) throw new Error(`${c.name}: unknown predicate ${c.predicate}`);
    const schema = JSON.parse(JSON.stringify(c.schema));
    try {
        const ok = makeStrictJsonSchema(c.schema, pred);
        return { name: c.name, predicate: c.predicate, schema, expect: { ok: JSON.parse(JSON.stringify(ok)) } };
    } catch (error) {
        if (error?.constructor?.name !== "UnsupportedStrictJsonSchemaError") throw error;
        return { name: c.name, predicate: c.predicate, schema, expect: { err: error.message } };
    }
});
writeFileSync(join(here, "cases.json"), json(expected));
console.log(`wrote 4 tools + ${expected.length} cases to ${here}`);
