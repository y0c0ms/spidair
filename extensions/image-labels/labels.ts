// Image labels for prompts. Pure: no Pi imports, so tests can load this file directly.
// Pasted clipboard images reach the prompt as /tmp/pi-clipboard-<id>.png paths. @-mentions and typed paths name image files.
// index.ts sends the labelled text to the model (input event, docs/extensions.md "Input Events") and shows a short
// marker in the transcript (registerMarkdownTransformer, docs/extensions.md "pi.registerMarkdownTransformer").
import { statSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, isAbsolute, join, resolve } from "node:path";

export const IMAGE_RE = /\.(png|jpe?g|gif|webp)$/i;
export const INSTRUCTION = "The user refers to attached images by number in this order.";
const TEMP_NAME_RE = /^pi-clipboard-[^/]+\.png$/i;
// An optional @, then a quoted path, or a run of non-space characters. Quotes are checked first.
const TOKEN = /(@?)(?:"([^"\n]+)"|'([^'\n]+)'|(\S+))/g;
const LEAD = /^[(\[{<]+/;
const TRAIL = /[).,;:!?\]}>"']+$/;
const LABEL = /\[Image #(\d+): ([^\]\n]*)\]/g;

export interface LabelOptions {
  cwd: string;
  home: string;
  isFile: (absolute: string) => boolean;
}

export interface LabelResult {
  // The text for the model. Unchanged when no image is referenced.
  text: string;
  // Absolute paths of the referenced images, unique, in order of first appearance. Index + 1 is the image number.
  images: string[];
}

interface Span {
  start: number;
  end: number;
  lead: string;
  trail: string;
  core: string;
  abs: string;
}

function absolutePath(core: string, opts: LabelOptions): string {
  if (core.startsWith("~/")) return join(opts.home, core.slice(2));
  return isAbsolute(core) ? core : resolve(opts.cwd, core);
}

// A token is an image when it names an image file that exists, and it is a path: it has a slash or backslash, starts with ~, or has an @.
function candidate(m: RegExpExecArray, opts: LabelOptions): Span | undefined {
  const quoted = m[2] ?? m[3];
  const start = m.index;
  const end = m.index + m[0].length;
  if (quoted !== undefined) {
    const abs = absolutePath(quoted, opts);
    const isAt = m[1] === "@";
    if (!IMAGE_RE.test(quoted) || (!isAt && !/[\\/]/.test(quoted) && !quoted.startsWith("~"))) return undefined;
    return opts.isFile(abs) ? { start, end, lead: "", trail: "", core: quoted, abs } : undefined;
  }
  const lead = LEAD.exec(m[0])?.[0] ?? "";
  const body = m[0].slice(lead.length);
  const trail = TRAIL.exec(body)?.[0] ?? "";
  let core = body.slice(0, body.length - trail.length);
  const isAt = core.startsWith("@");
  if (isAt) core = core.slice(1);
  if (!core || !IMAGE_RE.test(core)) return undefined;
  if (!isAt && !/[\\/]/.test(core) && !core.startsWith("~")) return undefined;
  const abs = absolutePath(core, opts);
  return opts.isFile(abs) ? { start, end, lead, trail, core, abs } : undefined;
}

// Finds image paths in order, numbers them from 1 (one number per image, so the same file twice keeps its number),
// and labels each occurrence as [Image #N: path]. The path stays in the label so the model can still read the file.
export function labelImages(text: string, opts: LabelOptions): LabelResult {
  const spans: Span[] = [];
  const re = new RegExp(TOKEN.source, "g");
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    const hit = candidate(m, opts);
    if (hit) {
      spans.push(hit);
      continue;
    }
    // A quoted run that is not an image may hold a bare image path inside it, so scanning resumes one character later.
    if (m[2] !== undefined || m[3] !== undefined) re.lastIndex = m.index + 1;
  }
  if (spans.length === 0) return { text, images: [] };

  const numbers = new Map<string, number>();
  const images: string[] = [];
  let out = "";
  let pos = 0;
  for (const span of spans) {
    let n = numbers.get(span.abs);
    if (n === undefined) {
      n = numbers.size + 1;
      numbers.set(span.abs, n);
      images.push(span.abs);
    }
    out += text.slice(pos, span.start) + span.lead + `[Image #${n}: ${span.core}]` + span.trail;
    pos = span.end;
  }
  out += text.slice(pos);
  return { text: `${INSTRUCTION}\n\n${out}`, images };
}

// Transcript view of a user message: the instruction line is hidden and each label shows as [Image #N] name.
export function displayLabels(markdown: string): string {
  const prefix = `${INSTRUCTION}\n\n`;
  let text = markdown.startsWith(prefix) ? markdown.slice(prefix.length) : markdown;
  // Pasted-image prompts open with the placeholder line (image-placeholders.ts modelText). The transcript hides it.
  text = text.replace(/^The user refers to attached images by number\.(?: The images follow in this order: [^\n]*)?\n\n/, "");
  return text.replace(LABEL, (_all, n: string, path: string) => `[Image #${n}] ${basename(path)}`);
}

// A clipboard image Pi saved for a paste: /tmp/pi-clipboard-<id>.png, directly in a temp directory.
export function isClipboardTemp(abs: string, tempDirs: string[] = ["/tmp", tmpdir()]): boolean {
  return tempDirs.includes(dirname(abs)) && TEMP_NAME_RE.test(basename(abs));
}

// Deletes the clipboard temp files that this session's prompts referenced. Other paths are never touched.
// Returns the paths that were removed. A file that is already gone is skipped.
export function removeClipboardTemps(
  referenced: Iterable<string>,
  remove: (abs: string) => void,
  tempDirs?: string[],
): string[] {
  const removed: string[] = [];
  for (const abs of referenced) {
    if (!isClipboardTemp(abs, tempDirs)) continue;
    try {
      remove(abs);
      removed.push(abs);
    } catch {
      // Already gone or not removable. Nothing else to do.
    }
  }
  return removed;
}

export function isFileOnDisk(abs: string): boolean {
  try {
    return statSync(abs).isFile();
  } catch {
    return false;
  }
}
