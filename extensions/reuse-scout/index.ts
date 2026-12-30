// reuse_scout tool: before adding a dependency or writing more than ~100 lines, check public code per part and get
// BORROW / KITBASH / WRITE. Pi APIs: pi.registerTool (ExtensionAPI). The pipeline does the work (pipeline.ts).
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import { runScout } from "./pipeline.ts";
import type { ReuseScoutDeps } from "./pipeline.ts";

export const SCOUT_TOOL = "reuse_scout";

const PartParams = Type.Object({
  name: Type.String({ description: "Short label of one reusable function or subsystem, e.g. PDF text extraction." }),
  role: Type.String({ description: "What this part must do, one sentence." }),
  candidates: Type.Optional(
    Type.Array(Type.String(), {
      maxItems: 8,
      description:
        "Names you already know for this part: crate or npm or PyPI names, or owner/repo or GitHub URLs. The tool verifies them live.",
    }),
  ),
});

const ScoutParams = Type.Object({
  goal: Type.String({ description: "The user's goal, in one or two sentences." }),
  stack: Type.String({ description: "The project stack: rust, node, python, or another label." }),
  parts: Type.Optional(
    Type.Array(PartParams, {
      minItems: 3,
      maxItems: 6,
      description: "3 to 6 reusable parts of the goal. Omit on the first call: the tool then asks you to split the goal.",
    }),
  ),
  license_policy: Type.Optional(
    Type.Array(Type.String(), { description: "Allowed SPDX license ids. Default: the permissive set of engine/deny.toml." }),
  ),
});

/** Registers reuse_scout with the given deps (tests inject fetch, gh and ask). */
export function registerReuseScout(pi: ExtensionAPI, deps: ReuseScoutDeps = {}): void {
  pi.registerTool({
    name: SCOUT_TOOL,
    label: "Reuse scout",
    description:
      "Check public code before writing or adding a dependency. For each part of the goal it returns BORROW (use an existing " +
      "library), KITBASH (combine existing code with some glue) or WRITE (write it), with the top candidates. Call it BEFORE " +
      "adding a dependency or writing more than about 100 lines of new logic. Step 1 without parts returns the split instruction. " +
      "Step 2: for each part also list up to 5 names you already know (crates, npm or PyPI packages, or owner/repo); the tool " +
      "verifies them live and drops the ones that do not exist, then searches for more.",
    promptSnippet: "Check public code before writing or adding a dependency (BORROW/KITBASH/WRITE per part)",
    parameters: ScoutParams,
    async execute(_id, params, signal) {
      const text = await runScout(
        {
          goal: params.goal,
          stack: params.stack,
          parts: params.parts,
          license_policy: params.license_policy,
        },
        deps,
        signal,
      );
      return { content: [{ type: "text" as const, text }], details: {} };
    },
  });
}

export default function reuseScout(pi: ExtensionAPI): void {
  registerReuseScout(pi);
}
