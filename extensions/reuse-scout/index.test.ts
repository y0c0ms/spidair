// The reuse_scout tool registration: the name, the parameter schema, and execute on the paths that never touch the
// network (no parts, and more than 6 parts). A fake pi captures the registered tool.
import { test } from "node:test";
import assert from "node:assert/strict";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import reuseScout from "./index.ts";

function captureTool() {
  const tools: any[] = [];
  const fakePi = { registerTool: (t: any) => tools.push(t) } as unknown as ExtensionAPI;
  reuseScout(fakePi);
  assert.equal(tools.length, 1);
  return tools[0];
}

test("registers reuse_scout with the label, the prompt snippet and the parameters", () => {
  const tool = captureTool();
  assert.equal(tool.name, "reuse_scout");
  assert.equal(tool.label, "Reuse scout");
  assert.equal(tool.promptSnippet, "Check public code before writing or adding a dependency (BORROW/KITBASH/WRITE per part)");
  assert.match(tool.description, /BORROW/);
  assert.match(tool.description, /KITBASH/);
  assert.match(tool.description, /WRITE/);
  assert.deepEqual(Object.keys(tool.parameters.properties).sort(), ["goal", "license_policy", "parts", "stack"]);
  assert.deepEqual(tool.parameters.required, ["goal", "stack"]);
  assert.equal(tool.parameters.properties.parts.minItems, 3);
  assert.equal(tool.parameters.properties.parts.maxItems, 6);
});

test("execute without parts returns the split instruction as text, with no network", async () => {
  const tool = captureTool();
  const res = await tool.execute("id-1", { goal: "fuzzy text find", stack: "rust" }, undefined);
  assert.equal(res.content.length, 1);
  assert.equal(res.content[0].type, "text");
  assert.match(res.content[0].text, /Split this goal into 3 to 6 parts/);
  assert.deepEqual(res.details, {});
});

test("execute with 7 parts returns the one-line limit error", async () => {
  const tool = captureTool();
  const parts = Array.from({ length: 7 }, (_, i) => ({ name: `p${i}`, role: "does one thing" }));
  const res = await tool.execute("id-2", { goal: "g", stack: "node", parts }, undefined);
  assert.equal(res.content[0].type, "text");
  assert.match(res.content[0].text, /at most 6 parts \(got 7\)/);
});
