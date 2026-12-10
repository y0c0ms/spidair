import { test } from "node:test";
import assert from "node:assert/strict";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import leanPrompt from "./index.ts";
import { leanSections, HEADLESS, isHeadlessProfile, LEAN_LINES, leanSystemPrompt, PROFILE_VAR } from "./prompt.ts";

// The headless startup system prompt, captured from the first chat request of bin/spidair.mjs --profile headless
// (no model call). The capture ran with a temporary agent dir, so the docs path below is the production one.
const HEADLESS_PROMPT = `You are a coding assistant running inside pi, a coding agent harness. Help users inspect files, run commands, and modify code.

<tools>
- read: Read file contents
- bash: Execute bash commands (ls, grep, find, etc.)
- edit: Make precise file edits with exact text replacement, including multiple disjoint edits in one call
- write: Create or overwrite files

Additional tools may be available.
</tools>

<rules>
- Use bash for file operations like ls, rg, find
- Use read to examine files instead of cat or sed.
- You can inspect PI_* environment variables for current model and session details.
- Use edit for targeted changes. Batch changes to one file in a single call.
- Each edits[].oldText must exactly and uniquely match the original file. Keep matches short and non-overlapping; merge nearby changes without including large unchanged regions.
- Use write only for new files or complete rewrites.
- Be concise in your responses
- Show file paths clearly when working with files
</rules>

<docs>
Pi documentation (read only when the user asks about the harness itself, its SDK, extensions, themes, skills, or TUI):
- Main documentation: /home/user/.config/spidair/agent/pkg/README.md
- Additional docs: /home/user/.config/spidair/agent/pkg/docs
- Examples: /home/user/.config/spidair/agent/pkg/examples (extensions, custom tools, SDK)
- When reading pi docs or examples, resolve docs/... under Additional docs and examples/... under Examples, not the current working directory
- When asked about: extensions (docs/extensions.md, examples/extensions/), themes (docs/themes.md), skills (docs/skills.md), prompt templates (docs/prompt-templates.md), TUI components (docs/tui.md), keybindings (docs/keybindings.md), SDK integrations (docs/sdk.md), custom providers (docs/custom-provider.md), adding models (docs/models.md), packages (docs/packages.md), environment variables (docs/environment-variables.md), MCP servers (docs/mcp.md), codemode scripts and non-LLM models such as classifiers and image models (docs/codemode.md)
- Before implementing harness changes, read the relevant docs and examples in full, following related cross-references.
</docs>

<addendum>
# spidair

Terminal coding harness built on Pi.

</addendum>

<cwd>
/home/user/projects/spidair-dev
</cwd>`;

const DOCS_START = HEADLESS_PROMPT.indexOf("<docs>");
const DOCS_END = HEADLESS_PROMPT.indexOf("</docs>\n\n") + "</docs>\n\n".length;
const WITHOUT_DOCS = HEADLESS_PROMPT.slice(0, DOCS_START) + HEADLESS_PROMPT.slice(DOCS_END);
const TAIL = `\n\n${LEAN_LINES.join("\n")}`;

test("the fixture has Pi's documentation block once", () => {
  assert.equal(HEADLESS_PROMPT.split("<docs>").length - 1, 1);
  assert.ok(DOCS_START > 0 && DOCS_END > DOCS_START);
});

test("removes Pi's documentation block and changes nothing else", () => {
  const out = leanSystemPrompt(HEADLESS_PROMPT);
  assert.doesNotMatch(out, /<docs>|<\/docs>|Pi documentation|pkg\/docs|Main documentation/);
  assert.equal(out, `${WITHOUT_DOCS.trimEnd()}${TAIL}`);
});

test("keeps every behaviour guideline, the tools, the addendum and the working directory", () => {
  const out = leanSystemPrompt(HEADLESS_PROMPT);
  const guidelines = WITHOUT_DOCS.split("\n").filter((line) => line.startsWith("- "));
  assert.equal(guidelines.length, 12, "tool and rule bullets outside the docs block");
  for (const line of guidelines) assert.ok(out.includes(line), `missing: ${line}`);
  for (const text of ["<tools>", "</tools>", "<rules>", "</rules>", "<addendum>", "<cwd>", "Additional tools may be available."]) {
    assert.ok(out.includes(text), `missing: ${text}`);
  }
});

