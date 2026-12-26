// Settings-page row for the effort ladder. Pure: the index passes in the live state and the setters.
import type { SettingRow } from "../_shared/settings-page.ts";

export interface EffortSettingsApi {
  isOn(): boolean;
  setOn(on: boolean): void;
  // "0" or "1" when SPIDAIR_EFFORT_LADDER is set, else undefined. The env value wins over the setting.
  envOverride(): string | undefined;
}

export function effortRows(api: EffortSettingsApi): SettingRow[] {
  return [
    {
      id: "effortLadder.enabled",
      group: "Effort",
      label: "Effort ladder",
      kind: "toggle",
      help: "On in headless, off in interactive; a saved value overrides that. On: reasoning_effort starts at low and goes to medium once, after the first failed verification. Env SPIDAIR_EFFORT_LADDER=1 or 0 overrides both; the benchmark sets it for both arms.",
      value: () => api.isOn(),
      set: (value) => api.setOn(value === true),
      warn: () => {
        const env = api.envOverride();
        return env === undefined ? undefined : `SPIDAIR_EFFORT_LADDER=${env} overrides this setting`;
      },
      save: { namespace: "effortLadder", key: "enabled" },
    },
  ];
}
