// role-bash: a restricted bash for the lead and manager children (spidair-lead, spidair-manager). They merge branches,
// run checks and read files; they do not edit files. Other roles (workers, the main session, unknown agents) keep bash.
// The rules are in policy.ts. The role comes from the child's system prompt tag (pi-subagents child-launch.js).
// Children only: the extension is listed in lib/subagents/config.mjs (CHILD_EXTENSION_NAMES).
// Pi API used (node_modules/@earendil-works/pi-coding-agent/docs/extensions.md):
//   tool_call ("#### tool_call"): returns { block: true, reason } to refuse a call before it runs. Input is read only.
//   ctx.getSystemPrompt() ("ctx.getSystemPrompt()"): the child's system prompt, where the role tag sits.
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { decideBash, refusalMessage, RESTRICTED_ROLES, roleOf } from "./policy.ts";

// The role of this session when it is restricted, else undefined. A prompt that cannot be read is not restricted.
function restrictedRole(ctx: ExtensionContext): string | undefined {
  let role: string | undefined;
  try {
    role = roleOf(ctx.getSystemPrompt());
  } catch {
    return undefined;
  }
  return role !== undefined && RESTRICTED_ROLES.has(role) ? role : undefined;
}

export default function roleBash(pi: ExtensionAPI): void {
  pi.on("tool_call", (event, ctx) => {
    if (event.toolName !== "bash") return undefined;
    const role = restrictedRole(ctx);
    if (role === undefined) return undefined;
    // Fail closed: a read or parse that throws refuses the call for a restricted role.
    let verdict: ReturnType<typeof decideBash>;
    try {
      const input = event.input as { command?: unknown } | undefined;
      const command = typeof input?.command === "string" ? input.command : "";
      verdict = command === "" ? { allowed: false, rule: "program", detail: "no command" } : decideBash(command);
    } catch (err) {
      verdict = { allowed: false, rule: "parse-error", detail: err instanceof Error ? err.message : String(err) };
    }
    if (verdict.allowed) return undefined;
    return { block: true, reason: refusalMessage(role, verdict) };
  });
}
