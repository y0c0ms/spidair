// Verdict model: BORROW, KITBASH or WRITE per part, from the scored candidates. Pure.
import type { PartResult, PartSpec, ScoredCandidate, Verdict } from "./types.ts";

export const HARD_DOMAINS: readonly string[] = [
  "pdf", "timezone", "time zone", "tz", "oauth", "unicode", "codec", "encoding",
  "tls", "crypto", "certificate", "jwt", "zip", "font", "mime", "xml", "parser", "image",
];

// True when a hard-domain term starts a word in the part's name or role.
export function isHardDomain(part: PartSpec): boolean {
  const text = `${part.name} ${part.role}`.toLowerCase();
  return HARD_DOMAINS.some((term) => {
    const escaped = term.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    return new RegExp(`(^|[^a-z0-9])${escaped}`).test(text);
  });
}

// Credible: popular enough to borrow as is (100+ stars or 5000+ downloads), or a close fit that is maintained.
export function isCredible(c: ScoredCandidate): boolean {
  return (c.stars ?? 0) >= 100 || (c.downloads ?? 0) >= 5000 || (c.fit >= 0.5 && c.maintained);
}

// Usable named candidates (caller-named and verified) rank first, then search-found ones; each group by score desc.
// Stable: equal scores keep their input order.
export function rankCandidates(scored: ScoredCandidate[]): ScoredCandidate[] {
  const usable = scored.filter((c) => c.score > 0);
  const named = usable.filter((c) => c.named === true && c.verified).sort((a, b) => b.score - a.score);
  const found = usable.filter((c) => !(c.named === true && c.verified)).sort((a, b) => b.score - a.score);
  return [...named, ...found];
}

export function decide(part: PartSpec, scored: ScoredCandidate[]): PartResult {
  const top = rankCandidates(scored).slice(0, 3);
  if (top.length === 0) {
    return { part, verdict: "WRITE", reasons: ["no usable candidate"], top: [] };
  }
  const best = top[0];
  const facts = `best: ${best.name}, fit ${best.fit.toFixed(2)}, score ${best.score.toFixed(3)}, ${best.maintained ? "maintained" : "not maintained"}`;
  const hard = isHardDomain(part);
  const credible = isCredible(best);

  // BORROW: a credible best that is named or covers the part well enough, with a good score;
  // or, in a hard domain, a credible best with some fit.
  const borrow =
    (credible && (best.named === true || best.fit >= 0.5) && best.score >= 0.6) ||
    (hard && credible && best.fit >= 0.3);
  if (borrow) {
    return { part, verdict: "BORROW", reasons: [`borrow ${best.name}`, facts], top };
  }
  // KITBASH: some fit, or a named candidate that is not credible enough to borrow.
  if (best.fit >= 0.25 || best.named === true) {
    const reasons = [`kitbash ${best.name}`, facts];
    if (best.fit >= 0.5 && best.score >= 0.6) {
      reasons.unshift("best fit covers the part but it has few stars or downloads: adapt the approach");
    }
    return { part, verdict: "KITBASH", reasons, top };
  }
  return { part, verdict: "WRITE", reasons: ["no candidate covers the part", facts], top };
}

// The glue rule: when no part is WRITE, one synthetic part is APPENDED as WRITE: the wiring of the parts is ours.
// The other parts keep their verdicts (a BORROW is never flipped).
export const GLUE_PART: PartSpec = { name: "integration glue", role: "wire the chosen parts together for this goal" };

export function enforceWrite(results: PartResult[]): PartResult[] {
  if (results.length === 0) return [];
  if (results.some((r) => r.verdict === "WRITE")) return [...results];
  const glue: PartResult = {
    part: GLUE_PART,
    verdict: "WRITE" as Verdict,
    reasons: ["our code: the wiring of the parts above into this goal (the WRITE that is always ours)"],
    top: [],
  };
  return [...results, glue];
}
