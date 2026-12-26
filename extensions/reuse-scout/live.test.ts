// Live reuse_scout run with the real registries, gh and gemini_answer. Skipped unless REUSE_SCOUT_LIVE is set.
import { test } from "node:test";
import assert from "node:assert/strict";
import { runScout } from "./pipeline.ts";

test("reuse_scout live", { skip: !process.env.REUSE_SCOUT_LIVE }, async () => {
  const out = await runScout({
    goal: "fuzzy text find in Rust",
    stack: "rust",
    parts: [
      {
        name: "fuzzy text find",
        role: "match a query against text lines with a fuzzy score",
      },
    ],
  });
  assert.match(out, /^### /m);
  assert.match(out, /BORROW|KITBASH|WRITE/);
}, { timeout: 180_000 });
