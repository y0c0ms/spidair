// Image placeholders for pasted images. Pure logic plus one process-wide registry.
//
// The prompt shows [Image #N] where a pasted image was pasted. N is one more than the highest number already in the
// prompt, so numbers stay unique and follow paste order. The registry maps N to the image file. At submit the input
// handler takes the placeholders that are still in the text, reads those files, and sends them to the model as image
// blocks in number order, so the model sees each image and where it sat in the prompt.
//
// The registry lives on globalThis because the editor (status-line) and the input handler (image-labels) are two
// extensions loaded separately. A module import would not guarantee one shared instance.
import { isAbsolute } from "node:path";

export const IMAGE_PATH_RE = /\.(png|jpe?g|gif|webp)$/i;
export const PLACEHOLDER_RE = /\[Image #(\d+)\]/g;

// The first line the model sees for placeholder images. The transcript hides it (image-labels displayLabels).
export const PLACEHOLDER_INSTRUCTION = "The user refers to attached images by number.";

const REGISTRY_KEY = Symbol.for("spidair.imagePlaceholders");

type Registry = Map<number, string>;

function registry(): Registry {
  const g = globalThis as unknown as Record<symbol, Registry | undefined>;
  let r = g[REGISTRY_KEY];
  if (!r) {
    r = new Map();
    g[REGISTRY_KEY] = r;
  }
  return r;
}

export function placeholderLabel(n: number): string {
  return `[Image #${n}]`;
}

// The next free number: one more than the highest placeholder in the prompt text, or 1.
export function nextPlaceholderNumber(text: string): number {
  let max = 0;
  for (const m of text.matchAll(PLACEHOLDER_RE)) max = Math.max(max, Number(m[1]));
  return max + 1;
}

export function registerPlaceholder(n: number, absolute: string): void {
  registry().set(n, absolute);
}

// The paste text Pi inserts: one path per line, or a path with spaces around it. Returns the placeholder text and the
// new registrations, or undefined when any line is not an existing image file (then Pi's own paste is kept).
export function pasteAsPlaceholders(
  pasted: string,
  currentText: string,
  isImageFile: (absolute: string) => boolean,
): { insert: string; added: { n: number; absolute: string }[] } | undefined {
  const match = /^(\s*)([\s\S]*?)(\s*)$/.exec(pasted);
  if (!match) return undefined;
  const [, lead, body, trail] = match;
  const lines = body.split("\n").map((l) => l.trim()).filter((l) => l.length > 0);
  if (lines.length === 0) return undefined;
  if (!lines.every((l) => isAbsolute(l) && IMAGE_PATH_RE.test(l) && isImageFile(l))) return undefined;
  let next = nextPlaceholderNumber(currentText);
  const added: { n: number; absolute: string }[] = [];
  const labels: string[] = [];
  for (const abs of lines) {
    const n = next++;
    registerPlaceholder(n, abs);
    added.push({ n, absolute: abs });
    labels.push(placeholderLabel(n));
  }
  return { insert: `${lead}${labels.join(" ")}${trail}`, added };
}

// Takes the placeholders present in the submitted text, in number order, and clears the registry. Numbers that are
// in the text but not registered (typed by hand) are left alone. The registry is emptied on every submit, because the
// editor is cleared then too.
export function takePlaceholders(text: string): { numbers: number[]; files: { n: number; absolute: string }[] } {
  const present = new Set<number>();
  for (const m of text.matchAll(PLACEHOLDER_RE)) present.add(Number(m[1]));
  const reg = registry();
  const files: { n: number; absolute: string }[] = [];
  for (const n of [...present].sort((a, b) => a - b)) {
    const abs = reg.get(n);
    if (abs !== undefined) files.push({ n, absolute: abs });
  }
  reg.clear();
  return { numbers: files.map((f) => f.n), files };
}

// The text the model receives. The placeholders stay in place, with the list of numbers in the order their image
// blocks follow.
export function modelText(text: string, numbers: number[]): string {
  if (numbers.length === 0) return text;
  const order = numbers.map((n) => placeholderLabel(n)).join(", ");
  return `${PLACEHOLDER_INSTRUCTION} The images follow in this order: ${order}.\n\n${text}`;
}
