// Shared types of reuse_scout. Every module in extensions/reuse-scout imports from here.
export type Stack = string; // "rust" | "node" | "python" | any label; stacks other than rust/node/python search GitHub and Gemini only.
export interface PartSpec {
  name: string; // short label, e.g. "PDF text extraction"
  role: string; // what this part must do, one sentence
  candidates?: string[]; // names the caller knows for this part: crate or npm or PyPI names, or owner/repo or GitHub URLs; verified live by the tool
}
export type Source = "crates" | "npm" | "pypi" | "github" | "gemini";
export type Verdict = "BORROW" | "KITBASH" | "WRITE";
export interface Candidate {
  source: Source; // where it was found
  name: string; // crate, npm or PyPI package name, or owner/repo
  url: string; // canonical https URL
  repo?: string; // owner/repo of the source code, when known
  description?: string;
  license?: string; // SPDX expression as published; absent when unknown
  lastRelease?: string; // ISO-8601 date of the last release or push, when known
  stars?: number; // GitHub stars
  downloads?: number; // registry downloads (crates, npm last week, PyPI last week)
  archived?: boolean;
  fork?: boolean;
  verified: boolean; // true only when a live lookup confirmed the candidate exists
  named?: boolean; // true when the caller named it (its fit is not measured by keywords)
  dropReason?: string; // set when dropped: "does not exist", "archived", "license not allowed", ...
}
export interface ScoredCandidate extends Candidate {
  score: number; // 0..1, deterministic (score.ts); 0 when unusable
  fit: number; // 0..1, share of the part's keywords found in the candidate name and description
  maintained: boolean; // last release or push within 365 days
  licenseOk: boolean; // license allowed by the policy
  reasons: string[]; // short human-readable reasons, in order
}
export interface PartResult {
  part: PartSpec;
  verdict: Verdict;
  reasons: string[];
  top: ScoredCandidate[]; // at most 3, best first, usable candidates only
}
export interface ScoutRequest {
  goal: string;
  stack: Stack;
  parts?: PartSpec[];
  license_policy?: string[]; // allowed SPDX ids; default: DEFAULT_ALLOW in policy.ts
}
export type Fetch = typeof fetch;
export type Clock = () => number; // epoch milliseconds
// Runs `gh` with these args and resolves its stdout; rejects with an Error (no secrets, no URLs with tokens) on failure.
export type GhRunner = (args: string[]) => Promise<string>;
