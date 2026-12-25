import { test } from "node:test";
import assert from "node:assert/strict";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import richMarkdown, { RICH_MARKDOWN_HINT } from "./index.ts";
import { renderMermaidBlock, transformMarkdown } from "./transform.ts";

const ctx = { isStreaming: false, availableWidth: 100 };

test("closed mermaid flowchart renders as Unicode box-drawing diagram inside a plain fence", () => {
  const md = "Intro\n```mermaid\ngraph LR\n  A[User] --> B[spidair]\n```\nOutro";
  const out = transformMarkdown(md, ctx);
  assert.ok(out.includes("┌"), "expected Unicode box border");
  assert.ok(out.includes("User") && out.includes("spidair"));
  assert.ok(!out.includes("```mermaid"), "mermaid tag replaced with plain monospace fence");
  assert.ok(out.startsWith("Intro\n```text\n"));
  assert.ok(out.endsWith("\n```\nOutro"));
});

test("unclosed mermaid fence while streaming is left untouched", () => {
  const md = "```mermaid\ngraph LR\n  A[User] --> B[spidair]";
  const out = transformMarkdown(md, { isStreaming: true, availableWidth: 100 });
  assert.equal(out, md);
});

test("invalid mermaid syntax falls back cleanly to the original mermaid fence", () => {
  const md = "```mermaid\nnot a valid diagram !!!\n```";
  const out = transformMarkdown(md, ctx);
  assert.equal(out, md);
});

test("narrow availableWidth retries tighter padding and still renders", () => {
  const out = renderMermaidBlock("graph LR\n  A[One] --> B[Two] --> C[Three]", 40);
  assert.ok(out && out.includes("┌") && out.includes("Three"));
});

test("GitHub/Obsidian callouts convert to bold Unicode headers with default or custom titles", () => {
  const md = [
    "> [!NOTE]",
    "> Default note",
    "",
    "> [!TIP] Fast path",
    "> Use quiet mode",
    "",
    "> [!WARNING]",
    "> Careful",
    "",
    "> [!CAUTION] Destructive",
    "> Check first",
    "",
    "> [!IMPORTANT]",
    "> Read this",
  ].join("\n");
  const out = transformMarkdown(md, ctx);
  assert.ok(out.includes("> **ℹ Note**"));
  assert.ok(out.includes("> **◆ Fast path**"));
  assert.ok(out.includes("> **▲ Warning**"));
  assert.ok(out.includes("> **✕ Destructive**"));
  assert.ok(out.includes("> **⚑ Important**"));
});

test("task checkboxes turn into ☐ and ☑ in prose, but stay untouched inside code fences", () => {
  const md = [
    "- [ ] pending item",
    "- [x] done lower",
    "  * [X] done upper",
    "```markdown",
    "- [ ] literal checkbox in code",
    "> [!NOTE]",
    "```",
  ].join("\n");
  const out = transformMarkdown(md, ctx);
  assert.ok(out.includes("- ☐ pending item"));
  assert.ok(out.includes("- ☑ done lower"));
  assert.ok(out.includes("  * ☑ done upper"));
  assert.ok(out.includes("- [ ] literal checkbox in code"), "code fence must stay untouched");
  assert.ok(out.includes("> [!NOTE]"), "callout inside code fence must stay untouched");
});

test("richMarkdown registers transformer and appends the 1-line hint once in before_agent_start", () => {
  let registeredTypes: readonly string[] | undefined;
  let beforeHandler: ((event: { systemPrompt?: string }) => { systemPrompt: string } | undefined) | undefined;
  const fakePi = {
    registerMarkdownTransformer: (_fn: unknown, opts?: { messageTypes?: readonly string[] }) => {
      registeredTypes = opts?.messageTypes;
    },
    on: (name: string, fn: (event: { systemPrompt?: string }) => { systemPrompt: string } | undefined) => {
      if (name === "before_agent_start") beforeHandler = fn;
    },
  } as unknown as ExtensionAPI;

  richMarkdown(fakePi);
  assert.deepEqual(registeredTypes, ["assistant", "summary"]);
  assert.ok(beforeHandler);
  // The hint goes into a named section and the handler never returns a forced systemPrompt (docs/CACHE-BUSTS.md C6).
  const handler = beforeHandler as unknown as (e: unknown) => unknown;
  const event = { systemPrompt: "Base prompt.", systemPromptOptions: { sections: {} as Record<string, string> } };
  assert.equal(handler(event), undefined);
  assert.equal(event.systemPromptOptions.sections.rich_markdown, RICH_MARKDOWN_HINT);
  assert.equal(handler(event), undefined, "idempotent across turns");
  assert.equal(event.systemPromptOptions.sections.rich_markdown, RICH_MARKDOWN_HINT);
  assert.equal(handler({ systemPrompt: "x" }), undefined, "no options: nothing to do");
});

test("transformMarkdown flips overflowing LR flowcharts to TD and emits plain text fences", () => {
  const wide = [
    "```mermaid",
    "flowchart LR",
    '  A["Stage One: Core Harness"] --> B["Stage Two: Windows"] --> C["Stage Three: Split UI"] --> D["Stage Four: Bench"]',
    "```",
  ].join("\n");
  const out = transformMarkdown(wide, { isStreaming: false, availableWidth: 60 });
  assert.ok(out.startsWith("```text\n"), "uses explicit text fence so syntax highlighters do not dim box text");
  const maxW = Math.max(...out.split("\n").map((l) => l.length));
  assert.ok(maxW <= 56, `expected flipped TD diagram to fit within 56 cols, got ${maxW}`);
});
