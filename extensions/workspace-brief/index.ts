// workspace-brief: appends a <workspace> block (file tree and small files) to the first user message of a session.
// The block is appended once per session and never touched again, so the prompt prefix stays stable.
//
// Pi APIs used (node_modules/@earendil-works/pi-coding-agent/docs/extensions.md):
// - input event: returns { action: "transform", text } to rewrite the text before expansion. Transforms chain.
//   event.source "extension" is a message sent by an extension (steering), so it is skipped.
// - session_start resets the once-per-session flag.
// - registerSettingRows for the settings row.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { loadConfig } from "../_shared/config.ts";
import { registerSettingRows } from "../_shared/settings-page.ts";
import { addBrief } from "./brief.ts";
import { workspaceBriefRows } from "./settings.ts";

export const NAMESPACE = "workspaceBrief";
export const DEFAULTS = { enabled: true };

export interface BriefConfig {
  enabled: boolean;
}

export function install(pi: ExtensionAPI): void {
  const raw = loadConfig(NAMESPACE, DEFAULTS);
  let cfg: BriefConfig = { enabled: raw.enabled !== false };
  let pending = true;

  pi.on("session_start", () => {
    pending = true;
  });

  pi.on("input", (event, ctx) => {
    if (!cfg.enabled || !pending || event.source === "extension") return undefined;
    pending = false;
    const text = addBrief(event.text, ctx.cwd);
    return text === event.text ? undefined : { action: "transform", text };
  });

  registerSettingRows("workspace-brief", () =>
    workspaceBriefRows({
      isOn: () => cfg.enabled,
      setOn: (on) => {
        cfg = { enabled: on };
      },
    }),
  );
}

export default function (pi: ExtensionAPI): void {
  install(pi);
}
