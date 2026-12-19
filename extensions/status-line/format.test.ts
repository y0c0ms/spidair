import { test } from "node:test";
import assert from "node:assert/strict";
import {
  computeTiming,
  contextColor,
  contextPercent,
  cutLine,
  fallbackLine,
  fmtCost,
  fmtElapsed,
  fmtRate,
  fmtTokens,
  fmtTtft,
  headerLine,
  lineWidth,
  parseModelState,
  parseThinking,
  renderFooter,
  SCROLL_HINT,
  type FooterInput,
  type Line,
} from "./format.ts";
import { glyphsFor, type Glyphs } from "./icons.ts";

const uni = glyphsFor("unicode");
const asc = glyphsFor("ascii");
const plain = (line: Line) => line.map((s) => s.text).join("");

const busy: FooterInput = {
  model: "claude-opus",
  thinking: "high",
  cwdLabel: "~/ops-folder12",
  git: { branch: "main", dirty: 7 },
  working: { frame: 5, elapsedMs: 33 * 60_000 },
  state: { state: "swapping", detail: "gemma" },
  pulse: true,
  totals: { input: 12_345, output: 678, cost: 1.5 },
  local: false,
  latest: { input: 1_000, cacheRead: 9_000, cacheWrite: 0 },
  context: { tokens: 420_000, window: 1_000_000, percent: 42 },
  contextWarnPct: 70,
  timing: { ttftMs: 600, decodeTps: 52 },
  thinkingTokens: 3200,
  showTtft: false,
};

const idle: FooterInput = {
  model: "m",
  thinking: "off",
  cwdLabel: "~/x",
  git: { dirty: 0 },
  pulse: false,
  totals: { input: 0, output: 0, cost: 0 },
  local: false,
  context: { tokens: null, window: 0, percent: null },
  contextWarnPct: 70,
  showTtft: false,
};

test("fmtTokens: plain, k and M suffixes without rounding into the wrong unit", () => {
  assert.equal(fmtTokens(0), "0");
  assert.equal(fmtTokens(999), "999");
  assert.equal(fmtTokens(1000), "1k");
  assert.equal(fmtTokens(1234), "1.2k");
  assert.equal(fmtTokens(9999), "10k");
  assert.equal(fmtTokens(128_000), "128k");
  assert.equal(fmtTokens(999_499), "999k");
  assert.equal(fmtTokens(999_500), "1M");
  assert.equal(fmtTokens(1_234_567), "1.2M");
  assert.equal(fmtTokens(-5), "0");
  assert.equal(fmtTokens(Number.NaN), "0");
});

test("fmtElapsed, fmtTtft, fmtRate, fmtCost: cost is plain dollars, the rate a bare number", () => {
  assert.equal(fmtElapsed(42_000), "42s");
  assert.equal(fmtElapsed(33 * 60_000), "33m");
  assert.equal(fmtElapsed(65 * 60_000), "1h05m");
  assert.equal(fmtTtft(600), "0.6s");
  assert.equal(fmtTtft(80), "80ms");
  assert.equal(fmtRate(38.46), "38.5");
  assert.equal(fmtRate(120.4), "120");
  assert.equal(fmtCost(0.001), "$0.001");
  assert.equal(fmtCost(0), "$0.000");
});

test("contextPercent works for 1M and 128k windows", () => {
  assert.equal(contextPercent(420_000, 1_000_000), 42);
  assert.equal(contextPercent(100_000, 128_000), 78);
  assert.equal(contextPercent(0, 1_000_000), 0);
  assert.equal(contextPercent(null, 1_000_000), null);
  assert.equal(contextPercent(5000, 0), null);
});

test("context colour: warning above the threshold, error above 90, dim when unknown", () => {
  assert.equal(contextColor(71), "warning");
  assert.equal(contextColor(90), "warning");
  assert.equal(contextColor(91), "error");
  assert.equal(contextColor(null), "dim");
});

test("both border lines are exactly the terminal width at 120, 100, 80 and 60", () => {
  for (const width of [120, 100, 80, 60]) {
    const [top, bottom] = renderFooter(busy, width, uni);
    assert.equal(lineWidth(top), width, `top at ${width}`);
    assert.equal(lineWidth(bottom), width, `bottom at ${width}`);
  }
});

test("frame corners: top opens with the rounded corner and closes with its end, bottom mirrors it", () => {
  const [top, bottom] = renderFooter(busy, 120, uni);
  assert.ok(plain(top).startsWith("╭─ "), plain(top));
  assert.ok(plain(top).endsWith("─╮"), plain(top));
  assert.ok(plain(bottom).startsWith("╰─ "), plain(bottom));
  assert.ok(plain(bottom).endsWith("─╯"), plain(bottom));
});

