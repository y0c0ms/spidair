// Tests for the part 2 translations of port-analyze.mjs (control flow, helpers, dialogs, host reads).
// The fixtures are in test/fixtures/port-flow. The assertions read the generated src/lib.rs and report.json.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { port } from "../port.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const fixtures = join(here, "fixtures", "port-flow");

/** Ports one fixture into a temp directory; returns {report, lib}. */
function portFixture(name) {
  const out = mkdtempSync(join(tmpdir(), "port-flow-"));
  try {
    const report = port({ extDir: join(fixtures, name), outDir: out, scenariosDir: join(out, "none") });
    const lib = readFileSync(join(out, "src/lib.rs"), "utf8");
    return { report, lib };
  } finally {
    rmSync(out, { recursive: true, force: true });
  }
}

/** The TODO(port) lines of the generated source (comments that start with the marker). */
const todoLines = (lib) => lib.split("\n").filter((l) => /^\s*\/\/ TODO\(port:[a-z-]+\):/.test(l));

test("the flow fixture translates ternary, template, loops, switch, optional chaining, ?? and try with no TODO", () => {
  const { report, lib } = portFixture("flow");
  assert.deepEqual(todoLines(lib), []);
  assert.equal(report.todoLines, 0);
  assert.equal(report.stateFields, 3);
  // ternary as an if expression, template literal as format!
  assert.match(lib, /\(if count > 3\.0 \{ "many"\.to_string\(\) \} else \{ "few"\.to_string\(\) \}\)/);
  assert.match(lib, /format!\("\{tag\}:\{\}", self\.label\(self\.hits\)\)/);
  // for-of over a field array (cloned for the body), break and continue
  assert.match(lib, /for s in self\.seen\.clone\(\) \{/);
  assert.match(lib, /if s == "stop" \{\n\s+break;/);
  assert.match(lib, /if s == "skip" \{\n\s+continue;/);
  // while over a numeric field
  assert.match(lib, /while self\.budget < 3\.0 \{/);
  // switch on a string as a match, with the default arm
  assert.match(lib, /match &\*tag \{\n\s+"a" => \{/);
  assert.match(lib, /_ => \{/);
  // optional chaining on the payload, ?? as a match on Null
  assert.match(lib, /event\.payload\["message"\]\)\["role"\]/);
  assert.match(lib, /Value::Null => serde_json::json!\("unknown"\), other => other/);
  // array some, typeof on a payload value, Math.floor
  assert.match(lib, /self\.seen\.iter\(\)\.any\(\|s\| s == "stop"\)/);
  assert.match(lib, /\(event\.payload\["text"\]\)\.is_string\(\)/);
  assert.match(lib, /f64::floor\(n \/ 2\.0\)/);
  // try/catch: the translated body is plain statements, the catch is kept as comments
  assert.match(lib, /\{\n\s+self\.seen\.push\("input"\.to_string\(\)\);/);
  assert.match(lib, /\/\/ catch: not reached, the translated try body has no throw path:/);
  // optional chaining on ctx: ctx?.ui?.notify is the notify effect
  assert.match(lib, /Effect::Notify \{ level: "warning"\.to_string\(\), message: format!\("over \{\}", self\.hits\) \}/);
});

test("module and factory helpers become methods; a helper that writes state takes &mut self and is called with hoisted args", () => {
  const { lib } = portFixture("flow");
  assert.match(lib, /fn label\(&mut self, count: f64\) -> String \{/);
  assert.match(lib, /fn half\(&mut self, n: f64\) -> f64 \{/);
  assert.match(lib, /fn bump\(&mut self, by: f64, cx: &mut Cx<'_>\) \{/);
  assert.match(lib, /self\.hits \+= by;/);
  // an argument that reads self is bound first (two borrows of self are not allowed)
  assert.match(lib, /\{ let call_arg0 = self\.half\(self\.hits\); self\.bump\(call_arg0, cx\) \}/);
  // a helper reached from handlers is not marked dead_code
  assert.doesNotMatch(lib, /#\[allow\(dead_code, reason = "translated helper not reached from translated code yet"\)\]\n\s+fn label/);
});

test("a tool_call guard that calls an untranslated helper fails closed", () => {
  const { report, lib } = portFixture("gate");
  assert.equal(report.safetyItems.length, 1);
  assert.equal(report.safetyItems[0].event, "tool_call");
  assert.match(lib, /"reason": "ext-port: untranslated guard in gate"/);
  assert.match(lib, /\/\/ TODO\(port:[a-z-]+\): fail-closed/);
  // the helper returns an object: it is not translated, so its declaration stays TODO and is not emitted
  assert.doesNotMatch(lib, /fn check\(/);
  assert.ok(report.handTodo.some((h) => /helper not translated: return type not translatable/.test(h.reason)));
});

test("a recursive helper is not translated, and its recursive call stays TODO", () => {
  const { report, lib } = portFixture("recur");
  assert.doesNotMatch(lib, /fn countdown\(/);
  assert.match(lib, /\/\/ TODO\(port:[a-z-]+\): return countdown\(n - 1\);/);
  assert.ok(report.handTodo.some((h) => /helper not translated/.test(h.reason)));
});

test("host reads and dialogs are named in handTodo with their line numbers", () => {
  const { report, lib } = portFixture("reads");
  const isIdle = report.handTodo.find((h) => h.reason === "host API read: ctx.isIdle");
  assert.ok(isIdle, "ctx.isIdle is listed");
  assert.deepEqual(isIdle.at, [5]);
  const dialog = report.handTodo.find((h) => /^dialog: ctx\.ui\.confirm/.test(h.reason));
  assert.ok(dialog, "the awaited confirm dialog is listed");
  assert.deepEqual(dialog.at, [8]);
  // the awaited dialog is an exit: the statements after it stay TODO
  assert.match(lib, /\/\/ TODO\(port:[a-z-]+\): if \(ok\) \{/);
  // the branch of an if that reads a host API is untranslated with the if
  assert.match(lib, /\/\/ TODO\(port:[a-z-]+\): if \(ctx\.isIdle\(\)\) \{/);
  assert.match(lib, /\/\/ TODO\(port:[a-z-]+\): pi\.sendUserMessage\("next"\);/);
});
