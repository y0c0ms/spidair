import { test } from "node:test";
import assert from "node:assert/strict";
import { fmtPrice, fmtWindow, modelFooter, modelGroups, type CatalogRegistry } from "./catalog.ts";

// Fake registry: the structure the /model panel reads from Pi's ModelRegistry.
function fakeRegistry(): CatalogRegistry {
  const models = [
    { provider: "openai", id: "gpt-5", name: "GPT 5", reasoning: true, contextWindow: 400_000, cost: { input: 1.25, output: 10 } },
    { provider: "anthropic", id: "claude-opus", name: "Claude Opus", reasoning: true, contextWindow: 1_000_000, cost: { input: 5, output: 25 } },
    { provider: "anthropic", id: "claude-haiku", name: "Claude Haiku", reasoning: false, contextWindow: 200_000, cost: { input: 0, output: 0 } },
    { provider: "local", id: "llama", name: "Llama", reasoning: false, contextWindow: 0, cost: { input: 0, output: 0 } },
  ];
  const names: Record<string, string> = { openai: "OpenAI", anthropic: "Anthropic", local: "Local Ollama" };
  const signedIn = new Set(["anthropic"]);
  return {
    getAll: () => models,
    getProviderDisplayName: (p) => names[p] ?? p,
    getProviderAuthStatus: (p) => ({ configured: signedIn.has(p) }),
  };
}

test("model groups: configured providers first, then by name; models sorted; current model marked", () => {
  const groups = modelGroups(fakeRegistry(), { provider: "anthropic", id: "claude-opus" });
  assert.deepEqual(groups.map((g) => g.label), ["Anthropic", "Local Ollama", "OpenAI"]);
  assert.equal(groups[0].mark, "●");
  assert.equal(groups[2].mark, "○");
  assert.deepEqual(groups[0].rows.map((r) => r.label), ["claude-haiku", "claude-opus"]);
  assert.equal(groups[0].rows[1].mark, "●");
  assert.equal(groups[0].rows[0].mark, " ");
});

test("model rows show context size, thinking support and price when known", () => {
  const groups = modelGroups(fakeRegistry(), undefined);
  const opus = groups[0].rows[1].detail;
  assert.ok(opus.includes("1M ctx"), opus);
  assert.ok(opus.includes("thinking"), opus);
  assert.ok(opus.includes("$5/$25 per 1M"), opus);
  const haiku = groups[0].rows[0].detail;
  assert.ok(haiku.includes("no thinking"), haiku);
  assert.ok(haiku.includes("price unknown"), haiku);
});

test("window and price formatting", () => {
  assert.equal(fmtWindow(0), "? ctx");
  assert.equal(fmtWindow(128_000), "128k ctx");
  assert.equal(fmtWindow(1_000_000), "1M ctx");
  assert.equal(fmtWindow(1_500_000), "1.5M ctx");
  assert.equal(fmtPrice({ input: 0, output: 0 }), "price unknown");
});

test("model footer: id, window, output limit, capabilities and price; vision only when the model takes images", () => {
  const plain = { provider: "p", id: "m", name: "M", reasoning: true, contextWindow: 1_000_000, maxTokens: 128_000, input: ["text"], cost: { input: 2, output: 10 } };
  assert.equal(modelFooter(plain), "m · 1M ctx · 128k out · reasoning · $2/$10 per 1M");
  const vision = { ...plain, reasoning: false, input: ["text", "image"], cost: { input: 0, output: 0 } };
  assert.equal(modelFooter(vision), "m · 1M ctx · 128k out · vision · price unknown");
});

test("model rows carry aligned columns for context, thinking and price", () => {
  const groupsOut = modelGroups(fakeRegistry(), undefined);
  const anthropic = groupsOut.find((g) => g.label === "Anthropic")!;
  const opus = anthropic.rows.find((r) => r.label === "claude-opus")!;
  assert.deepEqual(opus.columns, ["1M ctx", "thinking", "$5/$25 per 1M"]);
  assert.ok(opus.footer?.includes("claude-opus"), opus.footer);
});

test("favourites sort first within their provider and carry the star and footer", () => {
  const favorites = new Set(["anthropic/claude-opus"]);
  const groups = modelGroups(fakeRegistry(), undefined, favorites);
  const anthropic = groups.find((g) => g.label === "Anthropic")!;
  assert.equal(anthropic.rows[0].label, "claude-opus", "the favourite is first even though sorting by id would put haiku first");
  assert.equal(anthropic.rows[0].favorite, true);
  assert.equal(anthropic.rows[1].favorite, false);
  assert.ok(anthropic.rows[0].footer?.includes("★ favorite"), anthropic.rows[0].footer);
});

test("favourites only move rows within their own provider", () => {
  const favorites = new Set(["openai/gpt-5"]);
  const groups = modelGroups(fakeRegistry(), undefined, favorites);
  const anthropic = groups.find((g) => g.label === "Anthropic")!;
  assert.deepEqual(anthropic.rows.map((r) => r.label), ["claude-haiku", "claude-opus"]);
});