test("top border: model with its thinking circle, state, folder, branch with untracked count, cost", () => {
  const [top] = renderFooter(busy, 120, uni);
  const t = plain(top);
  for (const part of ["claude-opus ▓ high", "= swapping: gemma", "/ ~/ops-folder12", "± main ?7", "$1.500"]) {
    assert.ok(t.includes(part), `${part} in ${t}`);
  }
});

test("top border: no view mode, no live timer, no context gauge, no cost icon", () => {
  const [top] = renderFooter(busy, 120, uni);
  const t = plain(top);
  assert.ok(!t.includes("¤"), t);
  assert.ok(!t.includes("▏"), t);
  assert.ok(!t.includes("▀ 33m"), "the live timer moved to the bottom border");
  assert.ok(!t.match(/clean|work|full/), t);
  assert.ok(!t.includes("42%"), "context shows only above the warning threshold");
});

test("bottom border: input, output, cache hit, speed and the live duration", () => {
  const [, bottom] = renderFooter(busy, 120, uni);
  const b = plain(bottom);
  for (const part of ["33m", "↑ 12k", "↓ 678", "~ 90%", "+ 3.2k", "» 52"]) {
    assert.ok(b.includes(part), `${part} in ${b}`);
  }
  assert.ok(!b.includes("t/s"), "no unit on the speed");
  assert.ok(!b.includes("⇣") && !b.includes("⇡"), "cache read and write are gone");
  assert.ok(!b.includes("t"), "time to first token is off by default");
});

test("duration is one field: live while working, frozen to the last answer after the run", () => {
  const [, live] = renderFooter({ ...busy, working: { frame: 0, elapsedMs: 90_000 }, lastRunMs: 5_000 }, 120, uni);
  assert.ok(plain(live).includes(`${uni.spinner[0]} 1m`), plain(live));
  const [, frozen] = renderFooter({ ...busy, working: undefined, lastRunMs: 42_000 }, 120, uni);
  assert.ok(plain(frozen).includes(`${uni.duration} 42s`), plain(frozen));
  const [, none] = renderFooter({ ...busy, working: undefined, lastRunMs: undefined }, 120, uni);
  assert.ok(plain(none).includes(`${uni.duration} 0s`), plain(none));
});

test("time to first token appears in the bottom border only when showTtft is on", () => {
  const [, off] = renderFooter({ ...busy, working: undefined, showTtft: false }, 120, uni);
  assert.ok(!plain(off).includes("t 0.6s"), plain(off));
  const [, on] = renderFooter({ ...busy, working: undefined, showTtft: true }, 120, uni);
  assert.ok(plain(on).includes("t 0.6s"), plain(on));
});

test("speed: the dash when no rate is measured, the bare number otherwise", () => {
  const short = computeTiming({ startMs: 0, firstTokenMs: 100, endMs: 140, outputTokens: 4 });
  const [, shortBottom] = renderFooter({ ...busy, timing: short }, 120, uni);
  assert.ok(plain(shortBottom).includes("» -"), plain(shortBottom));
  const [, longBottom] = renderFooter({ ...busy, timing: { ttftMs: 100, decodeTps: 42 } }, 120, uni);
  assert.ok(plain(longBottom).includes("» 42"), plain(longBottom));
  assert.ok(!plain(longBottom).includes("t/s"));
});

test("degradation: at 80 every number fits on the bottom border", () => {
  const [, bottom] = renderFooter({ ...busy, working: undefined, lastRunMs: 42_000 }, 80, uni);
  const b = plain(bottom);
  for (const part of ["↑ 12k", "↓ 678", "~ 90%", "» 52"]) assert.ok(b.includes(part), b);
});

test("degradation: at 60 the top keeps the model and the state, the bottom keeps input and output", () => {
  const [top, bottom] = renderFooter(busy, 60, uni);
  assert.ok(plain(top).includes("claude-opus"), plain(top));
  assert.ok(plain(bottom).includes("↑ 12k"), plain(bottom));
  assert.ok(plain(bottom).includes("↓ 678"), plain(bottom));
});

test("a very narrow terminal shortens the model name instead of wrapping", () => {
  const [top] = renderFooter({ ...idle, model: "claude-opus-4-7-extremely-long" }, 24, uni);
  assert.equal(lineWidth(top), 24);
  assert.ok(plain(top).includes("…"), plain(top));
});

test("thinking off shows the off glyph, no thinking tokens without the channel", () => {
  const [top, bottom] = renderFooter(idle, 120, uni);
  assert.ok(plain(top).includes("· off"), plain(top));
  assert.ok(!plain(bottom).includes("+"), plain(bottom));
});

