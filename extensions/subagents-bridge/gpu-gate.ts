// GPU gate for the subagent tool. A child may not load a heavy local model beside the one already loaded.
// The check reads the requested child models from the call (top-level model, tasks[], chain steps and parallel
// groups), resolves the model a child without its own model would use, and blocks a heavy local model that
// differs from the loaded one. Cloud models always pass, and so does the same local model as the parent.
// Pure apart from the injected loadedOn lookup, so the tests load this file directly.
import { nodeForProvider, type GuardConfig } from "../node-guard/guard.ts";

// A local model at or above this VRAM (MiB) counts as heavy. A local model with no VRAM figure in the config is heavy too.
export const HEAVY_MIB = 4096;
const THINKING_LEVELS: Record<string, true> = { off: true, minimal: true, low: true, medium: true, high: true, xhigh: true, max: true };

export interface GateEnv {
  cfg: GuardConfig;
  // subagents.agentOverrides.<name>.model from Pi's settings, and subagents.defaultModel.
  agentModels: Record<string, string>;
  defaultModel?: string;
  // Model ids loaded on a node right now (llama-swap state). Throws when the state cannot be read.
  loadedOn(node: string): Promise<string[]>;
  heavyMiB?: number;
}

export interface Target {
  agent?: string;
  model?: string;
}

const isObject = (v: unknown): v is Record<string, unknown> => v !== null && typeof v === "object" && !Array.isArray(v);
const str = (v: unknown): string | undefined => (typeof v === "string" && v !== "" ? v : undefined);

/** Every child the call would start, with the model it names. A top-level call is one child. */
export function requestedTargets(input: unknown): Target[] {
  if (!isObject(input)) return [];
  const targets: Target[] = [{ agent: str(input.agent), model: str(input.model) }];
  if (Array.isArray(input.tasks)) {
    for (const t of input.tasks) if (isObject(t)) targets.push({ agent: str(t.agent), model: str(t.model) });
  }
  if (Array.isArray(input.chain)) {
    for (const step of input.chain) {
      if (!isObject(step)) continue;
      if (Array.isArray(step.parallel)) {
        for (const t of step.parallel) if (isObject(t)) targets.push({ agent: str(t.agent), model: str(t.model) });
      } else {
        targets.push({ agent: str(step.agent), model: str(step.model) });
      }
    }
  }
  return targets;
}

// Drops a thinking suffix such as provider/id:high. The suffix is kept only when it is a known level.
function withoutThinking(model: string): string {
  const at = model.lastIndexOf(":");
  return at > 0 && THINKING_LEVELS[model.slice(at + 1)] === true ? model.slice(0, at) : model;
}

// The node and bare id of a local model. Undefined for a cloud model. A bare id is local only when the config lists it.
function localOf(model: string, cfg: GuardConfig): { node: string; id: string } | undefined {
  const name = withoutThinking(model);
  const slash = name.indexOf("/");
  if (slash > 0) {
    const hit = nodeForProvider(cfg, name.slice(0, slash));
    return hit ? { node: hit[0], id: name.slice(slash + 1) } : undefined;
  }
  const first = Object.keys(cfg.nodes)[0];
  return first !== undefined && cfg.models[name] !== undefined ? { node: first, id: name } : undefined;
}

// The model a child runs: its own model, else the agent's override, else the default. Undefined means the parent's model.
function effectiveModel(t: Target, env: GateEnv): string | undefined {
  const model = t.model ?? (t.agent !== undefined ? env.agentModels[t.agent] : undefined) ?? env.defaultModel;
  return model === undefined || model === "inherit" ? undefined : model;
}

/** The reason a call must not start, or undefined when it may start. Throws when the GPU state cannot be read. */
export async function gateSubagentInput(input: unknown, env: GateEnv): Promise<string | undefined> {
  if (isObject(input) && input.workflow !== undefined) {
    return "subagent blocked: workflow scripts are off in spidair, because a script hides the child's model from the GPU check.";
  }
  const heavyMiB = env.heavyMiB ?? HEAVY_MIB;
  const loadedCache = new Map<string, string[]>();
  for (const t of requestedTargets(input)) {
    const model = effectiveModel(t, env);
    if (model === undefined) continue;
    const local = localOf(model, env.cfg);
    if (local === undefined) continue;
    const mib = env.cfg.models[local.id]?.vramMiB;
    if (mib !== undefined && mib < heavyMiB) continue;
    let loaded = loadedCache.get(local.node);
    if (loaded === undefined) {
      loaded = await env.loadedOn(local.node);
      loadedCache.set(local.node, loaded);
    }
    const others = loaded.filter((m) => m !== local.id);
    if (others.length > 0) {
      return `subagent blocked: ${local.id} is a heavy local model and ${others.join(", ")} is already loaded on ${local.node}. `
        + "The GPU holds one heavy model. Use the loaded model (the same model as the parent) or a cloud model for this child.";
    }
  }
  return undefined;
}
