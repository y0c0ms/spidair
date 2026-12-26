import { test } from "node:test";
import assert from "node:assert/strict";
import { decide, fmtSeconds, nodeForProvider, parseConfig } from "./guard.ts";

test("parseConfig keeps well-formed nodes and models and drops bad ones", () => {
  const cfg = parseConfig({
    nodes: {
      ws: { url: "http://198.51.100.3:11435/", localProviders: ["llama-swap", 7], vramUsedPath: "/u", vramTotalPath: "/t" },
      broken: { localProviders: ["x"] },
    },
    models: { qwen: { vramMiB: 9000, loadSeconds: 20 }, gemma: { vramMiB: -1 } },
  });
  assert.deepEqual(cfg.nodes, {
    ws: { url: "http://198.51.100.3:11435", localProviders: ["llama-swap"], vramUsedPath: "/u", vramTotalPath: "/t" },
  });
  assert.deepEqual(cfg.models, {
    qwen: { vramMiB: 9000, loadSeconds: 20 },
    gemma: { vramMiB: undefined, loadSeconds: undefined },
  });
});

test("parseConfig tolerates a missing or non-object config", () => {
  assert.deepEqual(parseConfig(undefined), { nodes: {}, models: {} });
  assert.deepEqual(parseConfig({ nodes: [], models: "x" }), { nodes: {}, models: {} });
});

test("nodeForProvider finds the node that lists the provider", () => {
  const cfg = parseConfig({ nodes: { ws: { url: "http://a", localProviders: ["llama-swap"] } } });
  assert.equal(nodeForProvider(cfg, "llama-swap")?.[0], "ws");
  assert.equal(nodeForProvider(cfg, "openai"), undefined);
});

test("decide: target already ready means no action", () => {
  const d = decide({ running: [{ model: "qwen", state: "ready" }], target: "qwen", models: {} });
  assert.deepEqual(d, { kind: "ready" });
});

test("decide: nothing running means a plain load", () => {
  assert.deepEqual(decide({ running: [], target: "qwen", models: {} }), { kind: "load" });
});

test("decide: target starting elsewhere means loading", () => {
  const d = decide({ running: [{ model: "qwen", state: "starting" }], target: "qwen", models: {} });
  assert.deepEqual(d, { kind: "loading" });
});

test("decide: a different ready model means swap, with the others listed", () => {
  const others = [{ model: "gemma", state: "ready", ttl: 300 }];
  assert.deepEqual(decide({ running: others, target: "qwen", models: {} }), { kind: "swap", others });
});

test("decide: stopping models are ignored", () => {
  assert.deepEqual(decide({ running: [{ model: "gemma", state: "stopping" }], target: "qwen", models: {} }), {
    kind: "load",
  });
});

test("decide: no VRAM refusal: a load is allowed even when the estimate says it is short", () => {
  const d = decide({
    running: [],
    target: "qwen",
    vram: { usedMiB: 15360, totalMiB: 16384 },
    models: { qwen: { vramMiB: 2048 } },
  });
  assert.equal(d.kind, "load");
});

test("decide: the planned unload counts toward free VRAM", () => {
  const d = decide({
    running: [{ model: "gemma", state: "ready" }],
    target: "qwen",
    vram: { usedMiB: 15360, totalMiB: 16384 },
    models: { qwen: { vramMiB: 2048 }, gemma: { vramMiB: 12000 } },
  });
  assert.equal(d.kind, "swap");
});

test("decide: a running model is swapped out even when its size is unknown", () => {
  const d = decide({
    running: [{ model: "gemma", state: "ready" }],
    target: "qwen",
    vram: { usedMiB: 15360, totalMiB: 16384 },
    models: { qwen: { vramMiB: 2048 } },
  });
  assert.equal(d.kind, "swap");
});

test("decide: no VRAM check without a vramMiB for the target or a reading", () => {
  assert.deepEqual(decide({ running: [], target: "qwen", vram: { usedMiB: 16000, totalMiB: 16384 }, models: {} }), {
    kind: "load",
  });
  assert.deepEqual(decide({ running: [], target: "qwen", models: { qwen: { vramMiB: 99999 } } }), { kind: "load" });
});

test("decide: a target that is already loading is not refused on VRAM", () => {
  const d = decide({
    running: [{ model: "qwen", state: "starting" }],
    target: "qwen",
    vram: { usedMiB: 16000, totalMiB: 16384 },
    models: { qwen: { vramMiB: 9000 } },
  });
  assert.deepEqual(d, { kind: "loading" });
});

test("fmtSeconds formats seconds and minutes", () => {
  assert.equal(fmtSeconds(0.4), "0s");
  assert.equal(fmtSeconds(45), "45s");
  assert.equal(fmtSeconds(120), "2m");
  assert.equal(fmtSeconds(125), "2m 5s");
});
