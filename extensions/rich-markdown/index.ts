// Rich Markdown display extension for interactive TUI output.
// Uses Pi's first-class registerMarkdownTransformer API plus a 1-line system prompt hint
// (interactive profile only; excluded from headless/subagent runs).
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { transformMarkdown } from "./transform.ts";

export const RICH_MARKDOWN_HINT =
  "Terminal renders ```mermaid diagrams, Markdown tables, > [!NOTE|TIP|WARNING] callouts, and - [x] checkboxes natively; prefer them for flows, comparisons, warnings, and checklists.";

export default function richMarkdown(pi: ExtensionAPI): void {
  pi.registerMarkdownTransformer(
    (markdown, context) =>
      transformMarkdown(markdown, {
        isStreaming: context.isStreaming,
        availableWidth: context.availableWidth,
      }),
    { messageTypes: ["assistant", "summary"] },
  );

  // A prompt section, never a returned systemPrompt: a forced prompt makes Pi collapse every system message into the
  // head, so each later tool change rewrites the cached prefix (docs/CACHE-BUSTS.md C6).
  pi.on("before_agent_start", (event) => {
    const options = event.systemPromptOptions;
    if (!options?.sections) return undefined;
    options.sections.rich_markdown = RICH_MARKDOWN_HINT;
    return undefined;
  });
}
