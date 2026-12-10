// Tests for the type translation of module files (analyze/types.mjs): interfaces and type aliases become structs and
// enums, object-literal returns become json! or the declared struct, typed parameters get field access, and a
// declaration that cannot be translated stays TODO with its category. Each test analyses one module source in
// module mode and emits it with port-emit-modules.mjs (no files are written).
import { test } from "node:test";
import assert from "node:assert/strict";
import { analyzeSource } from "../port-analyze.mjs";
import { emitModule, todoLineCount } from "../port-emit-modules.mjs";
import { readEventNames } from "../port.mjs";

const events = readEventNames();

/** The emitted src/<name>.rs of one module source (module mode). */
function emit(src) {
  const analysis = analyzeSource(src, { fileName: "demo/shape.ts", ext: "demo", events, moduleMode: true, moduleName: "shape" });
  return { text: emitModule({ ext: "demo", rel: "demo/shape.ts", name: "shape", analysis }), analysis };
}

test("interface to struct: members are fields in order, with the derive line and the source line as comment", () => {
  const { text } = emit(`export interface Point {
  x: number;
  y: number;
  label: string;
  visible: boolean;
}
`);
  assert.match(text, /^\/\/ demo\/shape\.ts:1: export interface Point \{$/m);
  assert.match(text, /^#\[derive\(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize\)\]$/m);
  assert.match(text, /^pub struct Point \{\n    pub x: f64,\n    pub y: f64,\n    pub label: String,\n    pub visible: bool,\n\}$/m);
  assert.equal(todoLineCount(text), 0);
});

test("optional field: Option with skip_serializing_if, and a camelCase JSON name kept by rename", () => {
  const { text } = emit(`export interface Opts {
  maxCount?: number;
  name?: string;
}
`);
  assert.match(text, /^    #\[serde\(rename = "maxCount", skip_serializing_if = "Option::is_none"\)\]$/m);
  assert.match(text, /^    pub max_count: Option<f64>,$/m);
  assert.match(text, /^    #\[serde\(skip_serializing_if = "Option::is_none"\)\]$/m);
  assert.match(text, /^    pub name: Option<String>,$/m);
});

test("literal union: a simple string-literal union is an enum with one renamed variant per literal", () => {
  const { text } = emit(`export type Mode = "fast" | "slow";
export interface Job {
  mode: "on" | "off-now";
  when?: Mode;
}
`);
  assert.match(text, /^pub enum Mode \{$/m);
  assert.match(text, /^    #\[serde\(rename = "fast"\)\]\n    Fast,$/m);
  assert.match(text, /^    #\[serde\(rename = "slow"\)\]\n    Slow,$/m);
  // A field union is named after its struct and field; a literal with a dash is one variant with the JSON name kept.
  assert.match(text, /^pub enum JobMode \{$/m);
  assert.match(text, /^    #\[serde\(rename = "off-now"\)\]\n    OffNow,$/m);
  assert.match(text, /^    pub mode: JobMode,$/m);
  assert.match(text, /^    pub when: Option<Mode>,$/m);
});

test("a union that is not simple (a non-literal member) is serde_json::Value, not an enum", () => {
  const { text } = emit(`export interface Cell {
  value: string | number;
}
`);
  assert.doesNotMatch(text, /pub enum/);
  assert.match(text, /^    pub value: serde_json::Value,$/m);
});

test("nested plain object: a nested struct named <Parent><Field>, emitted before the parent", () => {
  const { text } = emit(`export interface Outer {
  inner: { depth: number; tags: string[] };
}
`);
  const nested = text.indexOf("pub struct OuterInner {");
  const parent = text.indexOf("pub struct Outer {");
  assert.ok(nested > 0 && parent > nested, "the nested struct is emitted first");
  assert.match(text, /^    pub inner: OuterInner,$/m);
  assert.match(text, /^    pub tags: Vec<String>,$/m);
});

test("object-literal return: an object type literal or unknown is serde_json::json!, a declared struct is a struct literal", () => {
  const { text } = emit(`export interface Shape { name: string; count?: number }
export function asJson(n: number): { a: number; b: string } {
  return { a: n, b: "x" };
}
export function asUnknown(n: number): unknown {
  return { a: n };
}
export function shape(n: number): Shape {
  return { name: "x", count: n };
}
export function partial(): Shape {
  return { count: 1 };
}
`);
  assert.match(text, /^pub fn as_json\(n: f64\) -> serde_json::Value \{$/m);
  assert.doesNotMatch(text, /pub struct TType/);
  assert.match(text, /serde_json::json!\(\{"a": serde_json::json!\(n\), "b": serde_json::json!\("x"\)\}\)/);
  assert.match(text, /^pub fn as_unknown\(n: f64\) -> serde_json::Value \{$/m);
  assert.match(text, /^pub fn shape\(n: f64\) -> Shape \{$/m);
  assert.match(text, /Shape \{ name: "x"\.to_string\(\), count: Some\(n\) \}/);
  // A struct literal that leaves out a required field does not translate (the function stays TODO).
  assert.match(text, /^\/\/ TODO\(port:[a-z-]+\): export function partial\(\): Shape \{/m);
});

test("typed parameter: a declared struct is a struct parameter, and its fields are read with their types", () => {
  const { text } = emit(`export interface Shape { name: string; count: number; mode: "on" | "off"; extra?: string }
export function label(s: Shape): string {
  return s.name;
}
export function bump(s: Shape): number {
  return s.count;
}
export function inline(m: { tag: string }): string {
  return m.tag;
}
`);
  assert.match(text, /^pub fn label\(s: Shape\) -> String \{$/m);
  assert.match(text, /^    s\.name\.to_string\(\)$/m);
  assert.match(text, /^pub fn bump\(s: Shape\) -> f64 \{$/m);
  assert.match(text, /^    s\.count$/m);
  // An inline object type parameter is a struct named after the function and the parameter.
  assert.match(text, /^pub struct InlineM \{$/m);
  assert.match(text, /^pub fn inline\(m: InlineM\) -> String \{$/m);
});

test("untranslatable declaration: a member with a call-form type stays TODO, with the category of the subtree", () => {
  const { text, analysis } = emit(`import { spawn } from "node:child_process";
export interface Proc {
  child: ReturnType<typeof spawn>;
}
export interface Holder {
  run: () => void;
}
`);
  assert.doesNotMatch(text, /pub struct Proc/);
  assert.doesNotMatch(text, /pub struct Holder/);
  assert.match(text, /^\/\/ TODO\(port:child-process\): export interface Proc \{ /m);
  assert.match(text, /^\/\/ TODO\(port:other\): export interface Holder \{ /m);
  assert.ok(analysis.counts.todoByCategory["child-process"].statements >= 1);
});

test("a declaration that uses a failed declaration stays TODO, and its reason names the failure", () => {
  const { analysis } = emit(`export interface Bad { run(): void }
export interface Uses { bad: Bad }
`);
  const reasons = analysis.counts.handTodo.map((r) => r.reason);
  assert.ok(reasons.includes("type declaration not translated: method signature not translatable"), reasons.join("\n"));
  assert.ok(reasons.includes("type declaration not translated: Bad: method signature not translatable"), reasons.join("\n"));
});

test("a struct type exported by a module binds to an importer: a use line names it when the code mentions it", () => {
  const analysis = analyzeSource(`import type { Shape } from "./shape.ts";
export function label(s: Shape): string {
  return s.name;
}
`, {
    fileName: "demo/label.ts",
    ext: "demo",
    events,
    moduleMode: true,
    moduleName: "label",
    importTarget: (spec) => (spec === "./shape.ts"
      ? { name: "shape", exports: new Map([["Shape", { kind: "type", ty: { kind: "struct", rec: { rust: "Shape", mod: "shape", fields: [{ js: "name", rust: "name", ty: { kind: "str" } }] } } }]]) }
      : undefined),
  });
  const text = emitModule({ ext: "demo", rel: "demo/label.ts", name: "label", analysis });
  assert.match(text, /^use crate::shape::\{Shape\};$/m);
  assert.match(text, /^pub fn label\(s: Shape\) -> String \{$/m);
});

test("extends and readonly: an extended struct's fields come first; a readonly array is a Vec; a clashing member stays TODO", () => {
  const { text } = emit(`export interface Base { id: string; tags?: readonly string[] }
export interface Wide extends Base {
  readonly list: readonly number[];
}
export interface Clash extends Base {
  id: number;
}
`);
  assert.match(text, /^pub struct Wide \{\n    pub id: String,\n    #\[serde\(skip_serializing_if = "Option::is_none"\)\]\n    pub tags: Option<Vec<String>>,\n    pub list: Vec<f64>,\n\}$/m);
  assert.doesNotMatch(text, /pub struct Clash/);
  assert.match(text, /^\/\/ TODO\(port:other\): export interface Clash extends Base \{ /m);
});

test("a local of struct type keeps its type: its fields are read as typed values", () => {
  const { text } = emit(`export interface Shape { name: string }
export function make(): Shape {
  return { name: "a" };
}
export function first(): string {
  const s = make();
  return s.name;
}
`);
  assert.match(text, /^pub fn first\(\) -> String \{$/m);
  assert.match(text, /^    let s = make\(\);$/m);
  assert.match(text, /^    s\.name\.to_string\(\)$/m);
});

test("field names: a leading underscore is kept (no rename when the name is unchanged), a digit gets a prefix and a rename", () => {
  const { text } = emit(`export interface Doc { _meta: string; "2fa": boolean }
`);
  assert.match(text, /^    pub _meta: String,$/m);
  assert.doesNotMatch(text, /rename = "_meta"/);
  assert.match(text, /^    #\[serde\(rename = "2fa"\)\]\n    pub f_2fa: bool,$/m);
});

test("a scalar alias takes the kind of its type: a parameter and a return are String, and the body uses it as one", () => {
  const { text } = emit(`export type Id = string;
export function tag(id: Id, n: number): Id {
  return id;
}
export function count(n: number): number {
  return n;
}
`);
  assert.match(text, /^pub fn tag\(id: String, _n: f64\) -> String \{$/m);
  assert.match(text, /^    id\.to_string\(\)$/m);
  assert.doesNotMatch(text, /pub type/);
});

test("a Record return is a JSON object: json! of the object literal, like an object type literal", () => {
  const { text } = emit(`export function table(n: number): Record<string, number> {
  return { a: n };
}
`);
  assert.match(text, /^pub fn table\(n: f64\) -> serde_json::Value \{$/m);
});
