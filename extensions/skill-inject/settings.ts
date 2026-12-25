// Settings-page row for skill-inject. Pure: the index passes in the live state and the setter.
import type { SettingRow } from "../_shared/settings-page.ts";

export interface SkillInjectSettingsApi {
  isOn(): boolean;
  setOn(on: boolean): void;
}

export function skillInjectRows(api: SkillInjectSettingsApi): SettingRow[] {
  return [
    {
      id: "skillInject.enabled",
      group: "Skills",
      label: "Skill injection",
      kind: "toggle",
      help: "On: the system prompt lists no skills. The best match's body is added after the prompt when its score passes the threshold (cap 1,200 tokens), and skill_search is the fallback. Off: Pi's skill listing. /skill:name works either way.",
      value: () => api.isOn(),
      set: (value) => api.setOn(value === true),
      save: { namespace: "skillInject", key: "enabled" },
    },
  ];
}
