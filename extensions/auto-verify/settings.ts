// The settings row for auto-verify. The extension's index.ts registers it with registerSettingRows.
import type { SettingRow } from "../_shared/settings-page.ts";

export function enabledRow(read: () => boolean, write: (value: boolean) => void): SettingRow {
  return {
    id: "autoVerify.enabled",
    group: "Verify",
    label: "Run tests after edits",
    kind: "toggle",
    help: "After a successful edit of a non-test file, run the test command and append the result. Default: on in headless, off in interactive.",
    value: read,
    set: (value) => write(value === true),
    save: { namespace: "autoVerify", key: "enabled" },
  };
}
