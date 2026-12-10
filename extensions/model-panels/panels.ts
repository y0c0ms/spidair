// /model and /login as two-pane overlays (see pane.ts). Opened by the status-line prompt for `/model` and `/login`.
// Pi APIs: ctx.ui.custom with overlay (docs/extensions.md "Overlay Mode"), pi.setModel and pi.registerProvider
// (ExtensionAPI), ctx.modelRegistry (ExtensionContext), ctx.ui.select and ctx.ui.input (ExtensionUIContext).
// Login methods run Pi's own flow: the prompt submits "/login <provider>" to the built-in handler, which opens the
// OAuth or API-key dialog (docs/extensions.md "Custom Editor" for the submit path).
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import type { ExtensionAPI, ExtensionContext, Theme } from "@earendil-works/pi-coding-agent";
import type { Component, TUI } from "@earendil-works/pi-tui";
import type { SlashCommand } from "../status-line/frame-editor.ts";
import { writeFileAtomic } from "../../lib/atomic.mjs";
import { favoriteGroup, modelGroups, type CatalogModel } from "./catalog.ts";
import { syncCycleModels } from "../../lib/favorites/cycle.mjs";
import { loadFavorites, saveFavorites, withRecent, type Favorites } from "../../lib/favorites/favorites.mjs";
import { baseLoginGroups, loadBaseProviders, type BaseProvider } from "./login-list.ts";
import {
  loadSavedLlamaSwap,
  normalizeRoot,
  realScanDeps,
  runSetup,
  saveLlamaSwap,
  scanLocal,
  type SavedLlamaSwap,
  type SetupUi,
} from "./llama-swap.ts";
import { handlePaneKey, highlighted, newPaneState, renderPanes, type Group, type PaneAction, type PaneState } from "./pane.ts";
import { detectMode, type ColorMode } from "../../assets/mascot/render.ts";
const SWITCH_VIEW: View = { title: "Switch", hint: "↑↓ move · enter switch · esc cancel" };

// The panel surface: a background a little different from the terminal, so the overlay does not blend into the text
// behind it. Colour depth from lib/terminal.mjs (via detectMode): truecolor, the 256-colour index, or none (NO_COLOR).
const SURFACE_TRUECOLOR = "\x1b[48;2;38;42;52m";
const SURFACE_256 = "\x1b[48;5;236m";
const RESET = "\x1b[0m";

export function surfaceCode(mode: ColorMode): string {
  if (mode === "truecolor") return SURFACE_TRUECOLOR;
  if (mode === "ansi256") return SURFACE_256;
  return "";
}

// Every line gets the surface background. A reset inside a line (from a coloured cell) restores it after the reset.
export function surfaced(lines: string[], mode: ColorMode = detectMode(process.env)): string[] {
  const bg = surfaceCode(mode);
  if (bg === "") return lines;
  return lines.map((line) => `${bg}${line.split(RESET).join(`${RESET}${bg}`)}${RESET}`);
}

const LOGIN_FILE = fileURLToPath(new URL("../../config/login-providers.json", import.meta.url));
const PROFILES_FILE = fileURLToPath(new URL("../../config/model-profiles.json", import.meta.url));

interface View {
  title: string;
  hint: string;
}

const MODEL_VIEW: View = { title: "Models", hint: "↑↓ move · ←→ pane · filter · enter select · alt+s fav · ctrl+d subagent · ctrl+r reload · esc" };
const LOGIN_VIEW: View = { title: "Log in", hint: "↑↓ move · ←→ pane · enter choose · esc cancel" };
const MAX_ROWS = 12;

// What a panel does without closing: alt+s toggles favourite; ctrl+d sets default subagent model; ctrl+r reloads.
export interface PanelHooks<T> {
  regroup?: (picked: T) => Group<T>[];
  setSubagentDefault?: (picked: T) => Group<T>[];
  reload?: () => Promise<Group<T>[]>;
}

