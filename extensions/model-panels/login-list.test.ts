import { test } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { ADD_PROVIDER_HELP, baseLoginGroups, entryHelp, isSignedIn, loadBaseProviders, parseBaseProviders, type BaseProvider } from "./login-list.ts";

const FILE = fileURLToPath(new URL("../../config/login-providers.json", import.meta.url));

const noEnv = {};

test("the repo's base list has the nine entries, in the owner's order", () => {
  const entries = loadBaseProviders(FILE);
  assert.deepEqual(entries.map((e) => e.label), [
    "Anthropic",
    "Anthropic API",
    "OpenAI",
    "OpenCode Go",
    "llama-swap (local)",
    "Gemini",
    "Devin",
    "OmniRoute",
    "OpenRouter",
  ]);
});

test("each entry maps to a Pi built-in provider and method, or says it cannot", () => {
  const byLabel = Object.fromEntries(loadBaseProviders(FILE).map((e) => [e.label, e]));
  assert.deepEqual([byLabel.Anthropic.piProvider, byLabel.Anthropic.method, byLabel.Anthropic.env], ["anthropic", "oauth", null]);
  assert.deepEqual([byLabel["Anthropic API"].piProvider, byLabel["Anthropic API"].method, byLabel["Anthropic API"].env], ["anthropic", "api_key", "ANTHROPIC_API_KEY"]);
  assert.deepEqual([byLabel.OpenAI.piProvider, byLabel.OpenAI.env], ["openai", "OPENAI_API_KEY"]);
  assert.deepEqual([byLabel["OpenCode Go"].piProvider, byLabel["OpenCode Go"].env], ["opencode-go", "OPENCODE_API_KEY"]);
  assert.deepEqual([byLabel.Gemini.piProvider, byLabel.Gemini.env], ["google", "GEMINI_API_KEY"]);
  assert.deepEqual([byLabel.OpenRouter.piProvider, byLabel.OpenRouter.env], ["openrouter", "OPENROUTER_API_KEY"]);
  assert.equal(byLabel["llama-swap (local)"].method, "llama-swap");
  assert.equal(byLabel.Devin.method, "unsupported");
  assert.equal(byLabel.Devin.piProvider, null);
});

test("validation: a bad method, a missing label or a missing piProvider fails loudly", () => {
  assert.throws(() => parseBaseProviders({ providers: [{ label: "X", piProvider: "x", method: "magic" }] }), /method/);
  assert.throws(() => parseBaseProviders({ providers: [{ piProvider: "x", method: "api_key" }] }), /label/);
  assert.throws(() => parseBaseProviders({ providers: [{ label: "X", method: "api_key" }] }), /piProvider/);
  assert.throws(() => parseBaseProviders({ providers: "nope" }), /array/);
  assert.throws(() => parseBaseProviders(null), /array/);
});

test("validation: an entry with null piProvider and method unsupported is valid", () => {
  const [entry] = parseBaseProviders({ providers: [{ label: "Later", piProvider: null, method: "unsupported" }] });
  assert.equal(entry.method, "unsupported");
  assert.equal(entry.env, null);
  assert.equal(entry.note, "");
});

const oauth: BaseProvider = { label: "A", piProvider: "anthropic", method: "oauth", env: null, note: "" };
const key: BaseProvider = { label: "K", piProvider: "openai", method: "api_key", env: "OPENAI_API_KEY", note: "" };

test("signed-in marker: an env var that is set, or a stored credential; never the value", () => {
  assert.equal(isSignedIn(key, { env: { OPENAI_API_KEY: "sk-test" }, savedLlamaSwap: false }), true);
  assert.equal(isSignedIn(key, { env: { OPENAI_API_KEY: "" }, savedLlamaSwap: false }), false, "an empty variable is not set");
  assert.equal(isSignedIn(key, { env: noEnv, savedLlamaSwap: false }), false);
  assert.equal(isSignedIn(oauth, { env: noEnv, status: { configured: true, source: "stored" }, savedLlamaSwap: false }), true);
  assert.equal(isSignedIn(oauth, { env: noEnv, status: { configured: true, source: "environment" }, savedLlamaSwap: false }), false);
  assert.equal(isSignedIn(oauth, { env: noEnv, status: { configured: false }, savedLlamaSwap: false }), false);
});

test("signed-in marker: llama-swap follows the saved URL, Devin is never signed in", () => {
  const llama: BaseProvider = { label: "L", piProvider: "llama-swap", method: "llama-swap", env: null, note: "" };
  assert.equal(isSignedIn(llama, { env: noEnv, savedLlamaSwap: true }), true);
  assert.equal(isSignedIn(llama, { env: noEnv, savedLlamaSwap: false }), false);
  const devin: BaseProvider = { label: "D", piProvider: null, method: "unsupported", env: null, note: "" };
  assert.equal(isSignedIn(devin, { env: { DEVIN_API_KEY: "x" }, savedLlamaSwap: false }), false);
});

test("help: an api key entry names its env var, llama-swap lists the custom setup steps", () => {
  const keyHelp = entryHelp(key);
  assert.ok(keyHelp.some((l) => l.includes("OPENAI_API_KEY")), keyHelp.join("|"));
  const llamaHelp = entryHelp({ label: "L", piProvider: "llama-swap", method: "llama-swap", env: null, note: "" });
  assert.equal(llamaHelp[0], "Custom setup, step by step:");
  assert.ok(llamaHelp.some((l) => l.includes("GET /v1/models")), llamaHelp.join("|"));
});

test("groups: every entry in file order, one action row each, then the add entry with its help", () => {
  const entries = loadBaseProviders(FILE);
  const groups = baseLoginGroups(entries, () => ({ env: noEnv, savedLlamaSwap: false }));
  assert.equal(groups.length, entries.length + 1);
  assert.equal(groups[0].label, "Anthropic");
  assert.equal(groups[0].rows.length, 1);
  assert.equal(groups[0].rows[0].label, "Sign in with your account");
  const devin = groups.find((g) => g.label === "Devin");
  assert.equal(devin?.rows.length, 0, "Devin has no sign-in action");
  const add = groups.at(-1);
  assert.equal(add?.label, "+ Add another provider");
  assert.deepEqual(add?.help, ADD_PROVIDER_HELP);
  assert.deepEqual(add?.rows, []);
});

test("groups: the signed-in marker per entry comes from the input, not from the order", () => {
  const entries = loadBaseProviders(FILE);
  const groups = baseLoginGroups(entries, (entry) => ({
    env: { OPENAI_API_KEY: "set" },
    savedLlamaSwap: entry.method === "llama-swap",
  }));
  assert.equal(groups.find((g) => g.label === "OpenAI")?.mark, "●");
  assert.equal(groups.find((g) => g.label === "Gemini")?.mark, "○");
  assert.equal(groups.find((g) => g.label === "llama-swap (local)")?.mark, "●");
});

test("the add help tells the user where to add a provider and never to put a key in a file", () => {
  const text = ADD_PROVIDER_HELP.join("\n");
  assert.ok(text.includes("config/login-providers.json"));
  assert.ok(text.includes("config/model-profiles.json"));
  assert.ok(text.includes("~/.config/spidair/agent"));
  assert.ok(text.includes("Never put a key"));
});
