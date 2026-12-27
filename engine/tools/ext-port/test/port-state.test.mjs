// Tests for port-analyze.mjs state, effect and command mapping (port-state.mjs). The fixtures are in test/fixtures/port-state.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { port } from "../port.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const fixtures = join(here, "fixtures", "port-state");

/** Ports one fixture into a temp directory; returns {report, lib}. */
function portFixture(name) {
  const out = mkdtempSync(join(tmpdir(), "port-state-"));
  try {
    const report = port({ extDir: join(fixtures, name), outDir: out, scenariosDir: join(out, "none") });
    const lib = readFileSync(join(out, "src/lib.rs"), "utf8");
    return { report, lib };
  } finally {
    rmSync(out, { recursive: true, force: true });
  }
}

test("Map, number and array state become struct fields; their operations and effects are translated", () => {
  const { report, lib } = portFixture("counter");
  assert.equal(report.stateFields, 3);
  assert.match(lib, /seen: HashMap<String, f64>,/);
  assert.match(lib, /hits: f64,/);
  assert.match(lib, /log: Vec<String>,/);
  assert.match(lib, /self\.hits \+= 1\.0;/);
  assert.match(lib, /self\.seen\.insert\("last"\.to_string\(\), self\.hits\);/);
  assert.match(lib, /self\.seen\.remove\("last"\);/);
  assert.match(lib, /self\.seen\.contains_key\("last"\) && \(self\.hits > 1\.0\)/);
  assert.match(lib, /self\.log\.push\("input"\.to_string\(\)\);/);
  assert.match(lib, /Effect::SendMessage \{ text: "again"\.to_string\(\), trigger_turn: false \}/);
});

test("unsupported calls record the replay detail and count separately from mapped effects", () => {
  const { report, lib } = portFixture("counter");
  assert.deepEqual(report.unsupportedDetails, { "pi.events.on": 1 });
  assert.equal(report.effectsUnsupported, 1);
  assert.match(lib, /Effect::Unsupported \{ detail: "pi\.events\.on"\.to_string\(\) \}/);
  assert.equal(report.effectsMapped, 1);
});

test("a bool state guard around pi.sendMessage is translated with the field", () => {
  const { report, lib } = portFixture("guard");
  assert.equal(report.stateFields, 1);
  assert.match(lib, /active: bool,/);
  assert.match(lib, /self\.active = true;/);
  assert.match(lib, /if self\.active \{\n\s+cx\.effects\.push\(Effect::SendMessage \{ text: "settled"\.to_string\(\), trigger_turn: true \}\);/);
  assert.deepEqual(report.safetyItems, []);
});

test("a tool_call block whose guard cannot be translated fails closed and is listed as a safety item", () => {
  const { report, lib } = portFixture("block");
  assert.equal(report.safetyItems.length, 1);
  assert.equal(report.safetyItems[0].event, "tool_call");
  assert.match(lib, /"reason": "ext-port: untranslated guard in block"/);
  assert.match(lib, /\/\/ TODO\(port:[a-z-]+\): fail-closed/);
  assert.doesNotMatch(lib, /Value::Null\n\s*\}\n\s*\n\/\/\/ Runs/);
});

test("a command registration becomes a load effect and a command handler dispatched by name", () => {
  const { report, lib } = portFixture("command");
  assert.deepEqual(report.commands, ["stats"]);
  assert.match(lib, /Effect::RegisterCommand \{ name: "stats"\.to_string\(\) \}/);
  assert.match(lib, /"stats" => self\.command_0\(args, cx\),/);
  assert.match(lib, /self\.runs \+= 1\.0;/);
  assert.match(lib, /Effect::Notify \{ level: "info"\.to_string\(\), message: "runs"\.to_string\(\) \}/);
});

test("a field written by untranslated code is unavailable, so guards that read it stay TODO", () => {
  const { report, lib } = portFixture("unchanged");
  assert.equal(report.stateFields, 0);
  assert.doesNotMatch(lib, /if self\.n/);
  assert.match(lib, /\/\/ TODO\(port:[a-z-]+\): if \(n > 0\)/);
});

test("report carries the TODO percentage and grouped reasons", () => {
  const { report } = portFixture("unchanged");
  // Six placeholder lines (3, 5, 8 and the helper on 11 to 13) of the 14 lines of the file.
  assert.equal(report.todoLines, 6);
  assert.equal(report.todoCount, 6);
  assert.equal(report.todoPercent, 42.9);
  // The reason with the most lines is first; each says where.
  assert.deepEqual(report.handTodo.map((r) => [r.statements, r.lines, r.at]), [[1, 3, [11]], [1, 1, [3]], [1, 1, [5]], [1, 1, [8]]]);
  assert.equal(report.handTodo[3].reason, "reads untranslated state or binding: n");
});