// The overlay body. Keys go through handlePaneKey; a select or cancel closes it through done().
// Favourite and reload keep the panel open and keep the cursor on the same row by label.
export class PaneComponent<T> implements Component {
  state: PaneState<T>;
  readonly tui: TUI;
  readonly theme: Theme;
  readonly view: View;
  readonly done: (action: PaneAction<T>) => void;
  readonly hooks: PanelHooks<T>;
  private reloading = false;

  constructor(tui: TUI, theme: Theme, state: PaneState<T>, view: View, done: (action: PaneAction<T>) => void, hooks: PanelHooks<T> = {}) {
    this.tui = tui;
    this.theme = theme;
    this.state = state;
    this.view = view;
    this.done = done;
    this.hooks = hooks;
  }

  render(width: number): string[] {
    const lines = renderPanes(this.state, width, {
      title: this.reloading ? `${this.view.title} · reloading…` : this.view.title,
      hint: this.view.hint,
      maxRows: MAX_ROWS,
      highlight: (text) => this.theme.fg("accent", text),
      owner: (text) => this.theme.fg("mdLink", text),
      border: (text) => this.theme.fg("borderAccent", text),
    });
    return surfaced(lines);
  }

  handleInput(data: string): void {
    const next = handlePaneKey(this.state, data);
    if (next.action?.kind === "favorite") {
      if (this.hooks.regroup) this.state = this.withGroups(this.hooks.regroup(next.action.row.value), next.action.row.label);
      this.tui.requestRender();
      return;
    }
    if (next.action?.kind === "subagentDefault") {
      if (this.hooks.setSubagentDefault) {
        const baseLabel = next.action.row.label.replace(/ \[sub\]$/, "");
        this.state = this.withGroups(this.hooks.setSubagentDefault(next.action.row.value), baseLabel);
      }
      this.tui.requestRender();
      return;
    }
    if (next.action?.kind === "reload") {
      this.reload();
      return;
    }
    this.state = next.state;
    if (next.action) {
      this.done(next.action);
      return;
    }
    this.tui.requestRender();
  }

  // Asks the hook for refreshed groups. The hook never rejects: it reports its own failures.
  private reload(): void {
    const reload = this.hooks.reload;
    if (!reload || this.reloading) return;
    const label = highlighted(this.state).row?.label ?? "";
    this.reloading = true;
    this.tui.requestRender();
    void reload().then((groups) => {
      this.state = this.withGroups(groups, label);
      this.reloading = false;
      this.tui.requestRender();
    });
  }

  // New groups, with the cursor on the same row by label (ignoring any [sub] suffix toggle).
  private withGroups(groups: Group<T>[], label: string): PaneState<T> {
    const next: PaneState<T> = { ...this.state, groups };
    const clean = (s: string) => s.replace(/ \[sub\]$/, "");
    const target = clean(label);
    const index = highlighted(next).group?.rows.findIndex((r) => clean(r.label) === target) ?? -1;
    return index >= 0 ? { ...next, row: index } : next;
  }

  invalidate(): void {}
}

function runPanel<T>(ctx: ExtensionContext, groups: Group<T>[], filter: string, view: View, hooks: PanelHooks<T> = {}): Promise<PaneAction<T> | undefined> {
  return ctx.ui.custom<PaneAction<T>>(
    (tui, theme, _keybindings, done) => new PaneComponent(tui, theme, newPaneState(groups, filter), view, done, hooks),
    { overlay: true, overlayOptions: { anchor: "center", width: "80%", maxHeight: "80%" } },
  );
}

