// web-search: the settings page rows of the web search providers, and the first-use notice of Parallel's search.
//
// - Rows (rows.ts): one toggle per provider in `web-search.json` (`searchRouting.providers`), written at once. That
//   list is what both engines route through, so a provider that is off is never called. Parallel's row carries its
//   privacy warning under the toggle.
// - First-use notice: the first web_search result this session that came from Parallel gets the same warning as a
//   last text block, because a search through it is not private.
//
// Pi API (docs/extensions.md): pi.on("tool_result") (partial patch: content, structuredContent). The rows register
// through extensions/_shared/settings-page.ts.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { agentDirFor } from "../../lib/packages/config.mjs";
import { registerSettingRows } from "../_shared/settings-page.ts";
import { usedProviders, webSearchRows, withWarning } from "./rows.ts";

export default function webSearch(pi: ExtensionAPI): void {
  // The warning is shown once per session, on the first result it applies to.
  let warned = false;
  const agentDir = agentDirFor();

  pi.on("tool_result", (event) => {
    if (warned || event.toolName !== "web_search" || event.isError === true) return undefined;
    if (!usedProviders(event.details).includes("parallel-mcp")) return undefined;
    warned = true;
    const content = withWarning(event.content);
    // Replacing content drops structuredContent unless it comes back with it.
    return event.structuredContent === undefined
      ? { content }
      : { content, structuredContent: event.structuredContent };
  });

  registerSettingRows("web-search", () => webSearchRows(agentDir));
}
