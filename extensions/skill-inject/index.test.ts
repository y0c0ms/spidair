import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { collectRows, type SettingRow } from "../_shared/settings-page.ts";
import { MAX_CHARS } from "./match.ts";
import { ENTRY, install, SEARCH_TOOL } from "./index.ts";

const HERE = dirname(fileURLToPath(import.meta.url));
const SKILLS = join(HERE, "..", "..", "skills-homelab");

// A skill as Pi lists it: the description comes from the shipped SKILL.md frontmatter.
function skill(dir: string, extra: Record<string, unknown> = {}) {
  const filePath = join(SKILLS, dir, "SKILL.md");
  const description = readFileSync(filePath, "utf8").match(/^description:\s*"?(.*?)"?$/m)?.[1] ?? "";
  return { name: dir, description, filePath, disableModelInvocation: false, ...extra };
}

function fakePi() {
  const handlers = new Map<string, ((event: unknown, ctx: unknown) => unknown)[]>();
  const tools: { name: string; execute: (id: string, params: { query: string }) => Promise<{ content: { text: string }[] }> }[] = [];
  const api = {
    on(name: string, fn: (event: unknown, ctx: unknown) => unknown) {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
    registerTool(def: (typeof tools)[number]) {
      tools.push(def);
    },
  };
  return {
    pi: api as unknown as ExtensionAPI,
    tools,
    handlers,
    fire(name: string, event: unknown, ctx: unknown = ctxWith([])): unknown[] {
      return (handlers.get(name) ?? []).map((fn) => fn(event, ctx));
    },
    rows(): SettingRow[] {
      return collectRows();
    },
  };
}

// A stand-in for ctx.sessionManager with the given active entries.
function ctxWith(entries: unknown[]) {
  return { sessionManager: { buildContextEntries: () => entries } };
}

function withConfig(json: string): void {
  const dir = mkdtempSync(join(tmpdir(), "skill-inject-"));
  const path = join(dir, "config.json");
  writeFileSync(path, json);
  process.env.SPIDAIR_CONFIG = path;
}

function turn(prompt: string, skills: unknown[]) {
  return { messageType: "user", prompt, systemPromptOptions: { skills } };
}

// Mechanics input: a fixture skill with a triggers line, so the prompt clears the threshold. It tests injection, not recall.
const FIXTURE = mkdtempSync(join(tmpdir(), "skill-fixture-"));
mkdirSync(join(FIXTURE, "cluster-fixture"));
writeFileSync(join(FIXTURE, "cluster-fixture", "SKILL.md"), "---\nname: cluster-fixture\ndescription: Reach cluster nodes with kubectl, SSH, sudo and k3s API tokens.\ntriggers: [\"kubectl\", \"k3s api\"]\n---\nFixture body line.\n");
const fixture = () => ({ name: "cluster-fixture", description: "Reach cluster nodes with kubectl, SSH, sudo and k3s API tokens.", filePath: join(FIXTURE, "cluster-fixture", "SKILL.md"), disableModelInvocation: false });
const CLUSTER_PROMPT = "Reach cluster nodes with kubectl, SSH, sudo and k3s API tokens.";
// The fixture among the eight shipped skills. BM25 idf depends on corpus size, so a one-skill roster never reaches 8.
const roster = () => [fixture(), ...readdirSync(SKILLS).map((dir) => skill(dir))];

test("the system prompt loses the skill listing on every turn", () => {
  withConfig('{"skillInject":{"enabled":true}}');
  const f = fakePi();
  install(f.pi, {});
  f.fire("session_start", {});
  const event = turn("Refactor the parser function.", roster());
  f.fire("before_agent_start", event);
  assert.deepEqual(event.systemPromptOptions.skills, []);
});

test("a matching prompt gets the top skill body as one message after the prompt", () => {
  withConfig('{"skillInject":{"enabled":true}}');
  const f = fakePi();
  install(f.pi, {});
  f.fire("session_start", {});
  const event = turn(CLUSTER_PROMPT, roster());
  const [result] = f.fire("before_agent_start", event) as { message: { customType: string; content: string; display: boolean; details: { skill: string } } }[];
  assert.equal(result.message.customType, ENTRY);
  assert.equal(result.message.display, false);
  assert.equal(result.message.details.skill, "cluster-fixture");
  assert.match(result.message.content, /File: .*cluster-fixture[\\/]SKILL\.md/);
  assert.ok(result.message.content.length <= MAX_CHARS);
});

test("the same skill is not injected twice in one context", () => {
  withConfig('{"skillInject":{"enabled":true}}');
  const f = fakePi();
  install(f.pi, {});
  f.fire("session_start", {});
  const first = f.fire("before_agent_start", turn(CLUSTER_PROMPT, roster())) as { message?: unknown }[];
  assert.ok(first[0]?.message);
  const earlier = { type: "custom_message", customType: ENTRY, details: { skill: "cluster-fixture" } };
  const second = f.fire("before_agent_start", turn(CLUSTER_PROMPT, roster()), ctxWith([earlier])) as (undefined | { message?: unknown })[];
  assert.equal(second[0], undefined);
});

test("a prompt below the threshold injects nothing", () => {
  withConfig('{"skillInject":{"enabled":true}}');
  const f = fakePi();
  install(f.pi, {});
  f.fire("session_start", {});
  const [result] = f.fire("before_agent_start", turn("Refactor the parser function to remove the duplicated branch.", [skill("cluster-access"), skill("crypto-policy")])) as (undefined | object)[];
  assert.equal(result, undefined);
});

test("a custom run injects nothing but still clears the listing", () => {
  withConfig('{"skillInject":{"enabled":true}}');
  const f = fakePi();
  install(f.pi, {});
  f.fire("session_start", {});
  const event = { messageType: "custom", message: { content: "x" }, systemPromptOptions: { skills: [fixture()] } };
  const [result] = f.fire("before_agent_start", event) as (undefined | object)[];
  assert.equal(result, undefined);
  assert.deepEqual(event.systemPromptOptions.skills, []);
});

test("skills with disable-model-invocation are never injected", () => {
  withConfig('{"skillInject":{"enabled":true}}');
  const f = fakePi();
  install(f.pi, {});
  f.fire("session_start", {});
  const hidden = { ...fixture(), disableModelInvocation: true };
  const [result] = f.fire("before_agent_start", turn(CLUSTER_PROMPT, [hidden, ...readdirSync(SKILLS).map((dir) => skill(dir))])) as ({ message: { details: { skill: string } } } | undefined)[];
  assert.notEqual(result?.message.details.skill, "cluster-fixture");
});

test("skill_search is declared only when at least one skill exists", () => {
  withConfig('{"skillInject":{"enabled":true}}');
  const none = fakePi();
  install(none.pi, {});
  none.fire("session_start", {});
  none.fire("before_agent_start", turn("Hello.", []));
  assert.deepEqual(none.tools, []);

  const some = fakePi();
  install(some.pi, {});
  some.fire("session_start", {});
  some.fire("before_agent_start", turn("Hello.", [skill("cluster-access")]));
  assert.deepEqual(some.tools.map((t) => t.name), [SEARCH_TOOL]);
});

test("skill_search returns the best match and the other close names", async () => {
  withConfig('{"skillInject":{"enabled":true}}');
  const f = fakePi();
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", turn("Hello.", [skill("cluster-access"), skill("crypto-policy")]));
  const result = await f.tools[0].execute("1", { query: "kubectl and the k3s API token" });
  assert.match(result.content[0].text, /matches this request/);
  assert.match(result.content[0].text, /cluster-access/);
});

test("skill_search says so when nothing matches", async () => {
  withConfig('{"skillInject":{"enabled":true}}');
  const f = fakePi();
  install(f.pi, {});
  f.fire("session_start", {});
  f.fire("before_agent_start", turn("Hello.", [skill("cluster-access")]));
  const result = await f.tools[0].execute("1", { query: "zebra stripes" });
  assert.equal(result.content[0].text, "No installed skill matches this query.");
});

test("headless registers nothing", () => {
  withConfig('{"skillInject":{"enabled":true}}');
  const f = fakePi();
  install(f.pi, { SPIDAIR_PROFILE: "headless" });
  assert.equal(f.handlers.size, 0);
  assert.equal(f.tools.length, 0);
});

test("off by default: no listing change and no injection when no config is set", () => {
  withConfig("{}");
  const f = fakePi();
  install(f.pi, {});
  f.fire("session_start", {});
  const event = turn(CLUSTER_PROMPT, roster());
  const [result] = f.fire("before_agent_start", event) as (undefined | object)[];
  assert.equal(result, undefined);
  assert.equal(event.systemPromptOptions.skills.length, 9);
});

test("the settings toggle takes effect at the next session start only", () => {
  withConfig('{"skillInject":{"enabled":true}}');
  const f = fakePi();
  install(f.pi, {});
  f.fire("session_start", {});
  const row = f.rows().find((r) => r.id === "skillInject.enabled");
  assert.ok(row);
  row.set(false);
  assert.equal(row.value(), false);
  const event = turn(CLUSTER_PROMPT, roster());
  f.fire("before_agent_start", event);
  assert.deepEqual(event.systemPromptOptions.skills, [], "the running session keeps its setting");
});
