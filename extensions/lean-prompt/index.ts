// lean-prompt: the headless profile's system prompt without Pi's documentation block, plus three efficiency lines.
// Runs only when the launcher says the profile is headless (SPIDAIR_PROFILE). Other profiles keep Pi's prompt.
// Pi API (docs: node_modules/@earendil-works/pi-coding-agent/docs/extensions.md, "#### before_agent_start"):
//   event.systemPromptOptions.sections are mutable named sections. Returning { systemPrompt } would force the prompt, and
//   Pi then collapses every system message into the head, so each tool change rewrites the cache (docs/CACHE-BUSTS.md C6).
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { isHeadlessProfile, leanSections } from "./prompt.ts";

export default function leanPrompt(pi: ExtensionAPI): void {
  if (!isHeadlessProfile(process.env)) return;
  pi.on("before_agent_start", (event) => {
    const options = event.systemPromptOptions;
    if (!options?.sections) return undefined;
    Object.assign(options.sections, leanSections());
    return undefined;
  });
}
