// Lean headless system prompt (docs/NIGHT-PLAN.md, W4). Pure text in, text out: no clock, no counters, so every request
// of a session sends the same prompt.

// The profile the launcher resolved. bin/spidair.mjs exports it into the Pi child (SPIDAIR_PROFILE).
export const PROFILE_VAR = "SPIDAIR_PROFILE";
export const HEADLESS = "headless";

export const LEAN_LINES = [
  "Batch independent read-only tool calls in one response.",
  "Do not re-read files you already have unless they changed.",
  "When verification passes, stop. Final reply: one short line.",
  "Use tool paths relative to the working directory, not absolute.",
] as const;

// Pi's documentation block: the <docs> element with its closing tag and the blank line after it.
const DOCS_BLOCK = /<docs>\n[\s\S]*?\n<\/docs>\n\n?/;
const TAIL = `\n\n${LEAN_LINES.join("\n")}`;

/**
 * The system prompt with Pi's documentation block removed and the efficiency lines appended.
 * Idempotent: applying it to its own output gives the same text.
 */
export function leanSystemPrompt(text: string): string {
  let body = text.replace(DOCS_BLOCK, "").trimEnd();
  if (body.endsWith(TAIL)) body = body.slice(0, -TAIL.length);
  return `${body}${TAIL}`;
}

/**
 * The lean prompt as section overrides: Pi's docs section shrinks to one line (a custom section with the same name
 * replaces the built-in one; an empty one would not) and the efficiency lines get their own section.
 */
export function leanSections(): Record<string, string> {
  return { docs: "Pi documentation is not needed in this run.", efficiency: LEAN_LINES.join("\n") };
}

/** True only for the headless profile. An unset or other profile keeps Pi's prompt. */
export function isHeadlessProfile(env: Record<string, string | undefined>): boolean {
  return env[PROFILE_VAR] === HEADLESS;
}
