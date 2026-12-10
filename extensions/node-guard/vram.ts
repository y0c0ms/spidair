// VRAM readings from the amdgpu sysfs files (values in bytes). Readable only on the workstation.
import { readFileSync } from "node:fs";

export const MIB = 1024 * 1024;

export interface Vram {
  usedMiB: number;
  totalMiB: number;
}

export function parseBytes(text: string): number | undefined {
  const t = text.trim();
  if (!/^\d+$/.test(t)) return undefined;
  return Number(t);
}

// Returns undefined when either file is missing, unreadable or not a number.
export function readVram(
  usedPath: string,
  totalPath: string,
  read: (path: string) => string = (path) => readFileSync(path, "utf8"),
): Vram | undefined {
  try {
    const used = parseBytes(read(usedPath));
    const total = parseBytes(read(totalPath));
    if (used === undefined || total === undefined || total === 0) return undefined;
    return { usedMiB: used / MIB, totalMiB: total / MIB };
  } catch {
    return undefined;
  }
}

// Free VRAM once `releasedMiB` (the models that would be unloaded) is given back.
export function freeAfterUnloadMiB(vram: Vram, releasedMiB: number): number {
  return vram.totalMiB - vram.usedMiB + releasedMiB;
}