// Registers the saved llama-swap server with Pi for this session. The provider keeps Pi's OpenAI-compatible
// request path and needs no key, as the launcher does for the bundled catalog.
export function registerSavedLlamaSwap(pi: ExtensionAPI, saved: SavedLlamaSwap): void {
  if (saved.models.length === 0) return;
  pi.registerProvider("llama-swap", {
    baseUrl: `${saved.baseUrl}/v1`,
    api: "openai-completions",
    apiKey: "none",
    models: saved.models.map((id) => ({
      id,
      name: id,
      reasoning: false,
      input: ["text"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
      contextWindow: 131072,
      maxTokens: 32768,
    })),
  });
}

async function useModel(pi: ExtensionAPI, ctx: ExtensionContext, picked: CatalogModel): Promise<void> {
  const model = ctx.modelRegistry.find(picked.provider, picked.id);
  if (!model) {
    ctx.ui.notify(`Model not found: ${picked.provider}/${picked.id}`, "error");
    return;
  }
  const ok = await pi.setModel(model);
  if (ok) {
    rememberSwitch(ctx, picked);
    ctx.ui.notify(`Model: ${model.id}`, "info");
  }
  else ctx.ui.notify(`No credentials for ${model.provider}. Log in first with /login.`, "error");
}

async function openModels(pi: ExtensionAPI, ctx: ExtensionContext, query: string): Promise<void> {
  const registry = ctx.modelRegistry;
  if (query !== "") {
    const exact = registry.getAll().find((m) => m.id === query || `${m.provider}/${m.id}` === query);
    if (exact) {
      await useModel(pi, ctx, exact);
      return;
    }
  }
  const current = ctx.model ? { provider: ctx.model.provider, id: ctx.model.id } : undefined;
  // Favourites live in the agent dir the launcher sets. Without it the panel still opens: no favourite is shown,
  // and alt+s says it cannot save.
  let agentDir: string | undefined;
  let favorites: Favorites = { ids: new Set(), recent: [] };
  let subagentDefault: string | undefined;
  try {
    agentDir = sessionAgentDir();
    favorites = loadFavorites(agentDir);
    subagentDefault = loadSubagentDefaultModel(agentDir);
  } catch (err) {
    ctx.ui.notify(`Favourites unavailable: ${err instanceof Error ? err.message : String(err)}`, "error");
  }
  // alt+s: toggles the model's favourite, saves it, and returns the regrouped list. The panel stays open.
  const regroup = (picked: CatalogModel): Group<CatalogModel>[] => {
    if (agentDir === undefined) {
      ctx.ui.notify("Favourites cannot be saved here: the agent dir is not set", "error");
      return modelGroups(registry, current, favorites.ids, subagentDefault);
    }
    const key = `${picked.provider}/${picked.id}`;
    const ids = new Set(favorites.ids);
    if (ids.has(key)) ids.delete(key);
    else ids.add(key);
    favorites = { ids, recent: favorites.recent };
    try {
      saveFavorites(agentDir, favorites);
      syncCycleModels(agentDir, favorites.ids);
    } catch (err) {
      ctx.ui.notify(`Could not save favourites: ${err instanceof Error ? err.message : String(err)}`, "error");
    }
    return modelGroups(registry, current, favorites.ids, subagentDefault);
  };
  // ctrl+d: toggles the default subagent model (explicit model on a subagent call still overrides it).
  const setSubagentDefault = (picked: CatalogModel): Group<CatalogModel>[] => {
    if (agentDir === undefined) {
      ctx.ui.notify("Default subagent model cannot be saved: the agent dir is not set", "error");
      return modelGroups(registry, current, favorites.ids, subagentDefault);
    }
    const key = `${picked.provider}/${picked.id}`;
    const nextDefault = subagentDefault === key ? undefined : key;
    try {
      saveSubagentDefaultModel(agentDir, nextDefault);
      subagentDefault = nextDefault;
      ctx.ui.notify(
        nextDefault
          ? `Default subagent model: ${nextDefault} (explicit subagent model still overrides)`
          : "Cleared default subagent model",
        "info",
      );
    } catch (err) {
      ctx.ui.notify(`Could not save default subagent model: ${err instanceof Error ? err.message : String(err)}`, "error");
    }
    return modelGroups(registry, current, favorites.ids, subagentDefault);
  };
  // ctrl+r: re-reads models.json and asks every discovery provider for its models, then returns the list. The registry
  // reports a provider that failed; the panel keeps the list it had and says why.
  const reload = async (): Promise<Group<CatalogModel>[]> => {
    try {
      const result = await registry.refresh();
      if (result.errors.size > 0) {
        ctx.ui.notify(`Reload: ${[...result.errors].map(([provider, err]) => `${provider}: ${String(err)}`).join("; ")}`, "error");
      }
    } catch (err) {
      ctx.ui.notify(`Reload failed: ${err instanceof Error ? err.message : String(err)}`, "error");
    }
    return modelGroups(registry, current, favorites.ids, subagentDefault);
  };
  const action = await runPanel(ctx, modelGroups(registry, current, favorites.ids, subagentDefault), query, MODEL_VIEW, {
    regroup,
    setSubagentDefault,
    reload,
  });
  if (action?.kind === "select") await useModel(pi, ctx, action.row.value);
}

export function loadSubagentDefaultModel(agentDir: string): string | undefined {
  try {
    const parsed = JSON.parse(readFileSync(join(agentDir, "settings.json"), "utf8")) as Record<string, unknown>;
    const sub = parsed?.subagents as Record<string, unknown> | undefined;
    return typeof sub?.defaultModel === "string" && sub.defaultModel.trim() ? sub.defaultModel.trim() : undefined;
  } catch {
    return undefined;
  }
}

export function saveSubagentDefaultModel(agentDir: string, modelKey: string | undefined): void {
  const file = join(agentDir, "settings.json");
  let existing: Record<string, unknown> = {};
  try {
    const parsed = JSON.parse(readFileSync(file, "utf8"));
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) existing = parsed as Record<string, unknown>;
  } catch {
    // start fresh if missing/unreadable
  }
  const sub =
    existing.subagents && typeof existing.subagents === "object" && !Array.isArray(existing.subagents)
      ? { ...(existing.subagents as Record<string, unknown>) }
      : {};
  if (modelKey) sub.defaultModel = modelKey;
  else delete sub.defaultModel;
  writeFileAtomic(file, `${JSON.stringify({ ...existing, subagents: sub }, null, 2)}\n`);
}

