import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

const LIMIT = 3;

function label(count: number): string {
  return count > LIMIT ? "many" : "few";
}

function half(n: number): number {
  return Math.floor(n / 2);
}

export default function (pi: ExtensionAPI) {
  let hits = 0;
  let budget = 0;
  let seen: string[] = [];

  // A module-level style helper that writes factory state through a ctx-taking call.
  function bump(by: number, ctx: ExtensionContext): void {
    hits += by;
    if (hits > LIMIT) ctx?.ui?.notify(`over ${hits}`, "warning");
  }

  pi.on("message_end", (event, ctx) => {
    const role = event.message?.role ?? "unknown";
    const tag = event.message?.role === "assistant" ? "a" : "u";
    const text = `${tag}:${label(hits)}`;
    for (const s of seen) {
      if (s === "stop") break;
      if (s === "skip") continue;
      hits += 1;
    }
    switch (tag) {
      case "a":
        seen.push("bot");
        break;
      default:
        seen.push("other");
    }
    if (seen.some((s) => s === "stop")) {
      hits += 2;
    }
    if (typeof event.text === "string") {
      hits += 1;
    }
    bump(half(hits), ctx);
    pi.sendMessage(text);
    if (role === "user") return "user";
    return undefined;
  });

  pi.on("input", (event) => {
    while (budget < LIMIT) {
      budget += 1;
    }
    try {
      seen.push("input");
    } catch (error) {
      hits = -1;
    }
  });

  pi.on("tool_call", (event) => {
    if (event.toolName === "dangerous") {
      return { block: true, reason: "dangerous tool" };
    }
    return undefined;
  });
}
