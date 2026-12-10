import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { readFileSync } from "node:fs";
import { clampCount, SECOND_MS, unitsNote } from "../_shared/units.ts";
import { label } from "./label.ts";
import { thing } from "../../outside/extra/thing.ts";
import "./label.test.ts";

export default function (pi: ExtensionAPI) {
  pi.on("tool_call", (event) => {
    const n = clampCount(event.count, 3);
    if (label(n) === "many") return { block: true, reason: "too many" };
    return undefined;
  });
}
