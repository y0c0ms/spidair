// Test helpers: reads a folder tree from disk. Used only by the *.test.ts files.
import { readFileSync, readdirSync, statSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { join, sep } from "node:path";
import type { SkillFile } from "./files.ts";

export const FIXTURES = fileURLToPath(new URL("./fixtures/", import.meta.url));

// Every regular file under dir, as paths relative to dir, sorted.
export function readTree(dir: string): SkillFile[] {
  const out: SkillFile[] = [];
  for (const rel of readdirSync(dir, { recursive: true }) as string[]) {
    if (!statSync(join(dir, rel)).isFile()) continue;
    out.push({ path: rel.split(sep).join("/"), text: readFileSync(join(dir, rel), "utf8") });
  }
  return out.sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0));
}

export function loadSkill(name: string): SkillFile[] {
  return readTree(join(FIXTURES, "skills", name));
}

export function loadText(relative: string): string {
  return readFileSync(join(FIXTURES, relative), "utf8");
}