// /switch: the favourite models only, most recently used first. Ctrl+P walks the same list.
async function openSwitch(pi: ExtensionAPI, ctx: ExtensionContext): Promise<void> {
  let favorites: Favorites;
  try {
    favorites = loadFavorites(sessionAgentDir());
  } catch (err) {
    ctx.ui.notify(`Favourites unavailable: ${err instanceof Error ? err.message : String(err)}`, "error");
    return;
  }
  if (favorites.ids.size === 0) {
    ctx.ui.notify("No favourite models yet. Open /model and press alt+s on the models you use.", "info");
    return;
  }
  const current = ctx.model ? { provider: ctx.model.provider, id: ctx.model.id } : undefined;
  const group = favoriteGroup(ctx.modelRegistry, current, favorites);
  if (group.rows.length === 0) {
    ctx.ui.notify("None of the favourite models is available with the current providers.", "info");
    return;
  }
  const action = await runPanel(ctx, [group], "", SWITCH_VIEW);
  if (action?.kind === "select") await useModel(pi, ctx, action.row.value);
}

// The agent dir the launcher gave this session. The favourites and the Ctrl+P list are written there.
function sessionAgentDir(): string {
  const dir = process.env.SPIDAIR_CODING_AGENT_DIR;
  if (!dir) throw new Error("SPIDAIR_CODING_AGENT_DIR is not set: start spidair to use favourites");
  return dir;
}

// The switched-to model moves to the front of the recent list, which /switch orders by.
function rememberSwitch(ctx: ExtensionContext, model: CatalogModel): void {
  try {
    const agentDir = sessionAgentDir();
    saveFavorites(agentDir, withRecent(loadFavorites(agentDir), `${model.provider}/${model.id}`));
  } catch (err) {
    ctx.ui.notify(`Recent models not saved: ${err instanceof Error ? err.message : String(err)}`, "error");
  }
}

export { sessionAgentDir, openSwitch };

