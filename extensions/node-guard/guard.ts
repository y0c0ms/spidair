// Pure decisions for node-guard. No Pi, network or filesystem calls here, so tests load this file directly.
import { field, type RunningModel } from "./llamaswap.ts";
import type { Vram } from "./vram.ts";

export interface NodeConfig {
  url: string;
  vramUsedPath?: string;
  vramTotalPath?: string;
  localProviders: string[];
}

export interface ModelConfig {
  vramMiB?: number;
  loadSeconds?: number;
}

export interface GuardConfig {
  nodes: Record<string, NodeConfig>;
  models: Record<string, ModelConfig>;
}

export type Decision =
  | { kind: "ready" }
  | { kind: "loading" }
  | { kind: "load" }
  | { kind: "swap"; others: RunningModel[] }

const str = (v: unknown): string | undefined => (typeof v === "string" && v !== "" ? v : undefined);
const pos = (v: unknown): number | undefined => (typeof v === "number" && Number.isFinite(v) && v > 0 ? v : undefined);

// Keeps well-formed entries only. A bad node is dropped, so it never guards anything.
export function parseConfig(raw: unknown): GuardConfig {
  const nodes: Record<string, NodeConfig> = {};
  const rawNodes = field(raw, "nodes");
  const nodeNames = typeof rawNodes === "object" && rawNodes !== null ? Object.keys(rawNodes) : [];
  for (const name of nodeNames) {
    const n = field(rawNodes, name);
    const url = str(field(n, "url"));
    if (!url) continue;
    const providers = field(n, "localProviders");
    nodes[name] = {
      url: url.replace(/\/+$/, ""),
      vramUsedPath: str(field(n, "vramUsedPath")),
      vramTotalPath: str(field(n, "vramTotalPath")),
      localProviders: Array.isArray(providers) ? providers.filter((p): p is string => typeof p === "string") : [],
    };
  }
  const models: Record<string, ModelConfig> = {};
  const rawModels = field(raw, "models");
  const modelIds = typeof rawModels === "object" && rawModels !== null ? Object.keys(rawModels) : [];
  for (const id of modelIds) {
    const m = field(rawModels, id);
    models[id] = { vramMiB: pos(field(m, "vramMiB")), loadSeconds: pos(field(m, "loadSeconds")) };
  }
  return { nodes, models };
}

// The first node that lists this Pi provider as local. Undefined means the request is not guarded.
export function nodeForProvider(cfg: GuardConfig, provider: string): [string, NodeConfig] | undefined {
  return Object.entries(cfg.nodes).find(([, n]) => n.localProviders.includes(provider));
}

export interface DecideInput {
  running: RunningModel[];
  target: string;
  vram?: Vram;
  models: Record<string, ModelConfig>;
}

// Decides what a request for `target` needs. `stopping` models are ignored: they are leaving.
// No VRAM pre-check (operator, 2026-11-29): the estimate refused loads that fit; llama-swap unloads others first.
export function decide(input: DecideInput): Decision {
  const live = input.running.filter((r) => r.state !== "stopping");
  const targetEntry = live.find((r) => r.model === input.target);
  if (targetEntry?.state === "ready") return { kind: "ready" };

  const others = live.filter((r) => r.model !== input.target);
  if (others.length > 0) return { kind: "swap", others };
  return targetEntry ? { kind: "loading" } : { kind: "load" };
}

// "45s", "2m 5s", "3m". Input is seconds.
export function fmtSeconds(seconds: number): string {
  const r = Math.round(seconds);
  if (r < 60) return `${r}s`;
  const m = Math.floor(r / 60);
  const s = r % 60;
  return s === 0 ? `${m}m` : `${m}m ${s}s`;
}
