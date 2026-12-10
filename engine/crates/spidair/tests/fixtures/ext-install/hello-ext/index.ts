import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

// A tiny extension for the install test: one handler with state, nothing else.
export default function (pi: ExtensionAPI) {
  let starts = 0;
  pi.on("agent_start", () => {
    starts += 1;
  });
}
