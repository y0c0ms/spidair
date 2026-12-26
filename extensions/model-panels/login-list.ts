// The maintained base list for /login (config/login-providers.json), its signed-in marker and its help text.
// Pure apart from loadBaseProviders, which reads the file. No credential is ever read or printed here: a signed-in
// marker needs only an env var that is set, or a stored credential that Pi reports by source.
import { readFileSync } from "node:fs";
import type { Group, Row } from "./pane.ts";

export type LoginMethod = "oauth" | "api_key" | "llama-swap" | "unsupported";

export interface BaseProvider {
  label: string;
  // Pi built-in provider id. Null for entries Pi cannot use.
  piProvider: string | null;
  method: LoginMethod;
  // Env var that holds a key for this entry. Null when none applies.
  env: string | null;
  note: string;
}

const METHODS: readonly LoginMethod[] = ["oauth", "api_key", "llama-swap", "unsupported"];

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function nullableString(value: unknown, field: string, where: string): string | null {
  if (value === null || value === undefined) return null;
  if (typeof value !== "string") throw new Error(`login-providers: ${where}.${field} must be a string or null`);
  return value.trim() === "" ? null : value.trim();
}

// Validates the file's shape. Throws on the first problem, so a bad edit fails loudly at startup.
export function parseBaseProviders(raw: unknown): BaseProvider[] {
  if (!isRecord(raw) || !Array.isArray(raw.providers)) throw new Error("login-providers: providers must be an array");
  return raw.providers.map((item, i): BaseProvider => {
    const where = `providers[${i}]`;
    if (!isRecord(item)) throw new Error(`login-providers: ${where} must be an object`);
    if (typeof item.label !== "string" || item.label.trim() === "") throw new Error(`login-providers: ${where}.label is required`);
    const method = item.method;
    if (typeof method !== "string" || !METHODS.some((m) => m === method)) {
      throw new Error(`login-providers: ${where}.method must be one of ${METHODS.join(", ")}`);
    }
    const piProvider = nullableString(item.piProvider, "piProvider", where);
    if (piProvider === null && method !== "unsupported" && method !== "llama-swap") {
      throw new Error(`login-providers: ${where}.piProvider is required for ${method}`);
    }
    const note = typeof item.note === "string" ? item.note : "";
    const resolved: LoginMethod = METHODS.find((m) => m === method) ?? "unsupported";
    return { label: item.label.trim(), piProvider, method: resolved, env: nullableString(item.env, "env", where), note };
  });
}

// Reads and validates the repo's data file.
export function loadBaseProviders(path: string): BaseProvider[] {
  return parseBaseProviders(JSON.parse(readFileSync(path, "utf8")));
}

export interface SignedInInput {
  env: Record<string, string | undefined>;
  // Pi's auth status for the entry's provider. source "stored" means auth.json holds a credential.
  status?: { configured: boolean; source?: string };
  // True when the llama-swap URL is saved in the spidair config.
  savedLlamaSwap: boolean;
}

// The marker only: an env var that is set, a stored credential, or the saved llama-swap URL. Never the value.
export function isSignedIn(entry: BaseProvider, input: SignedInInput): boolean {
  if (entry.method === "unsupported") return false;
  if (entry.method === "llama-swap") return input.savedLlamaSwap;
  if (entry.env !== null && (input.env[entry.env] ?? "") !== "") return true;
  return input.status?.configured === true && input.status.source === "stored";
}

const ACTION: Record<LoginMethod, string> = {
  oauth: "Sign in with your account",
  api_key: "Sign in with an API key",
  "llama-swap": "Set up llama-swap",
  unsupported: "Not available",
};

// Right-pane help for one entry, below its action row.
export function entryHelp(entry: BaseProvider): string[] {
  const lines: string[] = [];
  if (entry.method === "oauth") lines.push("Pi runs its browser sign-in and stores the token in auth.json.");
  if (entry.method === "api_key") {
    lines.push("Pi asks for the key and stores it in auth.json.");
    if (entry.env !== null) lines.push(`Or set ${entry.env} in your shell. The key stays out of files.`);
  }
  if (entry.method === "llama-swap") {
    lines.push("Custom setup, step by step:");
    lines.push("1. spidair probes the usual local ports (read-only) and reads a running llama-swap.");
    lines.push("2. You pick the URL it found, or type your own. Nothing is used before you pick.");
    lines.push("3. One connection test calls GET /v1/models.");
    lines.push("4. The URL and model names go to your spidair config, not to the repo.");
  }
  if (entry.note !== "") lines.push(entry.note);
  return lines;
}

export const ADD_PROVIDER_HELP: readonly string[] = [
  "Add a provider by editing the repo:",
  "config/login-providers.json: one entry with label, piProvider, method, env.",
  "piProvider is a Pi built-in id (docs/providers.md).",
  "",
  "Custom OpenAI-compatible endpoint:",
  "config/model-profiles.json: add a providers entry (baseUrl, api, apiKeyEnv)",
  "and profiles for its models. The launcher writes models.json into the",
  "spidair agent dir (SPIDAIR_AGENT_DIR, else ~/.config/spidair/agent).",
  "",
  "Never put a key in these files. Use an env var or /login.",
];

const ADD_LABEL = "+ Add another provider";

// One group per entry, in file order, then the add entry. Each entry has one action row; the help lines follow it.
export function baseLoginGroups(entries: readonly BaseProvider[], input: (entry: BaseProvider) => SignedInInput): Group<BaseProvider>[] {
  const groups: Group<BaseProvider>[] = entries.map((entry) => {
    const rows: Row<BaseProvider>[] =
      entry.method === "unsupported"
        ? []
        : [{ label: ACTION[entry.method], detail: "", mark: " ", search: entry.label.toLowerCase(), value: entry }];
    return {
      label: entry.label,
      mark: isSignedIn(entry, input(entry)) ? "●" : "○",
      rows,
      help: entryHelp(entry),
    };
  });
  groups.push({ label: ADD_LABEL, mark: " ", rows: [], help: ADD_PROVIDER_HELP });
  return groups;
}
