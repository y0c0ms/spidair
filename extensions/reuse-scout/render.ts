// Text output: the split instruction for the calling agent and the markdown report. Pure.
import type { PartResult, ScoredCandidate } from "./types.ts";

export function splitInstruction(goal: string, stack: string): string {
  return [
    `Split this goal into 3 to 6 parts, each with a short "name" and a one-sentence "role".`,
    `Goal: ${JSON.stringify(goal)} (stack: ${stack}).`,
    `Then call reuse_scout again with the same goal, the same stack and "parts" set to that array.`,
  ].join("\n");
}

export function renderReport(
  goal: string,
  stack: string,
  results: PartResult[],
  meta: { cached: boolean; generatedAt: string },
): string {
  const lines: string[] = [];
  lines.push(`# reuse_scout: ${goal}`);
  lines.push("");
  lines.push(`Stack: ${stack} · cached: ${meta.cached ? "yes" : "no"} · generated ${meta.generatedAt}`);
  for (const r of results) {
    lines.push("");
    lines.push(`### ${r.part.name}: ${r.verdict}`);
    for (const reason of r.reasons) lines.push(`- ${reason}`);
    for (const c of r.top.slice(0, 3)) lines.push(candidateLine(c));
  }
  if (!results.some((r) => r.verdict === "WRITE")) {
    lines.push("");
    lines.push("Note: WRITE must appear at least once; no part is WRITE, re-split the goal if this is wrong.");
  }
  return lines.join("\n") + "\n";
}

function candidateLine(c: ScoredCandidate): string {
  const date = c.lastRelease ? c.lastRelease.slice(0, 10) : "-";
  const pop =
    c.stars !== undefined ? `${c.stars} stars` : c.downloads !== undefined ? `${c.downloads} downloads` : "-";
  const why = `fit ${c.fit.toFixed(2)}, ${c.maintained ? "maintained" : "not maintained"}`;
  return `- [${c.name}](${c.url}) · ${c.license ?? "-"} · last release ${date} · ${pop} · ${why}`;
}
