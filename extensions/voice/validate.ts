// Speech gate for the say tool. Pure: no Pi, no I/O, so tests load this file directly.
// The gate rejects and never repairs. The text that passes is the text that is spoken, byte for byte.
// Rules come from docs/VOICE.md (phase 1). The studio gate (voice/studio/server.py) is the starting point.

export const MAX_CHARS = 600;
export const MAX_SENTENCES = 8;
export const MAX_SENTENCE_CHARS = 300;
// The only non-ASCII characters allowed in speech: white heavy check mark and cross mark.
export const EMOJI_ALLOWLIST: readonly string[] = ["\u2705", "\u274C"];

export interface Reason {
  rule: string;
  message: string;
}

export type Verdict = { ok: true; sentences: string[] } | { ok: false; reasons: Reason[] };

const MAX_REASONS = 6;

// Single characters that mark code, markup, paths, shell or list syntax. Each has one reason.
const CHAR_RULES: ReadonlyArray<readonly [rule: string, pattern: RegExp, message: string]> = [
  ["backtick", /`/, "backtick or code fence (code): write it in words"],
  ["angle", /[<>]/, "angle brackets (HTML or code): write it in words"],
  ["braces", /[{}\[\]]/, "braces or square brackets (code, JSON or lists): write it in words"],
  ["pipe", /\|/, "pipe (a table or a shell pipe): write it in words"],
  ["backslash", /\\/, "backslash (an escape or a Windows path): write it in words"],
  ["slash", /\//, "slash (a path, a link or a ratio): write it in words"],
  ["tilde", /~/, "tilde (a home path): write it in words"],
  ["hash", /#/, "hash sign (a heading or an issue number): write it in words"],
  ["asterisk", /\*/, "asterisk (markdown emphasis or a bullet): write it in words"],
  ["underscore", /_/, "underscore (an identifier or markdown emphasis): write it in words"],
  ["equals", /=/, "equals sign (an assignment or code): write it in words"],
  ["at", /@/, "at sign (an email or a mention): write it in words"],
  ["dollar", /\$/, "dollar sign (a shell variable): write it in words"],
  ["caret", /\^/, "caret (code or markup): write it in words"],
  ["ampersand", /&/, "ampersand (code or an HTML entity): write it as the word and"],
  ["double-quote", /"/, "double quote (a JSON or code string): use single quotes or none"],
];

// Multi-character shapes: web addresses, file names, IP addresses, host:port, command flags, call syntax.
const SHAPE_RULES: ReadonlyArray<readonly [rule: string, pattern: RegExp, message: string]> = [
  ["url", /\b(?:https?|ftp|file|ssh|git):|www\./i, "web address: say what the page is about instead"],
  ["dotted-name", /[A-Za-z0-9]\.[A-Za-z][A-Za-z0-9]*/, "dotted name (a file name, a module or a domain): write it in words"],
  ["ip-address", /\b\d{1,3}(?:\.\d{1,3}){3}\b/, "IP address: write it in words"],
  ["host-port", /[A-Za-z]:\d/, "name with a colon and a number (host:port): write it in words"],
  ["command-flag", /(?:^|\s)--?[A-Za-z]/, "command-line flag: write what it does in words"],
  ["call-syntax", /\w\(|\(\)/, "call syntax like name(...): write it in words"],
  ["double-space", /  /, "double space: write one space between words"],
  ["edge-space", /^\s|\s$/, "leading or trailing space: start and end with a word"],
];

const LETTER = /[A-Za-z]/;

function sentenceReasons(sentence: string, index: number): Reason[] {
  const where = `sentence ${index + 1}`;
  const out: Reason[] = [];
  if (!LETTER.test(sentence)) out.push({ rule: "no-words", message: `${where} has no words` });
  if (sentence.length > MAX_SENTENCE_CHARS) {
    out.push({ rule: "sentence-length", message: `${where} is longer than ${MAX_SENTENCE_CHARS} characters: split it with full stops` });
  }
  if (/^\d{1,2}[.)]/.test(sentence)) out.push({ rule: "numbered-list", message: `${where} starts like a numbered list: write it as a sentence` });
  if (/^[-+]/.test(sentence)) out.push({ rule: "bullet", message: `${where} starts like a bullet: write it as a sentence` });
  return out;
}

// Splits at a run of . ! ? that is followed by one space or the end. The space is dropped and nothing else
// changes, so sentences.join(" ") equals the input for every text that passed the spacing rules.
export function splitSentences(text: string): string[] {
  const out: string[] = [];
  let start = 0;
  for (const match of text.matchAll(/[.!?]+(?= |$)/g)) {
    const end = (match.index ?? 0) + match[0].length;
    if (end === text.length) break;
    out.push(text.slice(start, end));
    start = end + 1;
  }
  out.push(text.slice(start));
  return out;
}

export function validateSpeech(text: unknown): Verdict {
  if (typeof text !== "string") return fail([{ rule: "type", message: "text must be a string" }]);
  if (text.trim() === "") return fail([{ rule: "empty", message: "text is empty" }]);

  const reasons: Reason[] = [];
  if (text.length > MAX_CHARS) {
    reasons.push({ rule: "length", message: `more than ${MAX_CHARS} characters (${text.length}): say less` });
  }

  for (const ch of text) {
    const cp = ch.codePointAt(0) ?? 0;
    if (cp === 0x0a || cp === 0x0d) {
      reasons.push({ rule: "newline", message: "line break: speak one line, no line breaks" });
      break;
    }
    if (cp === 0x09 || cp < 0x20 || cp === 0x7f) {
      reasons.push({ rule: "control", message: `control character U+${cp.toString(16).toUpperCase().padStart(4, "0")}` });
      break;
    }
  }

  for (const ch of text) {
    const cp = ch.codePointAt(0) ?? 0;
    if (cp <= 0x7e || EMOJI_ALLOWLIST.includes(ch)) continue;
    if (/\p{Extended_Pictographic}|\p{Regional_Indicator}|\p{Emoji_Modifier}/u.test(ch)) {
      reasons.push({ rule: "emoji", message: "emoji (only the check mark and the cross mark are allowed): write it in words" });
    } else {
      reasons.push({ rule: "non-ascii", message: `non-ASCII character U+${cp.toString(16).toUpperCase().padStart(4, "0")}: plain English letters only` });
    }
    break;
  }

  for (const [rule, pattern, message] of CHAR_RULES) if (pattern.test(text)) reasons.push({ rule, message });
  for (const [rule, pattern, message] of SHAPE_RULES) if (pattern.test(text)) reasons.push({ rule, message });

  for (const match of text.matchAll(/\d[\d,.]*\d|\d/g)) {
    if (match[0].replace(/\D/g, "").length > 12) {
      reasons.push({ rule: "long-number", message: "a number longer than 12 digits: round it or say it in words" });
      break;
    }
  }

  for (const match of text.matchAll(/[A-Za-z0-9+=]{16,}/g)) {
    if (match[0].length >= 24 || /\d/.test(match[0])) {
      reasons.push({ rule: "long-token", message: "a long token (a hash, a key or an id): say what it is in words" });
      break;
    }
  }

  if (/(.)\1{4,}/.test(text)) reasons.push({ rule: "flood", message: "five or more repeated characters: write it normally" });

  const sentences = splitSentences(text);
  if (sentences.length > MAX_SENTENCES) {
    reasons.push({ rule: "sentence-count", message: `more than ${MAX_SENTENCES} sentences (${sentences.length}): summarise` });
  }
  sentences.forEach((sentence, index) => reasons.push(...sentenceReasons(sentence, index)));

  // One reason per rule. The first few are enough for the model to fix the text.
  const unique = [...new Map(reasons.map((r) => [r.rule, r])).values()];
  if (unique.length === 0) return { ok: true, sentences };
  return fail(unique.slice(0, MAX_REASONS));
}

function fail(reasons: Reason[]): Verdict {
  return { ok: false, reasons };
}
