// control-chars: read shows control characters as \xNN (ESC as \x1b), and edit accepts that form in oldText (issue #11).
// Pi's read and edit tools are not changed. read's output is rewritten by a tool_result handler, and edit's input by a
// tool_call handler, which runs after Pi has prepared and validated the arguments and before the tool executes. The
// rule is in escape.ts. The resolved oldText is written into event.input, so the call shows the text the file holds.
// Pi APIs: pi.on("tool_result") (partial patch: content, structuredContent), pi.on("tool_call") (mutate event.input, or
// return { block, reason }), isToolCallEventType.
import { readFile } from "node:fs/promises";
import { homedir } from "node:os";
import { isAbsolute, join, resolve } from "node:path";
import { type ExtensionAPI, isToolCallEventType } from "@earendil-works/pi-coding-agent";
import { escapeControlChars, normalizeToLF, resolveOldText } from "./escape.ts";

// The file a path names, as edit resolves it: a leading @ and a leading ~ are read as Pi reads them.
function resolvePath(path: string, cwd: string): string {
  const unprefixed = path.startsWith("@") ? path.slice(1) : path;
  const expanded = unprefixed === "~" || unprefixed.startsWith("~/") ? join(homedir(), unprefixed.slice(1)) : unprefixed;
  return isAbsolute(expanded) ? expanded : resolve(cwd, expanded);
}

export default function controlChars(pi: ExtensionAPI): void {
  pi.on("tool_result", (event) => {
    if (event.toolName !== "read") return undefined;
    const content = event.content.map((block) => (block.type === "text" ? { ...block, text: escapeControlChars(block.text) } : block));
    // Replacing content drops structuredContent unless it comes back with it, so a string form is escaped too.
    const structured = typeof event.structuredContent === "string" ? escapeControlChars(event.structuredContent) : event.structuredContent;
    return structured === undefined ? { content } : { content, structuredContent: structured };
  });

  pi.on("tool_call", async (event, ctx) => {
    if (!isToolCallEventType("edit", event)) return undefined;
    const edits = event.input.edits;
    if (!Array.isArray(edits) || edits.length === 0) return undefined;
    // Pi reports a missing or unreadable file itself, so a failed read leaves the call as it is.
    let raw: string;
    try {
      raw = await readFile(resolvePath(event.input.path, ctx.cwd), "utf8");
    } catch {
      return undefined;
    }
    const content = normalizeToLF(raw.startsWith("\uFEFF") ? raw.slice(1) : raw);
    try {
      edits.forEach((edit, i) => {
        const label = edits.length === 1 ? "oldText" : `edits[${i}].oldText`;
        edit.oldText = resolveOldText(content, edit.oldText, label);
      });
    } catch (error) {
      return { block: true, reason: error instanceof Error ? error.message : String(error) };
    }
    return undefined;
  });
}
