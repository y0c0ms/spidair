// Control characters as text (issue #11). read shows a C0 control character (except tab and newline) and DEL as
// \xNN, so the text the model copies from the output is the text in the file. edit reads that form back in oldText,
// but only when oldText does not match the file as it is: text the file really contains (a literal \x1b in source)
// still matches exactly.

const CONTROL = /[\x00-\x08\x0b-\x1f\x7f]/g;
const ESCAPED = /\\x([0-9a-fA-F]{2})/g;

// The characters read escapes, and so the only ones edit decodes: C0 except tab and newline, and DEL.
function isEscapable(code: number): boolean {
  return (code < 0x20 && code !== 0x09 && code !== 0x0a) || code === 0x7f;
}

export function escapeControlChars(text: string): string {
  return text.replace(CONTROL, (ch) => `\\x${ch.charCodeAt(0).toString(16).padStart(2, "0")}`);
}

export function decodeControlEscapes(text: string): string {
  return text.replace(ESCAPED, (whole, hex: string) => {
    const code = Number.parseInt(hex, 16);
    return isEscapable(code) ? String.fromCharCode(code) : whole;
  });
}

// Line endings as edit matches them: Pi normalizes both the file and oldText to LF.
export function normalizeToLF(text: string): string {
  return text.replace(/\r\n?/g, "\n");
}

function occurrences(content: string, needle: string): number {
  return content.split(needle).length - 1;
}

/**
 * The oldText edit should match against content (the file's text, BOM-free). It is kept when it matches as it is.
 * Otherwise it is read with its \xNN sequences as control characters, and that text is used when it matches exactly
 * once. Text that matches more than once is refused, and so is text with no match left as it was, for Pi to report.
 * label names the field in the message, for example "oldText" or "edits[1].oldText".
 */
export function resolveOldText(content: string, oldText: string, label: string): string {
  if (occurrences(content, normalizeToLF(oldText)) > 0) return oldText;
  const decoded = decodeControlEscapes(oldText);
  if (decoded === oldText) return oldText;
  const matches = occurrences(content, normalizeToLF(decoded));
  if (matches > 1) {
    throw new Error(
      `${label} has no exact match in the file. Read with its \\xNN sequences as control characters, it occurs ${matches} times, and it must be unique. Please provide more context to make it unique.`,
    );
  }
  return matches === 1 ? decoded : oldText;
}
