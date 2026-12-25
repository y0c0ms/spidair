// Image labels: numbers the images in each prompt as [Image #N: path] for the model, shows [Image #N] name in the
// transcript, and deletes the clipboard temp files this session referenced when the session shuts down.
// Pasted clipboard images are different: the editor shows [Image #N] (status-line frame-editor.ts), and this file
// sends the image bytes as image blocks at submit, in number order (extensions/_shared/image-placeholders.ts).
// Pi APIs (node_modules/@earendil-works/pi-coding-agent/docs/extensions.md):
//   input ("Input Events"): { action: "transform", text, images } rewrites the prompt before expansion.
//   pi.registerMarkdownTransformer(transformer, { messageTypes }) ("pi.registerMarkdownTransformer"): display only.
//   session_shutdown ("Session Events").
// The launcher sets terminal.showImages to false, so no image is drawn inline (bin/spidair.mjs, writeAgentSettings).
import { homedir } from "node:os";
import { readFileSync, unlinkSync } from "node:fs";
import { extname } from "node:path";
import type { ImageContent } from "@earendil-works/pi-ai";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { displayLabels, isFileOnDisk, labelImages, removeClipboardTemps } from "./labels.ts";
import { modelText, takePlaceholders } from "../_shared/image-placeholders.ts";

const MIME: Record<string, string> = {
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".gif": "image/gif",
  ".webp": "image/webp",
};

function imageBlock(absolute: string): ImageContent | undefined {
  const mimeType = MIME[extname(absolute).toLowerCase()];
  if (!mimeType) return undefined;
  try {
    return { type: "image", mimeType, data: readFileSync(absolute).toString("base64") };
  } catch {
    return undefined;
  }
}

export default function (pi: ExtensionAPI) {
  // Clipboard temp files that this session's prompts referenced. Only these are deleted at shutdown.
  const referenced = new Set<string>();

  pi.on("input", (event, ctx) => {
    // Prompts an extension sends itself are not typed by the user, so they are left alone.
    if (event.source === "extension" || typeof event.text !== "string") return undefined;

    // Pasted images: the placeholders in the text, their files as image blocks in number order.
    const taken = takePlaceholders(event.text);
    if (taken.files.length > 0) {
      const images: ImageContent[] = [];
      const kept: number[] = [];
      for (const f of taken.files) {
        const block = imageBlock(f.absolute);
        if (!block) continue;
        images.push(block);
        kept.push(f.n);
        referenced.add(f.absolute);
      }
      return { action: "transform", text: modelText(event.text, kept), images };
    }

    // Typed or @ image paths: the path is kept in the label, so the model can also read the file.
    const labelled = labelImages(event.text, { cwd: ctx.cwd, home: homedir(), isFile: isFileOnDisk });
    if (labelled.images.length === 0) return undefined;
    for (const abs of labelled.images) referenced.add(abs);
    return { action: "transform", text: labelled.text };
  });

  pi.registerMarkdownTransformer((markdown) => displayLabels(markdown), { messageTypes: ["user"] });

  pi.on("session_shutdown", () => {
    removeClipboardTemps(referenced, unlinkSync);
    referenced.clear();
  });
}
