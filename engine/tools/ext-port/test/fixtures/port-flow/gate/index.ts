import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

type Verdict = { allowed: boolean; why: string };

// Returns an object, which the port does not translate: calls of it stay untranslated.
function check(name: string): Verdict {
  return { allowed: !name.startsWith("rm"), why: "policy" };
}

export default function (pi: ExtensionAPI) {
  pi.on("tool_call", (event) => {
    if (check(event.toolName).allowed) return undefined;
    return { block: true, reason: "blocked by policy" };
  });
}
