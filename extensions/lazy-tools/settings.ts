// Settings-page row for lazy-tools. Pure: the index passes in the live state and the setter.
import type { SettingRow } from "../_shared/settings-page.ts";

export interface LazyToolsSettingsApi {
  isOn(): boolean;
  setOn(on: boolean): void;
}

export function lazyToolRows(api: LazyToolsSettingsApi): SettingRow[] {
  return [
    {
      id: "lazyTools.enabled",
      group: "Tools",
      label: "Dormant tools",
      kind: "toggle",
      help: "On: the subagent, web, MCP, recall and image tools stay out of the request until a prompt names them or the model calls enable_tools. Applies from the next session start. Off: every tool is declared as before.",
      value: () => api.isOn(),
      set: (value) => api.setOn(value === true),
      save: { namespace: "lazyTools", key: "enabled" },
    },
  ];
}