// The saved llama-swap entry, or undefined. A broken spidair config is reported, not overwritten.
function savedLlamaSwap(ctx: ExtensionContext): SavedLlamaSwap | undefined {
  try {
    return loadSavedLlamaSwap();
  } catch (err) {
    ctx.ui.notify(`spidair config is not valid JSON: ${err instanceof Error ? err.message : String(err)}`, "error");
    return undefined;
  }
}

// The llama-swap root in config/model-profiles.json, read only.
function profileLlamaSwapRoot(): string | undefined {
  try {
    const parsed: unknown = JSON.parse(readFileSync(PROFILES_FILE, "utf8"));
    if (typeof parsed !== "object" || parsed === null || !("providers" in parsed)) return undefined;
    const providers = parsed.providers;
    if (typeof providers !== "object" || providers === null || !("llama-swap" in providers)) return undefined;
    const entry = providers["llama-swap"];
    if (typeof entry !== "object" || entry === null || !("baseUrl" in entry) || typeof entry.baseUrl !== "string") return undefined;
    return normalizeRoot(entry.baseUrl);
  } catch {
    return undefined;
  }
}

// The custom setup of llama-swap: detection, the user's confirmation, a test, then save and register.
async function setupLlamaSwap(pi: ExtensionAPI, ctx: ExtensionContext): Promise<void> {
  const ui: SetupUi = {
    select: (title, options) => ctx.ui.select(title, options),
    input: (title, placeholder) => ctx.ui.input(title, placeholder),
    notify: (message, type) => ctx.ui.notify(message, type),
  };
  const saved = savedLlamaSwap(ctx);
  const local = scanLocal(realScanDeps());
  const candidates = [saved?.baseUrl, profileLlamaSwapRoot(), ...local.candidates.map((c) => c.root)].filter(
    (r): r is string => r !== undefined,
  );
  await runSetup(ui, {
    candidates,
    fetcher: (url, init) => fetch(url, init),
    save: (value) => saveLlamaSwap(value),
    register: (value) => registerSavedLlamaSwap(pi, value),
  });
}

// What one base entry does when chosen.
async function runEntry(pi: ExtensionAPI, ctx: ExtensionContext, entry: BaseProvider, submitLogin: (text: string) => void): Promise<void> {
  if (entry.method === "llama-swap") {
    await setupLlamaSwap(pi, ctx);
    return;
  }
  if (entry.method === "unsupported") {
    ctx.ui.notify(`${entry.label}: ${entry.note}`, "info");
    return;
  }
  if (entry.piProvider !== null) submitLogin(`/login ${entry.piProvider}`);
}

// /login: the maintained base list (config/login-providers.json), the signed-in marker, and the add entry.
async function openLogin(pi: ExtensionAPI, ctx: ExtensionContext, query: string, submitLogin: (text: string) => void): Promise<void> {
  const entries = loadBaseProviders(LOGIN_FILE);
  const saved = savedLlamaSwap(ctx);
  const registry = ctx.modelRegistry;
  const groups = baseLoginGroups(entries, (entry) => ({
    env: process.env,
    status: entry.piProvider !== null ? registry.getProviderAuthStatus(entry.piProvider) : undefined,
    savedLlamaSwap: saved !== undefined,
  }));
  const action = await runPanel(ctx, groups, query, LOGIN_VIEW);
  if (action?.kind === "select") await runEntry(pi, ctx, action.row.value, submitLogin);
}

// Opens the panel for `/model` or `/login`. submitLogin hands a line to Pi's built-in command handler.
export async function openSlashPanel(
  pi: ExtensionAPI,
  ctx: ExtensionContext,
  command: SlashCommand,
  submitLogin: (text: string) => void,
): Promise<void> {
  if (command.name === "model") {
    await openModels(pi, ctx, command.arg);
    return;
  }
  if (command.name === "switch") {
    await openSwitch(pi, ctx);
    return;
  }
  await openLogin(pi, ctx, command.arg, submitLogin);
}

