// Paste attachment, pure logic: which pasted blocks of a prompt are big enough, the config, and the text that replaces
// a block once it is saved as a file. index.ts does the dialog and the file writes.

export const ATTACH_OPTION = "Attach as file (Recommended)";
export const INLINE_OPTION = "Send inline";

export const DEFAULT_MIN_LINES = 25;

export interface PasteFileConfig {
  enabled: boolean;
  minLines: number;
  // false: a big paste is attached without asking.
  ask: boolean;
}

// A block of the prompt that came from one paste: its place in the prompt, its text and its line count.
export interface PasteBlock {
  start: number;
  end: number;
  text: string;
  lines: number;
}

// A saved block: the block and the absolute path of its file.
export interface SavedBlock {
  block: PasteBlock;
  path: string;
}

export function lineCount(text: string): number {
  return text.split("\n").length;
}

// The config namespace "paste-file". A missing or invalid value takes its default.
export function normalizeConfig(raw: Record<string, unknown>): PasteFileConfig {
  const minLines = raw.minLines;
  return {
    enabled: raw.enabled !== false,
    minLines: typeof minLines === "number" && Number.isInteger(minLines) && minLines >= 1 ? minLines : DEFAULT_MIN_LINES,
    ask: raw.ask !== false,
  };
}

// The blocks of the prompt that are recorded pastes of at least minLines lines. A block is found where it sits in the
// prompt; a paste that appears twice is found twice, and a paste the user edited after pasting is not found.
export function findPasteBlocks(prompt: string, pastes: string[], minLines: number): PasteBlock[] {
  const blocks: PasteBlock[] = [];
  for (const text of pastes) {
    if (text.length === 0 || lineCount(text) < minLines) continue;
    let start = prompt.indexOf(text);
    while (start >= 0 && blocks.some((b) => start < b.end && b.start < start + text.length)) {
      start = prompt.indexOf(text, start + 1);
    }
    if (start < 0) continue;
    blocks.push({ start, end: start + text.length, text, lines: lineCount(text) });
  }
  return blocks.sort((a, b) => a.start - b.start);
}

export function attachTitle(blocks: PasteBlock[]): string {
  const lines = blocks.reduce((sum, b) => sum + b.lines, 0);
  const chars = blocks.reduce((sum, b) => sum + b.text.length, 0);
  return `Pasted ${lines} lines (${chars} chars). Attach as a file?`;
}

export function referenceLine(saved: SavedBlock): string {
  const { block, path } = saved;
  const first = block.text.split("\n")[0].slice(0, 80);
  return `[Pasted text saved to ${path}: ${block.lines} lines, ${block.text.length} chars. Read or grep it as needed; first line: "${first}"]`;
}

// The prompt with each saved block replaced by its reference line. The text around the blocks is kept as it was.
export function replaceBlocks(prompt: string, saved: SavedBlock[]): string {
  let out = "";
  let at = 0;
  for (const s of [...saved].sort((a, b) => a.block.start - b.block.start)) {
    out += prompt.slice(at, s.block.start) + referenceLine(s);
    at = s.block.end;
  }
  return out + prompt.slice(at);
}
