// effort-ladder: sends reasoning_effort "low" first, and "medium" once after the first failed verification.
// Config (~/.config/spidair/config.json, namespace "effortLadder", read by loadConfig):
//   enabled (boolean, optional): saved by the settings row. Overrides the default below.
//   headlessDefault (boolean, default false): when true, a headless run has the ladder on unless `enabled` is set.
//     Headless = SPIDAIR_PROFILE=headless, or no UI (print mode), the same test auto-verify uses. Interactive runs are
//     unchanged. Default false keeps the old rule: on only in the headless profile.
// Precedence: env SPIDAIR_EFFORT_LADDER=0|1 > effortLadder.enabled > default (headless profile, or headlessDefault).
//
// Pi APIs used (node_modules/@earendil-works/pi-coding-agent/docs/extensions.md):
// - before_provider_request: returns a replaced payload, or undefined to keep it
// - pi.events.on (the shared bus) for spidair:verify, and registerSettingRows for the settings rows
// - pi.appendEntry for the switch record, ctx.ui.notify for the notify line
// - session_start resets the state and re-reads the config
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { loadConfig } from "../_shared/config.ts";
import { registerSettingRows } from "../_shared/settings-page.ts";
import { CONFIG_DEFAULTS, createLadder, isVerifyPayload, resolveEnabled, type DefaultOptions } from "./ladder.ts";
import { effortRows } from "./settings.ts";

// The auto-verify extension publishes { ok, exitCode, command } on this channel. Only the shape is shared.
export const VERIFY_CHANNEL = "spidair:verify";
export const ENTRY = "effort-ladder-switch";
export const ENV = "SPIDAIR_EFFORT_LADDER";
export const PROFILE_ENV = "SPIDAIR_PROFILE";

export function install(pi: ExtensionAPI, env: Record<string, string | undefined> = process.env): void {
  // undefined means no saved value: the profile decides.
  let saved: boolean | undefined;
  // Both are read at session_start. Before that, the flag is off and the UI is assumed, so only the profile decides.
  let hasUI = true;
  let headlessDefault = false;
  let ctx: ExtensionContext | undefined;
  const ladder = createLadder((info) => {
    pi.appendEntry(ENTRY, { ...info, reason: "verify-failed" });
    ctx?.ui.notify(`effort-ladder: verification failed. reasoning_effort ${info.from} -> ${info.to} for the rest of this session.`, "info");
  });
  const profile = (): string | undefined => env[PROFILE_ENV];
  const defaults = (): DefaultOptions => ({ headlessDefault, hasUI });
  const sync = (): void => ladder.setEnabled(resolveEnabled(saved, profile(), env[ENV], defaults()));
  sync();

  pi.on("session_start", (_event, c) => {
    ctx = c;
    const cfg = loadConfig("effortLadder", CONFIG_DEFAULTS);
    saved = typeof cfg.enabled === "boolean" ? cfg.enabled : undefined;
    headlessDefault = cfg.headlessDefault === true;
    hasUI = c.hasUI !== false;
    ladder.reset();
    sync();
  });

  pi.events.on(VERIFY_CHANNEL, (data) => {
    if (!isVerifyPayload(data)) return;
    ladder.verify(data.ok);
  });

  pi.on("before_provider_request", (event) => ladder.payload(event.payload));

  registerSettingRows("effort-ladder", () =>
    effortRows({
      // The value the setting gives without the env override. The row warns when the env overrides it.
      isOn: () => resolveEnabled(saved, profile(), undefined, defaults()),
      setOn: (on) => {
        saved = on;
        sync();
      },
      envOverride: () => (env[ENV] === "0" || env[ENV] === "1" ? env[ENV] : undefined),
    }),
  );
}

export default function effortLadder(pi: ExtensionAPI): void {
  install(pi);
}