test("thinking fills step up: quarter, half, three quarters, full, red full", () => {
  // Minimal and low share the quarter circle by design; the colour tells them apart.
  const fills = (["off", "minimal", "low", "medium", "high", "xhigh", "max"] as const).map((level) => uni.thinkingLevel[level]);
  assert.equal(uni.thinkingLevel.minimal, ".", "minimal is a dot");
  assert.equal(uni.thinkingLevel.low, "\u2591", "low is a light shade");
  assert.equal(uni.thinkingLevel.medium, "\u2592", "medium is a medium shade");
  assert.equal(uni.thinkingLevel.high, "\u2593", "high is a dark shade");
  assert.equal(uni.thinkingLevel.xhigh, "\u2588", "xhigh is a full block");
  assert.equal(uni.thinkingLevel.max, "\u2588", "max is a full block (the same as xhigh: the unicode set has no fifth fill)");
  assert.equal(new Set(fills).size, 6, fills.join(" "));
  const [top] = renderFooter({ ...busy, thinking: "xhigh" }, 120, uni);
  assert.ok(plain(top).includes(`${uni.thinkingLevel.xhigh} xhigh`), plain(top));
});

test("model without reasoning shows no thinking glyph", () => {
  const { thinking: _omit, ...noReason } = busy;
  const [top] = renderFooter(noReason, 120, uni);
  assert.ok(plain(top).includes("claude-opus"), plain(top));
  assert.ok(!plain(top).includes("high"), plain(top));
});

test("cost: a cloud model shows its cost even with none yet, and only a local provider says local", () => {
  const [top] = renderFooter({ ...busy, totals: { ...busy.totals, cost: 0 } }, 120, uni);
  assert.ok(plain(top).includes("$0.000"), plain(top));
  assert.ok(!plain(top).includes("local"), plain(top));
  const [localTop] = renderFooter({ ...busy, local: true, totals: { ...busy.totals, cost: 0 } }, 120, uni);
  assert.equal(localTop.find((s) => s.text === "local")?.color, "dim");
});

test("cache hit shows a dash when the latest response had no input", () => {
  const [, bottom] = renderFooter({ ...busy, latest: { input: 0, cacheRead: 0, cacheWrite: 0 } }, 120, uni);
  assert.ok(plain(bottom).includes("~ -"), plain(bottom));
});

test("pulse: bold on loading and blocked only, and only in the on phase", () => {
  const stateSeg = (input: FooterInput) => {
    const [top] = renderFooter(input, 120, uni);
    return top.find((s) => s.text === "loading: x" || s.text === "blocked");
  };
  const loadingOn = stateSeg({ ...busy, state: { state: "loading", detail: "x" }, pulse: true });
  const loadingOff = stateSeg({ ...busy, state: { state: "loading", detail: "x" }, pulse: false });
  assert.equal(loadingOn?.bold, true);
  assert.equal(loadingOff?.bold, false);
  const blocked = stateSeg({ ...busy, state: { state: "blocked" }, pulse: true });
  assert.equal(blocked?.bold, true);
});

test("dirty count shows only when non-zero; no branch, no branch item", () => {
  const [top] = renderFooter({ ...busy, git: { branch: "dev", dirty: 0 } }, 120, uni);
  assert.ok(plain(top).includes("± dev"));
  assert.ok(!plain(top).includes("?"));
  const [none] = renderFooter({ ...busy, git: { dirty: 0 } }, 120, uni);
  assert.ok(!plain(none).includes("±"));
});

test("ASCII mode uses only ASCII characters", () => {
  const [top, bottom] = renderFooter(busy, 120, asc);
  assert.match(plain(top) + plain(bottom), /^[\x20-\x7e]*$/);
  assert.ok(plain(top).startsWith("+- "));
  assert.ok(plain(top).endsWith("-+"));
  assert.ok(plain(bottom).endsWith("-+"));
});

test("every unicode glyph is one code point and not an emoji presentation character", () => {
  const collect = (g: Glyphs): string[] => {
    const out: string[] = [...g.spinner];
    for (const v of Object.values(g)) {
      if (typeof v === "string") out.push(v);
    }
    out.push(...Object.values(g.thinkingLevel), ...Object.values(g.state));
    return out;
  };
  for (const glyph of collect(uni)) {
    if (glyph.includes("─") || glyph.includes("═")) continue;
    assert.doesNotMatch(glyph, /\p{Emoji_Presentation}/u, `emoji: ${glyph}`);
  }
  for (const glyph of uni.spinner) assert.equal([...glyph].length, 1);
});

test("fallbackLine: one line with the same items and no frame, cut to the width", () => {
  const line = fallbackLine(busy, 120, uni);
  assert.ok(lineWidth(line) <= 120);
  assert.ok(!plain(line).includes("╭"));
  assert.ok(plain(line).includes("claude-opus ▓ high"));
  assert.ok(plain(line).includes("↑ 12k"));
  assert.ok(lineWidth(fallbackLine(busy, 30, uni)) <= 30);
});

