// Pure Markdown display transformer for interactive TUI output.
// Renders closed ```mermaid fences as Unicode box-drawing diagrams via beautiful-mermaid,
// styles GitHub/Obsidian callouts (> [!NOTE] etc.), and turns task checkboxes into ☐/☑.
// Display-only: never mutates conversation history or adds prompt/token overhead.
import { renderMermaidASCII } from "beautiful-mermaid";

export interface RichMarkdownContext {
  isStreaming: boolean;
  availableWidth: number;
}

const CALLOUT_META: Record<string, { glyph: string; label: string }> = {
  NOTE: { glyph: "ℹ", label: "Note" },
  TIP: { glyph: "◆", label: "Tip" },
  IMPORTANT: { glyph: "⚑", label: "Important" },
  WARNING: { glyph: "▲", label: "Warning" },
  CAUTION: { glyph: "✕", label: "Caution" },
};

const CALLOUT_RE = /^(\s*>\s*)\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\](?:[ \t]+(.*))?$/i;
const CHECKBOX_OPEN_RE = /^(\s*[-*+]\s+)\[ \]([ \t]+)/;
const CHECKBOX_DONE_RE = /^(\s*[-*+]\s+)\[[xX]\]([ \t]+)/;
const FENCE_OPEN_RE = /^(\s*)(`{3,}|~{3,})([^\n]*)$/;

function maxLineWidth(text: string): number {
  let max = 0;
  for (const line of text.split("\n")) {
    if (line.length > max) max = line.length;
  }
  return max;
}

const HORIZONTAL_DIR_RE = /^(\s*(?:flowchart|graph)\s+)(?:LR|RL)\b/im;

export function renderMermaidBlock(source: string, availableWidth: number): string | null {
  const trimmed = source.trim();
  if (!trimmed) return null;
  const maxWidth = Math.max(24, availableWidth - 4);
  try {
    let rendered = renderMermaidASCII(trimmed, { useAscii: false, paddingX: 2, paddingY: 1, colorMode: "none" });
    if (maxLineWidth(rendered) > maxWidth) {
      rendered = renderMermaidASCII(trimmed, { useAscii: false, paddingX: 1, paddingY: 0, colorMode: "none" });
    }
    // Horizontal flowcharts that still overflow the terminal wrap and corrupt box borders; flip to TD.
    if (maxLineWidth(rendered) > maxWidth && HORIZONTAL_DIR_RE.test(trimmed)) {
      const vertical = trimmed.replace(HORIZONTAL_DIR_RE, "$1TD");
      const vRendered = renderMermaidASCII(vertical, { useAscii: false, paddingX: 1, paddingY: 0, colorMode: "none" });
      if (maxLineWidth(vRendered) < maxLineWidth(rendered)) {
        rendered = vRendered;
      }
    }
    return rendered.trimEnd() || null;
  } catch {
    return null;
  }
}

function transformProseLine(line: string): string {
  const callout = CALLOUT_RE.exec(line);
  if (callout) {
    const [, prefix, kindRaw, customTitle] = callout;
    const meta = CALLOUT_META[kindRaw.toUpperCase()];
    if (meta) {
      const title = customTitle?.trim() || meta.label;
      return `${prefix}**${meta.glyph} ${title}**`;
    }
  }
  if (CHECKBOX_OPEN_RE.test(line)) return line.replace(CHECKBOX_OPEN_RE, "$1☐$2");
  if (CHECKBOX_DONE_RE.test(line)) return line.replace(CHECKBOX_DONE_RE, "$1☑$2");
  return line;
}

export function transformMarkdown(markdown: string, context: RichMarkdownContext): string {
  if (!markdown) return markdown;
  const lines = markdown.split("\n");
  const out: string[] = [];

  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const open = FENCE_OPEN_RE.exec(line);
    if (!open) {
      out.push(transformProseLine(line));
      i++;
      continue;
    }

    const [, indent, fenceToken, infoRaw] = open;
    const fenceChar = fenceToken[0];
    const fenceLen = fenceToken.length;
    const lang = infoRaw.trim().split(/\s+/)[0]?.toLowerCase() ?? "";
    const closeRe = new RegExp(`^\\s*${fenceChar === "`" ? "`" : "~"}{${fenceLen},}\\s*$`);

    let closeIdx = -1;
    for (let j = i + 1; j < lines.length; j++) {
      if (closeRe.test(lines[j])) {
        closeIdx = j;
        break;
      }
    }

    // Unclosed fence (e.g. mid-stream): emit raw without transforming inside it.
    if (closeIdx === -1) {
      for (let j = i; j < lines.length; j++) out.push(lines[j]);
      break;
    }

    if (lang === "mermaid") {
      const body = lines.slice(i + 1, closeIdx).join("\n");
      const diagram = renderMermaidBlock(body, context.availableWidth);
      if (diagram !== null) {
        out.push(`${indent}\`\`\`text`);
        for (const dLine of diagram.split("\n")) out.push(`${indent}${dLine}`);
        out.push(`${indent}\`\`\``);
        i = closeIdx + 1;
        continue;
      }
    }

    // Non-mermaid fence (or failed mermaid parse): preserve verbatim.
    for (let j = i; j <= closeIdx; j++) out.push(lines[j]);
    i = closeIdx + 1;
  }

  return out.join("\n");
}
