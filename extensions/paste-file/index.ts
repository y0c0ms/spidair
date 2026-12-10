// Paste file: a big paste (default 25 lines or more) is offered as a local file instead of prompt text. The model reads
// or greps only what it needs, so the lines are not sent with every later request.
// The editor records each paste (status-line frame-editor.ts, extensions/_shared/paste-registry.ts). On submit this
// handler finds those blocks in the prompt. It asks once (ask: true), then writes each attached block to
// <session dir>/attachments/paste-<timestamp>-<n>.txt and replaces it with one reference line.
// Not applied to: rpc and extension input, a prompt that starts with "/", or a block under minLines. Any failure to save
// sends the paste inline, with an error notice.
// Pi APIs: pi.on("input") (docs/extensions.md "Input Events"), pi.on("session_start"), ctx.ui.select / notify,
// ctx.sessionManager.getSessionDir().
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { loadConfig } from "../_shared/config.ts";
import { clearPastes, takeSubmittedPastes } from "../_shared/paste-registry.ts";
import {
  ATTACH_OPTION,
  DEFAULT_MIN_LINES,
  INLINE_OPTION,
  attachTitle,
  findPasteBlocks,
  normalizeConfig,
  replaceBlocks,
  type SavedBlock,
} from "./logic.ts";

const NAMESPACE = "paste-file";
const DEFAULTS = { enabled: true, minLines: DEFAULT_MIN_LINES, ask: true };

export default function (pi: ExtensionAPI) {
  pi.on("session_start", () => clearPastes());

  pi.on("input", async (event, ctx) => {
    // The pastes of this submit are taken on every input event, so none outlives its prompt.
    const pastes = takeSubmittedPastes();
    if (event.source !== "interactive") return undefined;
    if (event.text.trimStart().startsWith("/")) return undefined;

    const cfg = normalizeConfig(loadConfig(NAMESPACE, DEFAULTS));
    if (!cfg.enabled) return undefined;
    const blocks = findPasteBlocks(event.text, pastes, cfg.minLines);
    if (blocks.length === 0) return undefined;

    if (cfg.ask) {
      // Away mode and no-UI runs resolve the dialog with undefined, which is "Send inline".
      const answer = await ctx.ui.select(attachTitle(blocks), [ATTACH_OPTION, INLINE_OPTION]);
      if (answer !== ATTACH_OPTION) return undefined;
    }

    try {
      const dir = join(ctx.sessionManager.getSessionDir(), "attachments");
      mkdirSync(dir, { recursive: true });
      const stamp = new Date().toISOString().replace(/[:.]/g, "-");
      const saved: SavedBlock[] = blocks.map((block, i) => {
        const path = join(dir, `paste-${stamp}-${i + 1}.txt`);
        writeFileSync(path, block.text, { flag: "wx" });
        return { block, path };
      });
      return { action: "transform", text: replaceBlocks(event.text, saved) };
    } catch (err) {
      ctx.ui.notify(`paste-file: could not save the paste (${errorText(err)}); sent inline`, "error");
      return undefined;
    }
  });
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}
