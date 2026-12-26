import { test } from "node:test";
import assert from "node:assert/strict";
import { cellSize } from "../../assets/mascot/render.ts";
import type { MascotData } from "../../assets/mascot/render.ts";
import { DEFAULT_TIER, mascotData, resolveTier, tierCells, tierIds } from "./mascot.ts";
import { DEFAULT_MODE, MODES, mascotDefaultsFromConfig, statusFromConfig } from "./status-session.ts";

// A data stand-in with only the tiers the test names. Other fields are never read by the functions under test.
const withTiers = (names: string[]): MascotData =>
  ({ palette: {}, clips: [], tiers: Object.fromEntries(names.map((n) => [n, { width: 10, height: 8, frame_ms: 100, rest: [], clips: {} }])) }) as unknown as MascotData;

test("the tier ids come from the data, in the file's order", () => {
  assert.deepEqual(tierIds(withTiers(["nano", "nano-tall", "large"])), ["nano", "nano-tall", "large"]);
});

test("a tier that is in the data resolves to itself; one that is not falls back to the default tier, then the first", () => {
  const data = withTiers(["nano", "nano-tall", "large"]);
  assert.equal(resolveTier(data, "nano"), "nano");
  assert.equal(resolveTier(data, "medium"), DEFAULT_TIER);
  assert.equal(resolveTier(withTiers(["large"]), "medium"), "large");
  assert.equal(resolveTier(withTiers([]), "large"), undefined);
});

test("the mascot defaults from the advanced config keys: any tier id in the data, sextant or half or quadrant", () => {
  const tiers = ["nano-tall", "large"];
  assert.deepEqual(mascotDefaultsFromConfig({}, tiers), { tier: "nano-tall", mode: "sextant" });
  assert.deepEqual(mascotDefaultsFromConfig({ mascotSize: "large", mascotMode: "quadrant" }, tiers), { tier: "large", mode: "quadrant" });
  assert.deepEqual(mascotDefaultsFromConfig({ mascotSize: "gone", mascotMode: "braille" }, tiers), { tier: "nano-tall", mode: DEFAULT_MODE });
  assert.deepEqual([...MODES], ["half", "quadrant", "sextant"]);
});

test("the status defaults from the config: mascot on, threshold 70, no TTFT, elapsed on", () => {
  assert.deepEqual(statusFromConfig({}), { mascot: true, contextWarnPct: 70, showTtft: false, elapsed: true });
  assert.deepEqual(statusFromConfig({ mascot: false, contextWarnPct: 85, showTtft: true, elapsed: false }), {
    mascot: false,
    contextWarnPct: 85,
    showTtft: true,
    elapsed: false,
  });
  assert.equal(statusFromConfig({ contextWarnPct: 500 }).contextWarnPct, 70, "out of range falls back");
});

test("an explicit mascot config value wins over the default", () => {
  assert.equal(statusFromConfig({ mascot: true }).mascot, true);
  assert.equal(statusFromConfig({ mascot: false }).mascot, false);
});

test("the real data: the default tier's rows and columns come from cellSize in sextant", () => {
  const data = mascotData();
  const tier = resolveTier(data, DEFAULT_TIER);
  assert.equal(tier, DEFAULT_TIER);
  const cells = tierCells(data, tier ?? DEFAULT_TIER, "sextant");
  assert.deepEqual(cells, cellSize(data.tiers[DEFAULT_TIER], "sextant"));
  assert.equal(cells.rows, 5, "nano-tall is 5 rows in sextant");
});
