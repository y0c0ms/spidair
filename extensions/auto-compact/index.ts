// auto-compact: /auto-compact <size|off|status> sets the harness-wide context size at which sessions auto-compact.
// The value is saved in the user config (namespace "auto-compact", key "tokens", extensions/_shared/config.ts). The launcher
// writes the matching Pi compaction.modelOverrides at every launch (lib/auto-compact.mjs). Pi reads its settings once, at
// start, so this session follows the change live:
//   - turn_end marks the session due when the context has reached the size on a model with a larger window;
//   - agent_settled (the agent is idle, ctx.isIdle()) runs ctx.compact() once. ctx.compact() calls AgentSession.compact(),
//     which calls abort() first (dist/core/agent-session.js), so it must never run between the turns of a tool loop;
//   - session_compact clears the request, so the next crossing compacts again. session_compact_failed does not: no retry
//     loop, and a manual /compact clears it.
// No tool is registered (a tool changes the prompt cache). Headless and child runs do not load this extension
// (config/profiles.json, lib/subagents/config.mjs); they get the threshold from the launcher's settings.json.
// Pi APIs (node_modules/@earendil-works/pi-coding-agent/docs/extensions.md): pi.registerCommand, ctx.getContextUsage(),
// ctx.compact(), the turn_end and agent_settled events.
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { homedir } from "node:os";
import { saveConfigValue } from "../_shared/config.ts";
import { AUTO_COMPACT_KEY, AUTO_COMPACT_NAMESPACE, catalogModels, describeAutoCompact, parseAutoCompactArg, readAutoCompactTokens, userConfigPath } from "../../lib/auto-compact.mjs";

const CATALOG_FILE = fileURLToPath(new URL("../../config/model-profiles.json", import.meta.url));

const errorText = (err: unknown): string => (err instanceof Error ? err.message : String(err));

/** The saved size from the user settings file (outside the checkout), or null when unset or unreadable. */
function savedTokens(): number | null {
  try {
    return readAutoCompactTokens(process.env, homedir());
  } catch {
    return null;
  }
}

function catalogList() {
  return catalogModels(JSON.parse(readFileSync(CATALOG_FILE, "utf8")));
}

export default function autoCompact(pi: ExtensionAPI): void {
  // The size this session compacts at: null means Pi's own threshold only. Read at start; the command updates it.
  let tokens: number | null = null;
  // True from ctx.compact() until session_compact: one request per compaction.
  let requested = false;
  // Set on turn_end when due; the compaction itself waits for agent_settled.
  let due = false;

  const reached = (ctx: ExtensionContext): boolean => {
    const used = ctx.getContextUsage()?.tokens;
    return tokens !== null && typeof used === "number" && used >= tokens && (ctx.model?.contextWindow ?? 0) > tokens;
  };

  pi.on("session_start", () => {
    tokens = savedTokens();
    requested = false;
    due = false;
  });

  pi.on("turn_end", (_event, ctx) => {
    if (!requested && reached(ctx)) due = true;
  });

  pi.on("agent_settled", (_event, ctx) => {
    if (!due) return;
    due = false;
    if (requested || !reached(ctx)) return;
    requested = true;
    ctx.compact({ onError: (err) => ctx.ui.notify(`auto-compact failed: ${err.message}`, "error") });
  });

  pi.on("session_compact", () => {
    requested = false;
    due = false;
  });

  pi.registerCommand("auto-compact", {
    description: "Auto-compact at a context size on every model with a larger window: /auto-compact 800k | 1.2m | 800000 | off | status",
    handler: async (args, ctx) => {
      let parsed: ReturnType<typeof parseAutoCompactArg>;
      try {
        parsed = parseAutoCompactArg(args);
      } catch (err) {
        ctx.ui.notify(`auto-compact: ${errorText(err)}`, "error");
        return;
      }
      if (parsed.action === "status") {
        ctx.ui.notify(describeAutoCompact(savedTokens(), catalogList()), "info");
        return;
      }
      const next = parsed.action === "set" ? parsed.tokens : null;
      try {
        saveConfigValue(AUTO_COMPACT_NAMESPACE, AUTO_COMPACT_KEY, next, userConfigPath(process.env, homedir()));
      } catch (err) {
        ctx.ui.notify(`auto-compact not saved: ${errorText(err)}`, "error");
        return;
      }
      tokens = next;
      ctx.ui.notify(`${describeAutoCompact(next, catalogList())} Other sessions pick it up at their next start; this session follows it live.`, "info");
    },
  });
}