test("computeTiming: time to first token, and decode speed only for a real reply", () => {
  assert.deepEqual(computeTiming({ startMs: 1000, firstTokenMs: 1400, endMs: 2400, outputTokens: 300 }), {
    ttftMs: 400,
    decodeTps: 300,
  });
  // A 4-token reply in 40 ms has no meaningful rate, and neither has 300 tokens in 500 ms.
  assert.deepEqual(computeTiming({ startMs: 0, firstTokenMs: 100, endMs: 140, outputTokens: 4 }), { ttftMs: 100 });
  assert.deepEqual(computeTiming({ startMs: 0, firstTokenMs: 100, endMs: 600, outputTokens: 300 }), { ttftMs: 100 });
  assert.deepEqual(computeTiming({ startMs: 1000, endMs: 2000, outputTokens: 50 }), {});
  assert.deepEqual(computeTiming({ startMs: 0, firstTokenMs: 100, endMs: 500, outputTokens: 0 }), { ttftMs: 100 });
});

test("parseModelState accepts all five states, rejects others, caps detail", () => {
  assert.deepEqual(parseModelState({ state: "loading", detail: "llama" }), { state: "loading", detail: "llama" });
  assert.deepEqual(parseModelState({ state: "blocked" }), { state: "blocked" });
  assert.deepEqual(parseModelState({ state: "ready", detail: "   " }), { state: "ready" });
  assert.equal(parseModelState({ state: "sleeping" }), undefined);
  assert.equal(parseModelState(null), undefined);
  assert.equal(parseModelState({ state: "swapping", detail: "x".repeat(60) })?.detail?.length, 48);
});

test("parseThinking: tokens and active flag", () => {
  assert.deepEqual(parseThinking({ tokens: 3200, active: true }), { tokens: 3200, active: true });
  assert.deepEqual(parseThinking({ tokens: 10 }), { tokens: 10, active: false });
  assert.equal(parseThinking({ tokens: "x" }), undefined);
});

test("header: wordmark, version and hints; hints drop from the right when narrow", () => {
  const wide = plain(headerLine("1.6.0", 80));
  assert.equal(wide, "spidair v1.6.0  ·  /hotkeys  ·  ctrl+p model  ·  esc interrupt");
  const narrow = headerLine("1.6.0", 20);
  assert.ok(lineWidth(narrow) <= 20);
  assert.ok(plain(narrow).startsWith("spidair v1.6.0"));
  assert.ok(!plain(narrow).includes("esc"));
});

test("cutLine keeps the first width cells", () => {
  const line: Line = [
    { text: "abc", color: "text" },
    { text: "defg", color: "dim" },
  ];
  assert.equal(plain(cutLine(line, 5)), "abcde");
  assert.equal(lineWidth(cutLine(line, 0)), 0);
});

test("the context percent shows in the bottom row at low usage, with the context symbol", () => {
  const [, bottom] = renderFooter({ ...busy, context: { tokens: 160_000, window: 1_000_000, percent: 16 } }, 120, uni);
  assert.ok(plain(bottom).includes(`${uni.context} 16%`), plain(bottom));
});

test("scrolled up: the top border ends with the jump hint at the same width; narrow frames leave it out", () => {
  const plain = (l: Line) => l.map((x) => x.text).join("");
  const [top] = renderFooter({ ...busy, scrolledUp: true }, 120, uni);
  assert.ok(plain(top).includes(SCROLL_HINT.trim()));
  assert.equal(lineWidth(top), 120);
  assert.equal(lineWidth(renderFooter(busy, 120, uni)[0]), 120);
  assert.ok(!plain(renderFooter({ ...busy, scrolledUp: true }, 40, uni)[0]).includes("new below"));
});

test("scrollHintColumns matches where the hint is drawn in the top border", async () => {
  const { scrollHintColumns } = await import("./format.ts");
  const [top] = renderFooter({ ...busy, scrolledUp: true }, 120, uni);
  const text = top.map((x) => x.text).join("");
  const span = scrollHintColumns(120);
  assert.ok(span);
  assert.equal([...text].slice(span[0], span[1]).join(""), SCROLL_HINT);
  assert.equal(scrollHintColumns(40), undefined);
});

test("after a first ctrl+c the top border shows the quit hint, over the scroll hint", () => {
  const plain = (l: Line) => l.map((x) => x.text).join("");
  const [top] = renderFooter({ ...busy, scrolledUp: true, quitArmed: true }, 120, uni);
  assert.ok(plain(top).includes("ctrl+c again to quit"));
  assert.ok(!plain(top).includes("new below"));
  assert.equal(lineWidth(top), 120);
});
