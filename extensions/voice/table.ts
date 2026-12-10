// Emotion table and the parameter mapping to Piper and sox. Port of voice/studio/server.py (check_table,
// effective, apply_effects). The studio file voice/studio/emotion-table.json is the single source: the owner tunes it
// there, and this module reads it. Pure except loadTable, which reads one file.
import { existsSync, readFileSync } from "node:fs";

export const LABELS = ["neutral", "curious", "warm", "concerned", "excited", "apologetic"] as const;
export type Label = (typeof LABELS)[number];

// name: [min, max]. Piper takes the first five on its command line. The rest are sox effects.
export const PARAMS = {
  length_scale: [0.3, 3.0],
  noise_scale: [0.0, 2.0],
  noise_w: [0.0, 2.0],
  sentence_silence: [0.0, 3.0],
  volume: [0.0, 2.0],
  tempo: [0.5, 2.0],
  pitch_st: [-12.0, 12.0],
  gain_db: [-12.0, 12.0],
} as const;
export type ParamName = keyof typeof PARAMS;
export type Params = Record<ParamName, number>;
export type Overrides = Partial<Params>;
export interface Table {
  base: Params;
  emotions: Record<Label, Overrides>;
}

export const DEFAULT_BASE: Params = {
  length_scale: 1.0,
  noise_scale: 0.667,
  noise_w: 0.8,
  sentence_silence: 0.0,
  volume: 0.95,
  tempo: 1.0,
  pitch_st: 0.0,
  gain_db: 0.0,
};

// Piper's int16 output clips at full scale when volume is above about 1.0. Measured on concerned and excited, 12
// renders each: volume 1.04 and 1.05 clipped in every set (58 to 61 samples), 0.98 and 0.95 did not clip. 0.95 keeps
// 0.45 dB of headroom on the loudest render. The difference is moved into gain_db, so loudness stays as the table says.
export const MAX_PIPER_VOLUME = 0.95;

// Fade-out at the very end. The measured end sample of Piper output is not zero, and stopping on it is a click.
export const END_FADE_SECONDS = 0.02;

const PARAM_NAMES = Object.keys(PARAMS) as ParamName[];

function checkNumbers(obj: unknown, where: string, complete: boolean): Overrides {
  if (typeof obj !== "object" || obj === null || Array.isArray(obj)) throw new Error(`${where} must be an object`);
  const entries = Object.entries(obj);
  const unknown = entries.map(([k]) => k).filter((k) => !PARAM_NAMES.includes(k as ParamName));
  if (unknown.length > 0) throw new Error(`${where}: unknown keys ${unknown.sort().join(", ")}`);
  if (complete && entries.length !== PARAM_NAMES.length) {
    const have = new Set(entries.map(([k]) => k));
    const missing = PARAM_NAMES.filter((k) => !have.has(k));
    throw new Error(`${where}: missing keys ${missing.join(", ")}`);
  }
  const out: Overrides = {};
  for (const [key, value] of entries) {
    const name = key as ParamName;
    if (typeof value !== "number" || !Number.isFinite(value)) throw new Error(`${where}.${key} must be a finite number`);
    const [low, high] = PARAMS[name];
    if (value < low || value > high) throw new Error(`${where}.${key}=${value} is outside ${low}..${high}`);
    out[name] = value;
  }
  return out;
}

// A complete table: base has every parameter, emotions has every label. An emotion holds only its overrides.
export function checkTable(obj: unknown): Table {
  if (typeof obj !== "object" || obj === null || Array.isArray(obj)) throw new Error("table must be an object");
  const record = obj as Record<string, unknown>;
  const unknown = Object.keys(record).filter((k) => k !== "base" && k !== "emotions");
  if (unknown.length > 0) throw new Error(`table: unknown keys ${unknown.join(", ")}`);
  const base = checkNumbers(record.base ?? {}, "base", true) as Params;
  const emotions = record.emotions ?? {};
  if (typeof emotions !== "object" || emotions === null || Array.isArray(emotions)) throw new Error("emotions must be an object");
  const keys = Object.keys(emotions).sort();
  if (keys.join(",") !== [...LABELS].sort().join(",")) throw new Error(`emotions must have exactly the labels ${LABELS.join(", ")}`);
  const out = {} as Record<Label, Overrides>;
  for (const label of LABELS) {
    out[label] = checkNumbers((emotions as Record<string, unknown>)[label], `emotions.${label}`, false);
  }
  return { base, emotions: out };
}

export function defaultTable(): Table {
  const emotions = {} as Record<Label, Overrides>;
  for (const label of LABELS) emotions[label] = {};
  return { base: { ...DEFAULT_BASE }, emotions };
}

export function loadTable(path: string): Table {
  if (!existsSync(path)) return defaultTable();
  return checkTable(JSON.parse(readFileSync(path, "utf8")));
}

// Final parameters for one emotion: base with that emotion's overrides on top. A volume above MAX_PIPER_VOLUME is
// capped there, and the cut is added to gain_db, so the overall level is what the table asked for.
export function effective(table: Table, label: Label): Params {
  const merged: Params = { ...table.base, ...table.emotions[label] };
  if (merged.volume > MAX_PIPER_VOLUME) {
    merged.gain_db += 20 * Math.log10(merged.volume / MAX_PIPER_VOLUME);
    merged.volume = MAX_PIPER_VOLUME;
  }
  return merged;
}

export function needsEffects(params: Params): boolean {
  return params.tempo !== 1 || params.pitch_st !== 0 || params.gain_db !== 0;
}

// Piper's command line for the five Piper parameters, in the studio's format (four decimals).
export function pipeFlags(params: Params): string[] {
  return [
    "--length-scale", params.length_scale.toFixed(4),
    "--noise-scale", params.noise_scale.toFixed(4),
    "--noise-w-scale", params.noise_w.toFixed(4),
    "--sentence-silence", params.sentence_silence.toFixed(4),
    "--volume", params.volume.toFixed(4),
  ];
}

export interface SentencePlan {
  label: Label;
  params: Params;
  // True when sox is missing and the tempo, pitch and gain were left out. Piper settings still apply.
  effectsDropped: boolean;
}

// Without sox the sox passes are dropped and Piper's settings still apply.
export function planSentence(table: Table, label: Label, soxAvailable: boolean): SentencePlan {
  const params = effective(table, label);
  let effectsDropped = false;
  if (needsEffects(params) && !soxAvailable) {
    params.tempo = 1;
    params.pitch_st = 0;
    params.gain_db = 0;
    effectsDropped = true;
  }
  return { label, params, effectsDropped };
}

// The sox pass for stage 1: pitch, then tempo. Empty when neither changes.
export function stage1Args(params: Params): string[] {
  const args: string[] = [];
  if (params.pitch_st !== 0) args.push("pitch", (params.pitch_st * 100).toFixed(2));
  if (params.tempo !== 1) args.push("tempo", params.tempo.toFixed(4));
  return args;
}

// The last sox pass: gain (when there is any) and the end fade. Always run when sox is present.
export function finishArgs(params: Params): string[] {
  const gain = params.gain_db !== 0 ? ["gain", params.gain_db.toFixed(2)] : [];
  return [...gain, "fade", "t", "0", "0", END_FADE_SECONDS.toFixed(3)];
}
