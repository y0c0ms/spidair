// skill-inject: no skill listing in the system prompt. The best-matching skill's body goes in after the user message
// when its BM25 score reaches THRESHOLD, capped at MAX_TOKENS. skill_search is the model's fallback and is declared
// only when at least one skill exists. /skill:name is Pi's own and is unchanged.
//
// Pi APIs (node_modules/@earendil-works/pi-coding-agent/docs/extensions.md): before_agent_start may edit
// event.systemPromptOptions.skills (the listing is built from it) and return a message that is stored after the
// user prompt; pi.registerTool works from event handlers; ctx.sessionManager.buildContextEntries() gives the active
// entries, so an injected skill is not added twice.
import { readFileSync } from "node:fs";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import { loadConfig } from "../_shared/config.ts";
import { registerSettingRows } from "../_shared/settings-page.ts";
import { buildIndex, capText, parseTriggers, search, stripFrontmatter, topAboveThreshold, type SkillDoc } from "./match.ts";
import { skillInjectRows } from "./settings.ts";

export const DEFAULTS = { enabled: false };
export const PROFILE_ENV = "SPIDAIR_PROFILE";
export const ENTRY = "skill-inject";
export const SEARCH_TOOL = "skill_search";

interface KnownSkill extends SkillDoc {
  filePath: string;
}

export function injectionText(name: string, filePath: string, body: string, extra = ""): string {
  return capText(`Skill "${name}" matches this request. Follow it where it applies.\nFile: ${filePath}\n\n${body.trim()}${extra}`, filePath);
}

export function install(pi: ExtensionAPI, env: Record<string, string | undefined> = process.env): void {
  // The headless profile never loads this extension (config/profiles.json lists its extensions). Second guard, as in lazy-tools.
  if (env[PROFILE_ENV] === "headless") return;

  // The listing is part of the system prompt, so the setting applies from the next session start. A mid-session
  // change would rewrite the cached prefix.
  let enabled = DEFAULTS.enabled;
  let saved = DEFAULTS.enabled;
  let known: KnownSkill[] = [];
  let searchRegistered = false;
  const triggerCache = new Map<string, readonly string[]>();

  const triggersOf = (filePath: string): readonly string[] => {
    const cached = triggerCache.get(filePath);
    if (cached !== undefined) return cached;
    let triggers: string[] = [];
    try {
      triggers = parseTriggers(readFileSync(filePath, "utf8"));
    } catch {
      triggers = [];
    }
    triggerCache.set(filePath, triggers);
    return triggers;
  };

  const bodyOf = (filePath: string): string => {
    try {
      return stripFrontmatter(readFileSync(filePath, "utf8"));
    } catch {
      return "";
    }
  };

  const searchTool = {
    name: SEARCH_TOOL,
    label: "Skill search",
    description: "Find an installed skill for a task. Returns the best match's full text and the names of close matches. Use it when no injected skill fits.",
    parameters: Type.Object({ query: Type.String({ description: "The task or topic, in a few words" }) }),
    async execute(_toolCallId: string, params: { query: string }) {
      const hits = search(buildIndex(known), params.query);
      const top = hits[0];
      const skill = top === undefined ? undefined : known.find((s) => s.name === top.name);
      if (top === undefined || skill === undefined) {
        return { content: [{ type: "text" as const, text: "No installed skill matches this query." }], details: { matches: [] as string[] } };
      }
      const others = hits.slice(1, 4).map((hit) => hit.name);
      const extra = others.length > 0 ? `\nOther close matches: ${others.join(", ")}` : "";
      return {
        content: [{ type: "text" as const, text: injectionText(skill.name, skill.filePath, bodyOf(skill.filePath), extra) }],
        details: { skill: skill.name, matches: hits.slice(0, 4).map((hit) => hit.name) },
      };
    },
  };

  pi.on("session_start", () => {
    enabled = loadConfig("skillInject", DEFAULTS).enabled === true;
    saved = enabled;
    known = [];
    triggerCache.clear();
  });

  pi.on("before_agent_start", (event, ctx) => {
    if (!enabled) return undefined;
    const visible = event.systemPromptOptions.skills.filter((skill) => !skill.disableModelInvocation);
    known = visible.map((skill) => ({ name: skill.name, description: skill.description, filePath: skill.filePath, triggers: triggersOf(skill.filePath) }));
    event.systemPromptOptions.skills = [];
    if (!searchRegistered && known.length > 0) {
      pi.registerTool(searchTool);
      searchRegistered = true;
    }
    if (event.messageType !== "user") return undefined;
    const top = topAboveThreshold(search(buildIndex(known), event.prompt));
    if (top === undefined) return undefined;
    const skill = known.find((s) => s.name === top.name);
    if (skill === undefined) return undefined;
    const injected = ctx.sessionManager.buildContextEntries().some((entry) => {
      const e = entry as { type?: string; customType?: string; details?: { skill?: string } };
      return e.type === "custom_message" && e.customType === ENTRY && e.details?.skill === skill.name;
    });
    if (injected) return undefined;
    return {
      message: {
        customType: ENTRY,
        content: injectionText(skill.name, skill.filePath, bodyOf(skill.filePath)),
        display: false,
        details: { skill: skill.name, score: top.score },
      },
    };
  });

  registerSettingRows("skill-inject", () =>
    skillInjectRows({
      isOn: () => saved,
      setOn: (on) => {
        saved = on;
      },
    }),
  );
}

export default function skillInject(pi: ExtensionAPI): void {
  install(pi);
}
