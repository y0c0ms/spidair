#!/usr/bin/env node
// Writes the Node reference fixtures for the Rust prompt frame: one JSON file per scenario, width and icon mode.
// The Node code is the spec and is only read here: renderFooter and glyphsFor from the harness status line, and the
// scenario list of tools/preview-footer.mjs (scenariosFor) plus the extra cases below.
// Usage: node --experimental-strip-types engine/tools/prompt-frame-golden.mjs
// HARNESS env selects the harness checkout (default ~/projects/spidair-dev). Output is deterministic: rerunning
// rewrites the same bytes. The output directory holds only generated files and is cleared first.
import { readdirSync, rmSync, mkdirSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const OUT = join(HERE, "..", "crates", "spidair-tui", "tests", "golden", "prompt_frame");
const HARNESS = process.env.HARNESS || join(homedir(), "projects", "spidair");
const COLS = [200, 120, 80, 60];
const ICONS = ["unicode", "ascii"];

const fmt = (path) => import(pathToFileURL(join(HARNESS, path)).href);
const { renderFooter } = await fmt("extensions/status-line/format.ts");
const { glyphsFor } = await fmt("extensions/status-line/icons.ts");
const { scenariosFor } = await import(pathToFileURL(join(HARNESS, "tools", "preview-footer.mjs")).href);

const slug = (s) => s.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
const LEVELS = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
const LONG_MODEL = "claude-opus-5-5-extended-thinking-preview-build-2026-06-01-with-a-long-suffix";

// Plain segments as the Rust fixture reads them: [text, color] or [text, color, true] when bold.
const seg = (s) => (s.bold === true ? [s.text, s.color, true] : [s.text, s.color]);

// Cases beyond preview-footer.mjs. Each starts from the preview's idle input so the shared fields stay the same.
function extraCases(g, idle) {
  const with_ = (over) => ({ ...idle, ...over });
  const operator = {
    model: "claude-opus-5-5",
    thinking: "medium",
    cwdLabel: "~/ops-folder12",
    git: { branch: "main", dirty: 7 },
    pulse: false,
    totals: { input: 10, output: 1200, cost: 245.223 },
    latest: { input: 0, cacheRead: 1200, cacheWrite: 0 },
    context: { tokens: 35000, window: 100000, percent: 35 },
    contextWarnPct: 70,
    lastRunMs: 17000,
    swarm: { total: 18, blocked: 0 },
    local: false,
    showTtft: false,
  };
  return [
    { name: "operator 200 cols", input: operator },
    ...LEVELS.map((level) => ({ name: `thinking ${level} long model`, input: with_({ model: LONG_MODEL, thinking: level }) })),
    { name: "model name over top budget", input: with_({ model: LONG_MODEL }) },
    { name: "scrolled up", input: with_({ scrolledUp: true }) },
    { name: "quit armed", input: with_({ quitArmed: true }) },
    { name: "showTtft with timing", input: with_({ showTtft: true, timing: { ttftMs: 640 } }) },
    { name: "thinking tokens running", input: with_({ working: { frame: 1, elapsedMs: 12000 }, thinkingTokens: 2400 }) },
    { name: "no git branch", input: with_({ git: { dirty: 0 } }) },
    { name: "local provider", input: with_({ local: true }) },
    { name: "context percent null", input: with_({ context: { tokens: null, window: 100000, percent: null } }) },
    { name: "swarm total 0", input: with_({ swarm: { total: 0, blocked: 0 } }) },
    { name: "working frame 3 65s", input: with_({ working: { frame: 3, elapsedMs: 65000 } }) },
  ];
}

function main() {
  const cases = [];
  for (const icons of ICONS) {
    const g = glyphsFor(icons);
    const pre = scenariosFor(g).map((sc) => ({ name: sc.title, input: sc.input }));
    const idle = pre[0].input;
    for (const sc of [...pre, ...extraCases(g, idle)]) cases.push({ ...sc, icons, g });
  }

  mkdirSync(OUT, { recursive: true });
  for (const f of readdirSync(OUT)) if (f.endsWith(".json")) rmSync(join(OUT, f));

  let count = 0;
  for (const c of cases) {
    for (const cols of COLS) {
      const [top, bottom] = renderFooter(c.input, cols, c.g);
      const doc = {
        name: c.name,
        cols,
        icons: c.icons,
        input: c.input,
        top: top.map(seg),
        bottom: bottom.map(seg),
      };
      writeFileSync(join(OUT, `${slug(c.name)}-${cols}-${c.icons}.json`), `${JSON.stringify(doc, null, 2)}\n`);
      count++;
    }
  }
  console.log(`wrote ${count} fixtures to ${OUT}`);
}

main();
