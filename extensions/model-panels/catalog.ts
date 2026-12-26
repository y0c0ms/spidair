// Builds the /model and /switch groups from Pi's model registry.
// Pure: the registry is described by a small structural type, so tests pass a fake and Pi's ModelRegistry fits it.
import type { Favorites } from "../../lib/favorites/favorites.mjs";
import type { Group, Row } from "./pane.ts";

export interface CatalogModel {
  provider: string;
  id: string;
  name: string;
  reasoning: boolean;
  contextWindow: number;
  maxTokens?: number;
  input?: readonly string[];
  cost: { input: number; output: number };
}

export interface CatalogRegistry {
  getAll(): readonly CatalogModel[];
  getProviderDisplayName(provider: string): string;
  getProviderAuthStatus(provider: string): { configured: boolean };
}

export interface CurrentModel {
  provider: string;
  id: string;
}

const SIGNED_IN = "●";
const SIGNED_OUT = "○";
const CURRENT = "●";
const NOT_CURRENT = " ";

// "128k ctx", "1M ctx", "1.5M ctx". Unknown windows say so.
export function fmtWindow(tokens: number): string {
  if (!(tokens > 0)) return "? ctx";
  if (tokens >= 1_000_000) return `${String(Math.round(tokens / 100_000) / 10)}M ctx`;
  return `${Math.round(tokens / 1000)}k ctx`;
}

// Price per million tokens, input and output. Zero in both means the catalog has no price.
export function fmtPrice(cost: { input: number; output: number }): string {
  if (!(cost.input > 0) && !(cost.output > 0)) return "price unknown";
  return `$${cost.input}/$${cost.output} per 1M`;
}

// The footer under the list for the highlighted model: its window, output limit, capabilities and price.
export function modelFooter(model: CatalogModel, favorite = false): string {
  const parts = [`${model.id}`];
  if (favorite) parts.push("★ favorite");
  parts.push(fmtWindow(model.contextWindow));
  if (model.maxTokens && model.maxTokens > 0) parts.push(`${fmtTokens(model.maxTokens)} out`);
  if (model.reasoning) parts.push("reasoning");
  if (model.input?.includes("image")) parts.push("vision");
  parts.push(fmtPrice(model.cost));
  return parts.join(" · ");
}

function fmtTokens(tokens: number): string {
  if (tokens >= 1_000_000) return `${String(Math.round(tokens / 100_000) / 10)}M`;
  return `${Math.round(tokens / 1000)}k`;
}

// One picker row for a model. `favorites` holds "provider/id" keys; `subagentDefault` is an optional "provider/id".
function modelRow(
  model: CatalogModel,
  current: CurrentModel | undefined,
  favorites: ReadonlySet<string>,
  subagentDefault?: string,
): Row<CatalogModel> {
  const key = `${model.provider}/${model.id}`;
  const isCurrent = current !== undefined && current.provider === model.provider && current.id === model.id;
  const isSubDefault = subagentDefault !== undefined && subagentDefault === key;
  const thinking = model.reasoning ? "thinking" : "no thinking";
  const baseFooter = modelFooter(model, favorites.has(key));
  return {
    label: isSubDefault ? `${model.id} [sub]` : model.id,
    detail: `${fmtWindow(model.contextWindow)} · ${thinking} · ${fmtPrice(model.cost)}`,
    columns: [fmtWindow(model.contextWindow), thinking, fmtPrice(model.cost)],
    favorite: favorites.has(key),
    footer: isSubDefault ? `${baseFooter} · default subagent model` : baseFooter,
    mark: isCurrent ? CURRENT : NOT_CURRENT,
    search: `${model.provider} ${model.id} ${model.name}${isSubDefault ? " subagent default" : ""}`.toLowerCase(),
    value: model,
  };
}

// One group per provider. A favourite sorts first within its provider, the rest by id.
// Providers with credentials come first, then by name.
export function modelGroups(
  registry: CatalogRegistry,
  current: CurrentModel | undefined,
  favorites: ReadonlySet<string> = new Set(),
  subagentDefault?: string,
): Group<CatalogModel>[] {
  const byProvider = new Map<string, CatalogModel[]>();
  for (const model of registry.getAll()) {
    const list = byProvider.get(model.provider) ?? [];
    list.push(model);
    byProvider.set(model.provider, list);
  }
  const entries = [...byProvider].map(([provider, models]) => {
    const configured = registry.getProviderAuthStatus(provider).configured;
    const rows = models
      .slice()
      .sort((a, b) => Number(favorites.has(`${b.provider}/${b.id}`)) - Number(favorites.has(`${a.provider}/${a.id}`)) || a.id.localeCompare(b.id))
      .map((model) => modelRow(model, current, favorites, subagentDefault));
    const group: Group<CatalogModel> = {
      label: registry.getProviderDisplayName(provider),
      mark: configured ? SIGNED_IN : SIGNED_OUT,
      rows,
    };
    return { configured, group };
  });
  return entries
    .slice()
    .sort((a, b) => Number(b.configured) - Number(a.configured) || a.group.label.localeCompare(b.group.label))
    .map((entry) => entry.group);
}

// One group of the favourite models for /switch: the models switched to most recently come first, then the other
// favourites by key. Favourites the registry does not know are left out.
export function favoriteGroup(registry: CatalogRegistry, current: CurrentModel | undefined, favorites: Favorites): Group<CatalogModel> {
  const recentRank = new Map(favorites.recent.map((key, i) => [key, i]));
  const rank = (model: CatalogModel): number => recentRank.get(`${model.provider}/${model.id}`) ?? Number.MAX_SAFE_INTEGER;
  const rows = registry
    .getAll()
    .filter((model) => favorites.ids.has(`${model.provider}/${model.id}`))
    .sort((a, b) => rank(a) - rank(b) || `${a.provider}/${a.id}`.localeCompare(`${b.provider}/${b.id}`))
    .map((model) => modelRow(model, current, favorites.ids));
  return { label: "Favourites", mark: SIGNED_IN, rows };
}
