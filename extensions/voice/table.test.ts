import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import {
  checkTable,
  LABELS,
  defaultTable,
  effective,
  finishArgs,
  loadTable,
  MAX_PIPER_VOLUME,
  PARAMS,
  pipeFlags,
  planSentence,
  stage1Args,
} from "./table.ts";

const here = dirname(fileURLToPath(import.meta.url));
const STUDIO_TABLE = join(here, "..", "..", "voice", "studio", "emotion-table.json");

test("the studio table loads and matches the studio's merge rule", () => {
  const table = loadTable(STUDIO_TABLE);
  assert.equal(table.base.length_scale, 1.04);
  assert.deepEqual(effective(table, "neutral"), table.base);
  const curious = effective(table, "curious");
  assert.equal(curious.noise_w, 0, "curious overrides noise_w");
  assert.equal(curious.gain_db, table.base.gain_db, "keys left out come from base");
});

test("no emotion has an end rise: the parameter is gone from the table, the defaults and the parameter list", () => {
  assert.equal("end_rise_st" in PARAMS, false);
  const table = loadTable(STUDIO_TABLE);
  assert.equal("end_rise_st" in table.base, false);
  for (const label of Object.keys(table.emotions)) {
    assert.equal("end_rise_st" in effective(table, label as never), false, label);
  }
  assert.equal("end_rise_st" in defaultTable().base, false);
});

test("a table that still carries end_rise_st is rejected, so a stale saved table cannot slip the ramp back in", () => {
  const stale = JSON.parse(JSON.stringify(loadTable(STUDIO_TABLE))) as { base: Record<string, number> };
  stale.base.end_rise_st = 0;
  assert.throws(() => checkTable(stale), /unknown keys end_rise_st/);
});

test("a missing table file gives the defaults, not an error", () => {
  const dir = mkdtempSync(join(tmpdir(), "voice-table-"));
  try {
    const table = loadTable(join(dir, "absent.json"));
    assert.deepEqual(table, defaultTable());
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("checkTable rejects a table that does not match the studio rules", () => {
  const good = JSON.parse(`${JSON.stringify(defaultTable())}`) as Record<string, unknown>;
  assert.doesNotThrow(() => checkTable(good));
  assert.throws(() => checkTable({ ...good, extra: 1 }), /unknown keys extra/);
  assert.throws(() => checkTable({ ...good, base: { ...(good.base as object), length_scale: 9 } }), /outside/);
  assert.throws(() => checkTable({ ...good, base: { length_scale: 1 } }), /missing keys/);
  assert.throws(() => checkTable({ ...good, emotions: { warm: {} } }), /exactly the labels/);
  assert.throws(() => checkTable({ ...good, base: { ...(good.base as object), volume: "1" } }), /finite number/);
  assert.throws(() => checkTable({ ...good, base: { ...(good.base as object), nope: 1 } }), /unknown keys/);
});

test("Piper flags use four decimals in the studio's order, and the default volume sits at the cap", () => {
  const params = effective(defaultTable(), "neutral");
  assert.equal(params.volume, MAX_PIPER_VOLUME);
  assert.deepEqual(pipeFlags(params), [
    "--length-scale", "1.0000",
    "--noise-scale", "0.6670",
    "--noise-w-scale", "0.8000",
    "--sentence-silence", "0.0000",
    "--volume", "0.9500",
  ]);
});

test("a volume above the Piper cap is capped, and the cut is moved into gain_db", () => {
  const table = loadTable(STUDIO_TABLE);
  const concerned = effective(table, "concerned");
  assert.equal(concerned.volume, MAX_PIPER_VOLUME, "1.04 is capped, because Piper clips above about 1.0");
  const cut = 20 * Math.log10(1.04 / MAX_PIPER_VOLUME);
  assert.ok(Math.abs(concerned.gain_db - (table.base.gain_db + cut)) < 1e-9, "the level stays where the table put it");
  const excited = effective(table, "excited");
  assert.equal(excited.volume, MAX_PIPER_VOLUME);
  assert.equal(effective(table, "neutral").volume, 0.92, "a base volume under the cap is untouched");
  assert.equal(effective(table, "apologetic").volume, 0.95, "apologetic sits exactly at the cap");
});

test("without sox the sox passes are dropped and Piper's settings still apply", () => {
  const table = loadTable(STUDIO_TABLE);
  const withSox = planSentence(table, "curious", true);
  assert.equal(withSox.effectsDropped, false);
  assert.equal(withSox.params.tempo, table.base.tempo);
  const noSox = planSentence(table, "curious", false);
  assert.equal(noSox.effectsDropped, true);
  assert.equal(noSox.params.tempo, 1);
  assert.equal(noSox.params.pitch_st, 0);
  assert.equal(noSox.params.gain_db, 0);
  assert.equal(noSox.params.noise_scale, effective(table, "curious").noise_scale, "Piper settings still apply");
  const plain = planSentence(table, "neutral", false);
  assert.equal(plain.effectsDropped, true, "the studio base has tempo, pitch and gain");
});

test("stage 1 is pitch then tempo, and the studio curious values give the expected arguments", () => {
  const table = loadTable(STUDIO_TABLE);
  const { params } = planSentence(table, "curious", true);
  assert.deepEqual(stage1Args(params), ["pitch", "-30.00", "tempo", "1.0300"]);
  const flat = effective(table, "neutral");
  assert.deepEqual(stage1Args(flat), ["pitch", "-60.00", "tempo", "1.0300"], "base pitch is -0.6 st");
});

test("the last pass is the gain (when there is any) and a 20 ms end fade", () => {
  const table = loadTable(STUDIO_TABLE);
  const params = effective(table, "curious");
  assert.deepEqual(finishArgs(params), ["gain", "-7.70", "fade", "t", "0", "0", "0.020"]);
  assert.deepEqual(finishArgs({ ...params, gain_db: 0 }), ["fade", "t", "0", "0", "0.020"]);
});
