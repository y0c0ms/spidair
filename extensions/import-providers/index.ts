// /import-providers: copies providers and API keys from another harness (omp or Pi) into spidair. Pick the harness, toggle
// providers, import. OAuth sign-ins are never copied: an OAuth provider is imported and then needs /login here.
// Nothing about a key is ever printed; messages name providers only.
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import type { ExtensionAPI, ExtensionCommandContext } from "@earendil-works/pi-coding-agent";
import { HARNESSES, readHarness } from "../../lib/import-providers/sources.mjs";
import { applyImport, buildPlan } from "../../lib/import-providers/apply.mjs";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const CANCEL = "Cancel";
const IMPORT = "Import selected";

// Providers spidair already defines (catalog). They keep resolving through spidair's own secret chain, so they are not offered.
function catalogIds(): Set<string> {
  const catalog = JSON.parse(readFileSync(join(ROOT, "config", "model-profiles.json"), "utf8"));
  return new Set(Object.keys(catalog.providers));
}

// The launcher sets SPIDAIR_CODING_AGENT_DIR for the child. Pi's own getAgentDir() returns ~/.pi/agent outside that setup,
// so this reads the launcher's value and refuses to write anywhere else.
function spidairAgentDir(): string {
  const dir = process.env.SPIDAIR_CODING_AGENT_DIR;
  if (!dir) throw new Error("SPIDAIR_CODING_AGENT_DIR is not set: /import-providers must run inside spidair");
  return dir;
}

function host(baseUrl: string | undefined): string | undefined {
  if (!baseUrl) return undefined;
  try {
    return new URL(baseUrl).host;
  } catch {
    return undefined;
  }
}

function describe(row: { apiKey?: string; oauth: boolean; definition?: unknown; baseUrl?: string; dropped: string[] }): string {
  const parts: string[] = [];
  if (row.apiKey) parts.push("api key");
  else if (row.oauth) parts.push("sign-in needed after import");
  else if (row.definition) parts.push("no key in source: add one later");
  const endpoint = host(row.baseUrl);
  if (row.definition && endpoint) parts.push(`endpoint ${endpoint}`);
  if (row.dropped.length > 0) parts.push(`not carried over: ${row.dropped.join(", ")}`);
  return parts.join(" · ");
}

async function importProviders(_args: string, ctx: ExtensionCommandContext): Promise<void> {
  // The picker needs the interactive UI. Without it there is nothing to import from the keyboard, so return quietly.
  if (!ctx.hasUI) return;
  const harnessLabels = Object.values(HARNESSES).map((h) => h.label);
  const picked = await ctx.ui.select("Import providers from", [...harnessLabels, CANCEL]);
  const harness = Object.keys(HARNESSES).find((k) => HARNESSES[k as keyof typeof HARNESSES].label === picked);
  if (!harness) return;

  const reserved = catalogIds();
  const all = readHarness(harness) as Array<{ id: string; apiKey?: string; oauth: boolean; definition?: unknown; baseUrl?: string; dropped: string[] }>;
  const rows = all.filter((r) => !reserved.has(r.id));
  const hidden = all.filter((r) => reserved.has(r.id)).map((r) => r.id);
  if (rows.length === 0) {
    ctx.ui.notify(`No importable providers in ${HARNESSES[harness as keyof typeof HARNESSES].label}`, "info");
    return;
  }

  const selected = new Set(rows.map((r) => r.id));
  for (;;) {
    const labelToId = new Map<string, string>();
    const items = rows.map((r) => {
      const label = `${selected.has(r.id) ? "[x]" : "[ ]"} ${r.id}${describe(r) ? `  (${describe(r)})` : ""}`;
      labelToId.set(label, r.id);
      return label;
    });
    const choice = await ctx.ui.select(`Select providers (${selected.size} selected)`, [...items, IMPORT, CANCEL]);
    if (!choice || choice === CANCEL) return;
    if (choice === IMPORT) break;
    const id = labelToId.get(choice);
    if (id === undefined) continue;
    if (selected.has(id)) selected.delete(id);
    else selected.add(id);
  }

  const plan = buildPlan(rows, selected, new Set());
  if (plan.apiKeys.size === 0 && plan.definitions.size === 0) {
    ctx.ui.notify("Nothing selected", "info");
    return;
  }
  const result = applyImport(spidairAgentDir(), plan);
  const lines = [`Imported: ${result.added.join(", ") || "none"}`];
  if (result.kept.length > 0) lines.push(`Already in spidair, kept as is: ${result.kept.join(", ")}`);
  if (plan.loginNeeded.length > 0) lines.push(`Sign in with /login: ${plan.loginNeeded.join(", ")}`);
  if (hidden.length > 0) lines.push(`Not offered (spidair already defines them): ${hidden.join(", ")}`);
  lines.push("Restart spidair to see these models: the model list is read when spidair starts.");
  ctx.ui.notify(lines.join("\n"), "info");
}

export default function importProvidersExtension(pi: ExtensionAPI): void {
  pi.registerCommand("import-providers", {
    description: "Import providers and API keys from pi or omp: /import-providers",
    handler: importProviders,
  });
}
