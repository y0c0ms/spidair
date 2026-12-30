// role-bash wiring: a restricted role's bash is refused or allowed by the policy; every other role keeps bash unchanged.
import { test } from "node:test";
import assert from "node:assert/strict";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import roleBash from "./index.ts";

type Handler = (event: any, ctx: any) => any;

function fakePi() {
  const handlers = new Map<string, Handler[]>();
  const pi = {
    on(name: string, fn: Handler) {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
  } as unknown as ExtensionAPI;
  const fire = (name: string, event: any, ctx: any) => {
    let out: any;
    for (const fn of handlers.get(name) ?? []) {
      const r = fn(event, ctx);
      if (r !== undefined) out = r;
    }
    return out;
  };
  return { pi, fire, handlers };
}

const ctxFor = (systemPrompt: string | (() => string)) => ({
  getSystemPrompt: typeof systemPrompt === "function" ? systemPrompt : () => systemPrompt,
});
const leadPrompt = '<active_agent name="spidair-lead"/>\n\nYou lead one area.';
const managerPrompt = '<active_agent name="spidair-manager"/>\n\nYou are the manager.';
const workerPrompt = '<active_agent name="spidair-worker"/>\n\nYou edit files.';
const mainPrompt = "You are Claude Code, a coding assistant.";

const bashCall = (command: unknown) => ({ type: "tool_call", toolName: "bash", toolCallId: "t1", input: { command } });

function run(prompt: string | (() => string), command: unknown) {
  const { pi, fire } = fakePi();
  roleBash(pi);
  return fire("tool_call", bashCall(command), ctxFor(prompt));
}

test("registers one tool_call handler", () => {
  const { pi, handlers } = fakePi();
  roleBash(pi);
  assert.equal(handlers.get("tool_call")?.length, 1);
});

test("lead: git status passes (no block)", () => {
  assert.equal(run(leadPrompt, "git status"), undefined);
});

test("lead: echo x > f is refused with the rule and the delegate text", () => {
  const r = run(leadPrompt, "echo x > f");
  assert.equal(r.block, true);
  assert.equal(
    r.reason,
    "bash is restricted for role spidair-lead: redirect: '> f' writes outside /tmp and /dev/null. Lead bash is restricted to git, checks and read-only commands; delegate file edits to a worker.",
  );
  assert.match(r.reason, /delegate file edits to a worker/);
});

test("manager gets the same restriction, and names itself in the refusal", () => {
  assert.equal(run(managerPrompt, "git merge origin/x"), undefined);
  const r = run(managerPrompt, "rm -rf x");
  assert.equal(r.block, true);
  assert.match(r.reason, /^bash is restricted for role spidair-manager: program: rm is not an allowed command\./);
});

test("lead: a compound line is refused if any command fails", () => {
  assert.equal(run(leadPrompt, "git status && rm -rf x").block, true);
  assert.equal(run(leadPrompt, "git status && git diff"), undefined);
});

test("lead: git push to main is refused; a feature branch passes", () => {
  assert.match(run(leadPrompt, "git push origin main").reason, /push-main/);
  assert.equal(run(leadPrompt, "git push origin lead-bash"), undefined);
});

test("lead: eb wrapping a disallowed command is refused; eb git status passes", () => {
  assert.equal(run(leadPrompt, "eb rm -rf x").block, true);
  assert.equal(run(leadPrompt, "eb git status"), undefined);
});

test("workers keep normal bash: nothing is refused", () => {
  assert.equal(run(workerPrompt, "echo x > f"), undefined);
  assert.equal(run(workerPrompt, "rm -rf x"), undefined);
});

test("the main session (no role tag) keeps normal bash", () => {
  assert.equal(run(mainPrompt, "echo x > f"), undefined);
  assert.equal(run(mainPrompt, "rm -rf x"), undefined);
});

test("unknown roles keep normal bash, including a made-up role that looks restricted", () => {
  assert.equal(run('<active_agent name="spidair-reviewer"/>', "rm -rf x"), undefined);
  assert.equal(run('<active_agent name="spidair-lead-x"/>', "rm -rf x"), undefined);
});

test("a prompt that cannot be read is not a restricted role (no change in behaviour)", () => {
  const broken = () => {
    throw new Error("no prompt");
  };
  assert.equal(run(broken, "echo x > f"), undefined);
});

test("only the bash tool is restricted", () => {
  const { pi, fire } = fakePi();
  roleBash(pi);
  const other = fire("tool_call", { type: "tool_call", toolName: "write", toolCallId: "t2", input: { path: "f" } }, ctxFor(leadPrompt));
  assert.equal(other, undefined);
});

test("fail closed: a restricted role with a missing or non-string command is refused", () => {
  const r1 = run(leadPrompt, undefined);
  assert.equal(r1.block, true);
  assert.match(r1.reason, /^bash is restricted for role spidair-lead: program: no command\./);
  const r2 = run(leadPrompt, 42);
  assert.equal(r2.block, true);
});

test("fail closed: a parse that throws refuses the call for a restricted role", () => {
  // A getter that throws on the command: the decision catches it and refuses.
  const input = {};
  Object.defineProperty(input, "command", {
    get() {
      throw new Error("boom");
    },
  });
  const { pi, fire } = fakePi();
  roleBash(pi);
  const r = fire("tool_call", { type: "tool_call", toolName: "bash", toolCallId: "t3", input }, ctxFor(leadPrompt));
  assert.equal(r?.block, true);
});
