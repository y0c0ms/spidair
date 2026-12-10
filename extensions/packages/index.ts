// The package toggles on the settings page (rows.ts). They register at load, like every extension's rows
// (extensions/_shared/settings-page.ts). Which packages load is decided by the launcher at the next session start.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { loadConfig } from "../_shared/config.ts";
import { registerSettingRows } from "../_shared/settings-page.ts";
import { PACKAGES_NAMESPACE } from "../../lib/packages/allow.mjs";
import { packageRows } from "./rows.ts";

export default function packages(pi: ExtensionAPI): void {
  const pending = new Map<string, boolean>();
  const saved = () => loadConfig(PACKAGES_NAMESPACE, {});
  registerSettingRows("packages", () => packageRows(saved, pending));
}
