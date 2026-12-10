// Finds the verify command and the test runner family. Pure: no Pi imports.
// A command runs with spawn and no shell, so it must be plain words that match a known runner form.

export type Family = "pytest" | "go" | "cargo" | "js";

export interface Runner {
  // The words of the command, joined by one space.
  command: string;
  program: string;
  args: string[];
  family: Family;
}

const FORMS: readonly { words: readonly string[]; family: Family }[] = [
  { words: ["pytest"], family: "pytest" },
  { words: ["python", "-m", "pytest"], family: "pytest" },
  { words: ["python3", "-m", "pytest"], family: "pytest" },
  { words: ["npm", "test"], family: "js" },
  { words: ["pnpm", "test"], family: "js" },
  { words: ["yarn", "test"], family: "js" },
  { words: ["go", "test"], family: "go" },
  { words: ["cargo", "test"], family: "cargo" },
  { words: ["node", "--test"], family: "js" },
  { words: ["jest"], family: "js" },
  { words: ["vitest"], family: "js" },
];

// The shell metacharacters, plus newlines.
const METACHARS = /[;&|<>`$(){}\r\n]/;
// Plain words only. Quotes, backslashes and globs are rejected, not parsed.
const WORD = /^[A-Za-z0-9_@%+=:,./-]+$/;
const BACKTICKED = /`([^`\r\n]+)`/g;

// The runner for one command string, or null when it has a metacharacter, a non-plain word or no known form.
export function parseRunner(text: string): Runner | null {
  if (METACHARS.test(text)) return null;
  const words = text.trim().split(/\s+/).filter((w) => w !== "");
  if (words.length === 0 || !words.every((w) => WORD.test(w))) return null;
  const form = FORMS.find((f) => f.words.every((w, i) => words[i] === w));
  if (!form) return null;
  return { command: words.join(" "), program: words[0], args: words.slice(1), family: form.family };
}

// The first backticked span of a prompt that parses as a runner, or null.
export function runnerFromPrompt(text: string): Runner | null {
  for (const match of text.matchAll(BACKTICKED)) {
    const runner = parseRunner(match[1]);
    if (runner) return runner;
  }
  return null;
}

// Source order: the setting, then the environment, then the first prompt. The first non-empty of the first two decides.
// If it does not parse, there is no command. Nothing falls through to the prompt.
export function pickRunner(configured: string | null | undefined, env: string | undefined, prompt: Runner | null): Runner | null {
  const explicit = [configured, env].map((v) => v?.trim() ?? "").find((v) => v !== "");
  if (explicit !== undefined) return parseRunner(explicit);
  return prompt;
}

const TEST_BASENAMES = [/^test_.*\.py$/, /_test\.py$/, /\.test\./, /\.spec\./, /_test\.go$/];

// True for a test file: test_*.py, *_test.py, *.test.*, *.spec.*, *_test.go, or anything under a tests/ directory.
export function isTestPath(path: string): boolean {
  const parts = path.replace(/^@/, "").replace(/\\/g, "/").split("/");
  const base = parts[parts.length - 1];
  if (TEST_BASENAMES.some((r) => r.test(base))) return true;
  return parts.slice(0, -1).includes("tests");
}
