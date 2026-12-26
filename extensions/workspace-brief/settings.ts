// Settings-page rows for the workspace brief. Pure: the index passes in the live state and the setter.
import type { SettingRow } from "../_shared/settings-page.ts";

export interface BriefSettingsApi {
  isOn(): boolean;
  setOn(on: boolean): void;
}

export function workspaceBriefRows(api: BriefSettingsApi): SettingRow[] {
  return [
    {
      id: "workspaceBrief.enabled",
      group: "Workspace",
      label: "Workspace brief",
      kind: "toggle",
      help: "On: the first message of a session carries the file tree and small files of the workspace.",
      value: () => api.isOn(),
      set: (value) => api.setOn(value === true),
      save: { namespace: "workspaceBrief", key: "enabled" },
    },
  ];
}
