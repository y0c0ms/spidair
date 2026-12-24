// model-panels extension: registers the llama-swap server the user saved (see llama-swap.ts) at session start.
// The /model and /login panels are opened by the status-line prompt (extensions/status-line/index.ts).
// Pi API: pi.on("session_start") and pi.registerProvider (docs/extensions.md, "Custom providers").
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { loadSavedLlamaSwap } from "./llama-swap.ts";
import { registerSavedLlamaSwap } from "./panels.ts";

export default function (pi: ExtensionAPI) {
  pi.on("session_start", (_event, ctx) => {
    let saved;
    try {
      saved = loadSavedLlamaSwap();
    } catch (err) {
      if (ctx.hasUI) ctx.ui.notify(`spidair config is not valid JSON, llama-swap not loaded: ${err instanceof Error ? err.message : String(err)}`, "error");
      return;
    }
    if (saved !== undefined) registerSavedLlamaSwap(pi, saved);
  });
}
