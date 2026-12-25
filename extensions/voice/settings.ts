// Settings-page rows for voice. Pure: the index passes in the live state and the setters.
import type { SettingRow } from "../_shared/settings-page.ts";

export interface VoiceSettingsApi {
  isOn(): boolean;
  setOn(on: boolean): void;
  isMuted(): boolean;
  setMuted(muted: boolean): void;
  // Reasons the voice cannot speak. Empty when ready.
  missing(): string[];
}

export function voiceRows(api: VoiceSettingsApi): SettingRow[] {
  return [
    {
      id: "voice.enabled",
      group: "Voice",
      label: "Voice",
      kind: "toggle",
      help: "Off by default. On: the model may speak short English summaries with say (Piper).",
      value: () => api.isOn(),
      set: (value) => api.setOn(value === true),
      warn: (value) => (value === true && api.missing().length > 0 ? `Not ready: ${api.missing().join("; ")}` : undefined),
      save: { namespace: "voice", key: "enabled" },
    },
    {
      id: "voice.mute",
      group: "Voice",
      label: "Mute playback",
      kind: "toggle",
      help: "Speech is still prepared and reported, but nothing plays.",
      value: () => api.isMuted(),
      set: (value) => api.setMuted(value === true),
      save: { namespace: "voice", key: "mute" },
    },
  ];
}
