// The settings rows of the packages: one toggle per group in lib/packages/allow.mjs. Pure apart from the injected config
// reader, so the tests load this file directly. A toggle changes the next session start only: the launcher reads the
// saved value when it builds the Pi arguments (bin/spidair.mjs). "s" on the page writes it to the config.
import { PACKAGE_GROUPS, PACKAGES_NAMESPACE, normalizePackageSettings } from "../../lib/packages/allow.mjs";
import type { SettingRow } from "../_shared/settings-page.ts";

export const PACKAGES_GROUP = "Packages";

// Warnings under a row, per group, for the value that needs one.
const WARNINGS: Record<string, { off?: string; on?: string }> = {
  safety: { off: "Off: destructive shell commands are not blocked." },
  redaction: { off: "Off: pi-redact is not loaded. secret-guard still redacts known values and token shapes." },
  compaction: { off: "Off: no pi-vcc. spidair's own deterministic summary runs instead." },
  "compaction-cut": { on: "Blocked: not loaded. pi-tuck writes under ~/.pi at every start." },
  "code-intel": { on: "Loads at the next start. Tool downloads are off, but grammar files may come from unpkg.com." },
  permissions: { on: "Loads at the next start. An ask is denied when there is no UI." },
  voice: { on: "Blocked: not loaded. rpiv-voice writes under ~/.pi and downloads a model from GitHub." },
};

/** Rows for every package group. `saved` reads the config namespace; `pending` holds the values changed on the page. */
export function packageRows(saved: () => unknown, pending: Map<string, boolean> = new Map()): SettingRow[] {
  return Object.entries(PACKAGE_GROUPS).map(([group, info]) => {
    const warn = WARNINGS[group] ?? {};
    return {
      id: `packages.${group}`,
      group: PACKAGES_GROUP,
      label: info.label,
      kind: "toggle",
      help: `${info.help} Takes effect at the next session start.`,
      value: () => pending.get(group) ?? normalizePackageSettings(saved())[group],
      set: (v: unknown) => {
        pending.set(group, v === true);
      },
      warn: (v: unknown) => (v === true ? warn.on : warn.off),
      save: { namespace: PACKAGES_NAMESPACE, key: group },
    };
  });
}
