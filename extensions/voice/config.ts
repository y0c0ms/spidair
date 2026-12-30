// Voice settings from the spidair config, namespace "voice". Defaults keep voice OFF. Pure except expandHome's default.
import { homedir } from "node:os";
import { join } from "node:path";

export type VoiceConfig = {
  // Voice on at session start. Default off.
  enabled: boolean;
  // Speech is prepared and reported, but nothing plays.
  mute: boolean;
  // Piper binary.
  piper: string;
  // Folder with the .onnx voice and its .onnx.json.
  voicesDir: string;
  // Voice name, without the .onnx extension.
  voice: string;
  // CPUs Piper may use, as taskset -c takes them. Empty means no pinning.
  cpus: string;
  // Cache caps for generated wavs.
  cacheMaxMb: number;
  cacheMaxFiles: number;
};

export const DEFAULTS: VoiceConfig = {
  enabled: false,
  mute: false,
  piper: "~/.venv-esp/bin/piper",
  voicesDir: "~/.local/share/herdr/piper",
  voice: "en_US-ryan-high",
  cpus: "0-3",
  cacheMaxMb: 200,
  cacheMaxFiles: 300,
};

export function expandHome(path: string, home: string = homedir()): string {
  return path === "~" || /^~[\\/]/.test(path) ? join(home, path.slice(1)) : path;
}

// Keeps sane values and replaces anything else with the default for that key.
export function normalizeConfig(raw: VoiceConfig): VoiceConfig {
  const text = (value: unknown, fallback: string): string => (typeof value === "string" && value.trim() !== "" ? value.trim() : fallback);
  const cacheMb = typeof raw.cacheMaxMb === "number" && Number.isFinite(raw.cacheMaxMb) && raw.cacheMaxMb > 0 ? raw.cacheMaxMb : DEFAULTS.cacheMaxMb;
  const cacheFiles =
    typeof raw.cacheMaxFiles === "number" && Number.isFinite(raw.cacheMaxFiles) && raw.cacheMaxFiles >= 1
      ? Math.floor(raw.cacheMaxFiles)
      : DEFAULTS.cacheMaxFiles;
  return {
    enabled: raw.enabled === true,
    mute: raw.mute === true,
    piper: text(raw.piper, DEFAULTS.piper),
    voicesDir: text(raw.voicesDir, DEFAULTS.voicesDir),
    voice: text(raw.voice, DEFAULTS.voice),
    cpus: typeof raw.cpus === "string" ? raw.cpus.trim() : DEFAULTS.cpus,
    cacheMaxMb: cacheMb,
    cacheMaxFiles: cacheFiles,
  };
}
