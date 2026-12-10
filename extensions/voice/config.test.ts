import assert from "node:assert/strict";
import { test } from "node:test";
import { join } from "node:path";
import { DEFAULTS, expandHome, normalizeConfig } from "./config.ts";
import { voiceRows, type VoiceSettingsApi } from "./settings.ts";
import { decide, CUTOFF } from "./emotion/decide.ts";

test("voice is off by default and the defaults name the installed voice", () => {
  assert.equal(DEFAULTS.enabled, false);
  assert.equal(DEFAULTS.mute, false);
  assert.equal(DEFAULTS.voice, "en_US-ryan-high");
  assert.equal(DEFAULTS.cpus, "0-3");
});

test("normalizeConfig keeps sane values and replaces the rest with the defaults", () => {
  const out = normalizeConfig({ ...DEFAULTS, enabled: "yes" as unknown as boolean, cacheMaxMb: -4, voice: "  ", cacheMaxFiles: 12.7 });
  assert.equal(out.enabled, false, "only the boolean true turns voice on");
  assert.equal(out.cacheMaxMb, DEFAULTS.cacheMaxMb);
  assert.equal(out.voice, DEFAULTS.voice);
  assert.equal(out.cacheMaxFiles, 12);
  assert.equal(normalizeConfig({ ...DEFAULTS, enabled: true }).enabled, true);
});

test("expandHome expands only a leading ~", () => {
  const home = join("home", "a");
  assert.equal(expandHome("~/x/y", home), join(home, "x", "y"));
  assert.equal(expandHome("~", home), home);
  assert.equal(expandHome("/opt/piper", home), "/opt/piper");
  assert.equal(expandHome("a/~/b", home), "a/~/b");
});

test("the settings rows: voice on or off, default off, and mute, each saved under the voice namespace", () => {
  let on = false;
  let muted = false;
  let missing = ["Piper not found at /x"];
  const api: VoiceSettingsApi = {
    isOn: () => on,
    setOn: (value) => {
      on = value;
    },
    isMuted: () => muted,
    setMuted: (value) => {
      muted = value;
    },
    missing: () => missing,
  };
  const [voiceRow, muteRow] = voiceRows(api);
  assert.equal(voiceRow.id, "voice.enabled");
  assert.equal(voiceRow.kind, "toggle");
  assert.equal(voiceRow.value(), false, "off by default");
  assert.deepEqual(voiceRow.save, { namespace: "voice", key: "enabled" });
  assert.match(String(voiceRow.warn?.(true)), /Not ready: Piper not found/);
  assert.equal(voiceRow.warn?.(false), undefined, "no warning when turning it off");
  missing = [];
  assert.equal(voiceRow.warn?.(true), undefined, "no warning once everything is there");
  voiceRow.set(true);
  assert.equal(voiceRow.value(), true);
  assert.equal(muteRow.id, "voice.mute");
  assert.equal(muteRow.value(), false);
  muteRow.set(true);
  assert.equal(muteRow.value(), true);
  assert.deepEqual(muteRow.save, { namespace: "voice", key: "mute" });
});

test("the emotion decision applies the 0.7 cutoff and falls back to neutral", () => {
  const labels = ["apologetic", "concerned", "curious", "excited", "neutral", "warm"];
  assert.equal(CUTOFF, 0.7);
  const sure = decide(labels, [0.01, 0.01, 0.01, 0.01, 0.01, 0.95]);
  assert.deepEqual(sure, { top: "warm", confidence: 0.95, applied: "warm", cutToNeutral: false });
  const unsure = decide(labels, [0.01, 0.01, 0.01, 0.01, 0.01, 0.69]);
  assert.equal(unsure.applied, "neutral");
  assert.equal(unsure.cutToNeutral, true);
  const exact = decide(labels, [0.01, 0.01, 0.01, 0.01, 0.0, 0.7]);
  assert.equal(exact.applied, "warm", "0.7 itself is applied");
});
