// Test fixtures for thinking-guard. Seeded, so every run sees the same text.

// Mulberry32: small seeded PRNG.
export function rng(seed: number): () => number {
  let s = seed >>> 0;
  return () => {
    s = (s + 0x6d2b79f5) >>> 0;
    let t = s;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const FUNCTION_WORDS =
  "the a of to and in that it is was for on are with as this be by not but they we can should check value file config model answer tool run result because if then so when where which there here else first last again maybe perhaps unless since while after before under over between without within".split(
    " ",
  );

// Reasoning-like prose with distinct content. Pseudo-words make 5-gram repeats very unlikely.
export function prose(length: number, seed = 1): string {
  const rand = rng(seed);
  const pseudo = (): string => {
    const len = 3 + Math.floor(rand() * 6);
    let w = "";
    for (let i = 0; i < len; i++) w += String.fromCharCode(97 + Math.floor(rand() * 26));
    return w;
  };
  let out = "";
  while (out.length < length) {
    const words = 6 + Math.floor(rand() * 11);
    const parts: string[] = [];
    for (let i = 0; i < words; i++) {
      parts.push(rand() < 0.5 ? FUNCTION_WORDS[Math.floor(rand() * FUNCTION_WORDS.length)] ?? "the" : pseudo());
    }
    const end = rand() < 0.1 ? ".\n" : rand() < 0.1 ? "? " : ". ";
    out += parts.join(" ") + end;
  }
  return out.slice(0, length);
}

// Lists of similar lines: same shape, different values. Real code and config dumps look like this.
export function numberedList(length: number): string {
  let out = "";
  for (let i = 0; out.length < length; i++) out += `  - item ${i}: value ${(i * 7919) % 1009} ok\n`;
  return out.slice(0, length);
}

export function caseTable(length: number): string {
  let out = "";
  for (let i = 0; out.length < length; i++) {
    out += `    case ${i}: return table[${i}] + offset(${(i * 31) % 97});\n`;
  }
  return out.slice(0, length);
}

// Calls that differ only in a name and a number on each line.
export function namedCalls(length: number): string {
  let out = "";
  const names = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike".split(" ");
  for (let i = 0; out.length < length; i++) {
    out += `  setField("${names[i % names.length]}${i}", ${(i * 13) % 101});\n`;
  }
  return out.slice(0, length);
}

export const LOOP_LINE = "Let me check the config file again and see if it matches. ";