test("appends the four lines last, in the spec's wording and order", () => {
  const out = leanSystemPrompt(HEADLESS_PROMPT);
  assert.deepEqual([...LEAN_LINES], [
    "Batch independent read-only tool calls in one response.",
    "Do not re-read files you already have unless they changed.",
    "When verification passes, stop. Final reply: one short line.",
    "Use tool paths relative to the working directory, not absolute.",
  ]);
  assert.ok(out.endsWith(`\n\n${LEAN_LINES.join("\n")}`));
  assert.equal(out.split(LEAN_LINES[0]).length - 1, 1);
});

test("is idempotent", () => {
  const once = leanSystemPrompt(HEADLESS_PROMPT);
  assert.equal(leanSystemPrompt(once), once);
  assert.equal(leanSystemPrompt(leanSystemPrompt(once)), once);
});

test("is deterministic and has no dates or counters", () => {
  const out = leanSystemPrompt(HEADLESS_PROMPT);
  assert.equal(leanSystemPrompt(HEADLESS_PROMPT), out);
  assert.doesNotMatch(out, /\d{4}-\d{2}-\d{2}/);
  assert.doesNotMatch(out, /\b(turn|request|step) \d+\b/i);
});

test("saves at least 150 tokens (chars / 3.9) on the fixture", () => {
  const saved = HEADLESS_PROMPT.length - leanSystemPrompt(HEADLESS_PROMPT).length;
  assert.ok(saved / 3.9 >= 150, `saved ${saved} chars`);
});

test("the relative-path rule is one line and sits in the efficiency section", () => {
  const rule = LEAN_LINES.filter((line) => /relative to the working directory/.test(line));
  assert.deepEqual(rule, ["Use tool paths relative to the working directory, not absolute."]);
  assert.equal(leanSections().efficiency.split("\n").includes(rule[0]), true);
});

test("a text without a closed documentation block only gets the lines", () => {
  assert.equal(leanSystemPrompt("You are a helper.\n<docs>\nunclosed"), `You are a helper.\n<docs>\nunclosed${TAIL}`);
  assert.equal(leanSystemPrompt(""), TAIL);
});

test("the headless check is true only for the headless profile", () => {
  assert.equal(PROFILE_VAR, "SPIDAIR_PROFILE");
  assert.equal(isHeadlessProfile({ [PROFILE_VAR]: HEADLESS }), true);
  for (const value of [undefined, "", "interactive", "auto", "Headless"]) {
    assert.equal(isHeadlessProfile({ [PROFILE_VAR]: value }), false, String(value));
  }
});

type Handler = (event: unknown) => unknown;

function registrations(setEnv: string | undefined): Map<string, Handler[]> {
  const saved = process.env[PROFILE_VAR];
  if (setEnv === undefined) delete process.env[PROFILE_VAR];
  else process.env[PROFILE_VAR] = setEnv;
  const handlers = new Map<string, Handler[]>();
  const pi = {
    on(name: string, fn: Handler) {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
  } as unknown as ExtensionAPI;
  try {
    leanPrompt(pi);
  } finally {
    if (saved === undefined) delete process.env[PROFILE_VAR];
    else process.env[PROFILE_VAR] = saved;
  }
  return handlers;
}

test("registers before_agent_start only under the headless profile", () => {
  assert.equal(registrations(undefined).size, 0);
  assert.equal(registrations("interactive").size, 0);
  assert.equal(registrations("auto").size, 0);
  assert.equal(registrations(HEADLESS).get("before_agent_start")?.length, 1);
});

test("the headless handler sets lean sections, never a forced systemPrompt, and ignores events without options", () => {
  const [handler] = registrations(HEADLESS).get("before_agent_start") ?? [];
  assert.ok(handler);
  const event = { systemPrompt: HEADLESS_PROMPT, systemPromptOptions: { sections: {} as Record<string, string> } };
  assert.equal((handler as unknown as (e: unknown) => unknown)(event), undefined);
  assert.deepEqual(event.systemPromptOptions.sections, leanSections());
  assert.match(event.systemPromptOptions.sections.efficiency, /Batch independent/);
  assert.equal(handler({ systemPrompt: undefined }), undefined);
});
