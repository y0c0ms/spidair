// A shared unit helper: one literal const and one pure function.
export const SECOND_MS = 1000;

export function clampCount(n: number, max: number): number {
  return n > max ? max : n;
}

export function unitsNote(name: string): string {
  return `units: ${name}`;
}
