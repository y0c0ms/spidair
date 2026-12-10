import { test } from "node:test";
import assert from "node:assert/strict";
import { parseConfig } from "../node-guard/guard.ts";
import { gateSubagentInput, requestedTargets, type GateEnv } from "./gpu-gate.ts";

// The bundled node-guard config, as the gate reads it.
const cfg = parseConfig({
  nodes: { workstation: { url: "http://198.51.100.3:11435", localProviders: ["llama-swap"] } },
  models: {
    "qwen3.8-27b": { vramMiB: 14000 },
    "qwen3.6-35b-fast": { vramMiB: 14500 },
    "tiny-helper": { vramMiB: 1000 },
  },
});

function env(loaded: string[], extra: Partial<GateEnv> = {}): GateEnv & { calls: string[] } {
  const calls: string[] = [];
  return {
    cfg,
    agentModels: {},
    loadedOn: async (node: string) => {
      calls.push(node);
      return loaded;
    },
    calls,
    ...extra,
  };
}

test("requestedTargets reads the top-level call, tasks, chain steps and parallel groups", () => {
  assert.deepEqual(requestedTargets({ agent: "scout", task: "x", model: "a/b" }), [{ agent: "scout", model: "a/b" }]);
  const targets = requestedTargets({
    tasks: [{ agent: "worker", model: "llama-swap/one" }],
    chain: [{ agent: "scout", task: "t" }, { parallel: [{ agent: "reviewer", model: "llama-swap/two" }, { agent: "oracle" }] }],
  });
  assert.deepEqual(targets.map((t) => t.model), [undefined, "llama-swap/one", undefined, "llama-swap/two", undefined]);
  assert.deepEqual(requestedTargets(undefined), []);
});

test("a cloud model always passes, and the loaded state is not read", async () => {
  const e = env(["qwen3.8-27b"]);
  assert.equal(await gateSubagentInput({ agent: "scout", model: "anthropic/claude-sonnet-5-5" }, e), undefined);
  assert.equal(await gateSubagentInput({ agent: "scout", model: "omniroute/ds41" }, e), undefined);
  assert.deepEqual(e.calls, []);
});

test("the same local model as the loaded one passes", async () => {
  const e = env(["qwen3.8-27b"]);
  assert.equal(await gateSubagentInput({ agent: "scout", model: "llama-swap/qwen3.8-27b" }, e), undefined);
  assert.equal(await gateSubagentInput({ agent: "scout", model: "llama-swap/qwen3.8-27b:high" }, e), undefined, "a thinking suffix is not part of the id");
});

test("a different heavy local model beside the loaded one is blocked, with the loaded model named", async () => {
  const reason = await gateSubagentInput({ agent: "scout", model: "llama-swap/qwen3.6-35b-fast" }, env(["qwen3.8-27b"]));
  assert.ok(reason, "blocked");
  assert.match(reason, /qwen3\.6-35b-fast is a heavy local model/);
  assert.match(reason, /qwen3\.8-27b is already loaded on workstation/);
});

test("nothing loaded: the first heavy model may start", async () => {
  assert.equal(await gateSubagentInput({ agent: "scout", model: "llama-swap/qwen3.8-27b" }, env([])), undefined);
});

test("two models already loaded: any heavy child is blocked, even the loaded one", async () => {
  const reason = await gateSubagentInput({ model: "llama-swap/qwen3.8-27b" }, env(["qwen3.8-27b", "qwen3.6-35b-fast"]));
  assert.ok(reason);
});

test("a light local model (under 4 GiB) is not a heavy model and passes beside the loaded one", async () => {
  assert.equal(await gateSubagentInput({ model: "llama-swap/tiny-helper" }, env(["qwen3.8-27b"])), undefined);
});

test("a local model the config does not size is heavy, so it is blocked beside a loaded one", async () => {
  const reason = await gateSubagentInput({ model: "llama-swap/unknown-7b" }, env(["qwen3.8-27b"]));
  assert.ok(reason, "fail closed for unknown sizes");
});

test("tasks[] and parallel chain groups are checked, not only the top-level model", async () => {
  const fromTasks = await gateSubagentInput({ tasks: [{ agent: "scout", task: "a" }, { agent: "worker", task: "b", model: "llama-swap/qwen3.6-35b-fast" }] }, env(["qwen3.8-27b"]));
  assert.ok(fromTasks, "tasks[] item blocked");
  const fromChain = await gateSubagentInput({ chain: [{ parallel: [{ agent: "reviewer", task: "a", model: "llama-swap/qwen3.6-35b-fast" }] }] }, env(["qwen3.8-27b"]));
  assert.ok(fromChain, "parallel chain child blocked");
});

test("a child with no model inherits the parent's model, so it passes", async () => {
  assert.equal(await gateSubagentInput({ agent: "scout", task: "x" }, env(["qwen3.8-27b"])), undefined);
});

test("the agent's model override and subagents.defaultModel count when the call names none", async () => {
  const override = await gateSubagentInput({ agent: "worker" }, env(["qwen3.8-27b"], { agentModels: { worker: "llama-swap/qwen3.6-35b-fast" } }));
  assert.ok(override, "agent override blocked");
  const dflt = await gateSubagentInput({ task: "x" }, env(["qwen3.8-27b"], { defaultModel: "llama-swap/qwen3.6-35b-fast" }));
  assert.ok(dflt, "default model blocked");
  const inherit = await gateSubagentInput({ model: "inherit" }, env(["qwen3.8-27b"], { defaultModel: "llama-swap/qwen3.6-35b-fast" }));
  assert.equal(inherit, undefined, "inherit means the parent's model");
});

test("a workflow script is blocked: its models cannot be seen", async () => {
  const reason = await gateSubagentInput({ workflow: "return runs.run('a', { agent: 'scout', model: 'llama-swap/x' })" }, env([]));
  assert.match(reason ?? "", /workflow scripts are off/);
});

test("when the loaded state cannot be read the error reaches the caller, which fails closed", async () => {
  const e = env([], { loadedOn: async () => { throw new Error("connect ECONNREFUSED"); } });
  await assert.rejects(gateSubagentInput({ model: "llama-swap/qwen3.6-35b-fast" }, e), /ECONNREFUSED/);
});

test("each node is read once per call", async () => {
  const e = env(["qwen3.8-27b"]);
  await gateSubagentInput({ tasks: [{ model: "llama-swap/qwen3.6-35b-fast" }, { model: "llama-swap/qwen3.6-35b-fast" }] }, e);
  assert.deepEqual(e.calls, ["workstation"]);
});
