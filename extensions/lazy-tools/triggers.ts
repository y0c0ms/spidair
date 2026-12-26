// Dormant tool bundles and their phrase triggers. Pure: no Pi imports, so the tests load it directly.
// A phrase matches only on word boundaries in the lowercased prompt. A bundle activates as a whole.
// The phrase lists are frozen for this study. Change them only with a new labelled set.

export interface Bundle {
  id: string;
  tools: readonly string[];
  triggers: readonly string[];
}

export const BUNDLES: readonly Bundle[] = [
  {
    id: "subagent",
    tools: ["subagent", "bg_wait", "subagent_supervisor", "contact_supervisor", "subagents_enable"],
    triggers: [
      "subagent",
      "subagents",
      "specialist agent",
      "independent review",
      "fork a run",
      "child run",
      "child runs",
      "supervisor",
      "background job",
      "background task",
      "delegate this",
      "delegate the task",
      "delegate the review",
    ],
  },
  {
    id: "web",
    tools: ["web_search", "fetch_content", "get_search_content", "source_check", "web_enable"],
    triggers: [
      "search the web",
      "web search",
      "on the web",
      "look online",
      "latest news",
      "search online",
      "fetch this page",
      "fetch the page",
      "fetch this webpage",
      "webpage",
      "web page",
      "download the page",
      "check the source",
      "verify the citation",
      "cite the source",
      "cite a source",
      "saved search",
      "search results",
    ],
  },
  {
    id: "mcp",
    tools: ["mcp"],
    triggers: ["mcp", "model context protocol"],
  },
  {
    id: "vcc_recall",
    tools: ["vcc_recall"],
    triggers: ["recall", "earlier session", "previous session", "what we decided", "dropped by compaction", "before compaction", "remember what"],
  },
  {
    id: "describe_image",
    tools: ["describe_image"],
    triggers: ["screenshot", "screenshots", "photo", "photos", "picture of", "describe the image", "this image", "image file", "vision model", "jpg", "jpeg", "png"],
  },
];

const compiled = new Map<string, RegExp>();

function phraseMatches(text: string, phrase: string): boolean {
  let re = compiled.get(phrase);
  if (re === undefined) {
    const escaped = phrase.toLowerCase().replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    re = new RegExp(`(?<![a-z0-9])${escaped}(?![a-z0-9])`);
    compiled.set(phrase, re);
  }
  return re.test(text);
}

/** The bundles whose trigger phrases occur in the prompt, in table order. */
export function matchBundles(prompt: string, bundles: readonly Bundle[] = BUNDLES): Bundle[] {
  const text = prompt.toLowerCase();
  return bundles.filter((bundle) => bundle.triggers.some((phrase) => phraseMatches(text, phrase)));
}

/** The tool names of the bundles, unique, in order. */
export function toolsFor(bundles: readonly Bundle[]): string[] {
  return [...new Set(bundles.flatMap((bundle) => bundle.tools))];
}

/** Name prefix of the MCP tools that pi-mcp-adapter registers, e.g. `mcp__<server>__<tool>`. */
export const MCP_TOOL_PREFIX = "mcp__";

/** Every dormant tool name, from all bundles. */
export const DORMANT_TOOLS: readonly string[] = toolsFor(BUNDLES);

/** The bundles a compaction loads: its summary tells the model to call vcc_recall (the engine's COMPACTION_BUNDLES). */
export const COMPACTION_BUNDLES: readonly string[] = ["vcc_recall"];

/**
 * The next active set: the current names without any dormant tool, then the names to activate. Tools of other
 * extensions stay as they are, so the change touches only the dormant bundles.
 */
export function nextActiveSet(active: readonly string[], activate: readonly string[]): string[] {
  const dormant = new Set(DORMANT_TOOLS);
  return [...new Set([...active.filter((name) => !dormant.has(name)), ...activate])];
}
