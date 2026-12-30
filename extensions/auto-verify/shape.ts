// Shapes test output for the model: the failed test names, the first failure blocks and the summary, within a cap.
// Short output is returned as it is. Output from an unknown runner is returned as it is. Pure: no Pi imports.
import type { Family } from "./detect.ts";

export const SHAPE_CAP = 1500;
const MAX_BLOCKS = 2;
const BLOCK_CAP = 600;
const MAX_NAMES = 20;
const TAIL_LINES = 10;
const NOTICE = "\n[auto-verify: output shortened]";

interface Rules {
  // The first line of a failure block.
  start: RegExp;
  // A line that closes a block, besides the next block start and the summary.
  stop?: RegExp;
  // Takes the indented lines just above the start line too. go prints a test's log before its FAIL line.
  leading?: boolean;
  // Summary lines. They are kept at the end.
  summary: RegExp;
  // The failed test name on a line, if the line names one.
  name(line: string): string | undefined;
}

const RULES: Record<Family, Rules> = {
  pytest: {
    start: /^_{3,} .+ _{3,}\s*$/,
    stop: /^=+ .* =+\s*$/,
    summary: /^=+ .*\b(?:passed|failed|errors?|no tests ran)\b.* =+\s*$/,
    name: (line) => line.match(/^FAILED (\S+)/)?.[1],
  },
  go: {
    start: /^--- FAIL: /,
    leading: true,
    stop: /^\S/,
    summary: /^(?:FAIL|ok|PASS)\b/,
    name: (line) => line.match(/^--- FAIL: (\S+)/)?.[1],
  },
  cargo: {
    start: /^---- .+ stdout ----\s*$/,
    stop: /^(?:failures:|test result:)/,
    summary: /^test result: /,
    name: (line) => line.match(/^---- (.+) stdout ----\s*$/)?.[1] ?? line.match(/^test (\S+) \.\.\. FAILED$/)?.[1],
  },
  js: {
    start: /^\s*(?:✖|×|✕|●|not ok\b)/,
    summary: /^ℹ (?:tests|suites|pass|fail|cancelled|skipped|todo|duration_ms)\b|^\s*(?:Tests|Test Suites|Test Files)\b.*\d/,
    name: (line) => line.match(/^\s*(?:✖|×|✕|●|not ok \d+ -)\s*(.+?)(?:\s+\(\d+(?:\.\d+)?m?s\))?\s*$/)?.[1],
  },
};

// The failed test names in the output, in order, without repeats.
export function failedNames(family: Family, text: string): string[] {
  const rules = RULES[family];
  const names = text.split("\n").map((l) => rules.name(l)).filter((n): n is string => n !== undefined);
  return [...new Set(names)];
}

// Pass and fail counts from the runner's summary lines, or null when the output has none (go test, for one).
export function resultCounts(family: Family, text: string): { pass: number; fail: number } | null {
  const rules = RULES[family];
  let pass = 0;
  let fail = 0;
  let found = false;
  for (const line of text.split("\n")) {
    // pytest -q prints its summary without the === frame.
    if (!rules.summary.test(line) && !/^\s*=*\s*\d+ (?:passed|failed|errors?)\b/.test(line)) continue;
    for (const m of line.matchAll(/(\d+) passed\b/g)) {
      pass += Number(m[1]);
      found = true;
    }
    for (const m of line.matchAll(/(\d+) (?:failed|errors?)\b/g)) {
      fail += Number(m[1]);
      found = true;
    }
    // node --test prints "ℹ pass 2" and "ℹ fail 0".
    const nodePass = line.match(/^ℹ pass\s+(\d+)/);
    if (nodePass) {
      pass += Number(nodePass[1]);
      found = true;
    }
    const nodeFail = line.match(/^ℹ fail\s+(\d+)/);
    if (nodeFail) {
      fail += Number(nodeFail[1]);
      found = true;
    }
  }
  return found ? { pass, fail } : null;
}

function blocksOf(lines: string[], rules: Rules): string[][] {
  const blocks: string[][] = [];
  let open: string[] | null = null;
  // Lines before this index already belong to a block, or closed one.
  let claimed = 0;
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (rules.start.test(line)) {
      let from = i;
      if (rules.leading) {
        while (from > claimed && /^\s/.test(lines[from - 1])) from--;
      }
      open = lines.slice(from, i + 1);
      blocks.push(open);
      claimed = i + 1;
    } else if (rules.summary.test(line) || rules.stop?.test(line)) {
      open = null;
      claimed = i + 1;
    } else if (open) {
      open.push(line);
      claimed = i + 1;
    }
  }
  return blocks.map((block) => {
    const out = [...block];
    while (out.length > 0 && out[out.length - 1].trim() === "") out.pop();
    return out;
  });
}

function lastLines(lines: string[], n: number): string[] {
  return lines.filter((l) => l.trim() !== "").slice(-n).map((l) => l.trimEnd());
}

// The shaped text for one run. family is null for an unknown runner, and then the text is returned unchanged.
export function shapeTestOutput(family: Family | null, text: string, cap = SHAPE_CAP): string {
  if (family === null || text.length <= cap) return text;
  const rules = RULES[family];
  const lines = text.split("\n");
  const names = [...new Set(lines.map((l) => rules.name(l)).filter((n): n is string => n !== undefined))];
  const blocks = blocksOf(lines, rules);
  const detailed = blocks.filter((b) => b.length > 1);
  const chosen = (detailed.length > 0 ? detailed : blocks).slice(0, MAX_BLOCKS).map((b) => b.join("\n").slice(0, BLOCK_CAP));
  const summary = [...new Set(lines.filter((l) => rules.summary.test(l)).map((l) => l.trimEnd()))];
  const tailSummary = summary.length > 0 ? summary : lastLines(lines, 1);

  const parts: string[] = [];
  if (names.length > 0) {
    const shown = names.slice(0, MAX_NAMES).join(", ");
    const more = names.length > MAX_NAMES ? ` (+${names.length - MAX_NAMES} more)` : "";
    parts.push(`Failed: ${shown}${more}`);
  }
  if (chosen.length > 0) {
    parts.push(...chosen, ...tailSummary);
  } else if (names.length > 0) {
    parts.push(...tailSummary);
  } else if (summary.length > 0) {
    parts.push(...summary);
  } else {
    parts.push(lastLines(lines, TAIL_LINES).join("\n"));
  }

  const out = parts.join("\n");
  return out.length <= cap ? out : `${out.slice(0, cap - NOTICE.length)}${NOTICE}`;
}
