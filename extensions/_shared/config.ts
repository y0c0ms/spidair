// Shared config loader. Each extension reads its own namespace from two JSON files.
// Repo defaults: $SPIDAIR_CONFIG, else ~/.config/spidair/config.json. The launcher points SPIDAIR_CONFIG at the bundled
// repo config, so it holds defaults only. User settings: $SPIDAIR_USER_SETTINGS, else ~/.config/spidair/user-settings.json,
// outside the checkout. They win over the defaults. Missing file or key means the defaults are used.
import { readFileSync } from "node:fs";
import { writeFileAtomic } from "../../lib/atomic.mjs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";

export function configPath(): string {
  return process.env.SPIDAIR_CONFIG ?? join(homedir(), ".config", "spidair", "config.json");
}

/** The user's own settings file, outside the checkout. Preferences are saved here, never in the repo config. */
export function userConfigPath(): string {
  if (process.env.SPIDAIR_USER_SETTINGS) return process.env.SPIDAIR_USER_SETTINGS;
  // Under node --test (NODE_TEST_CONTEXT is set in every test process) the operator's own settings must never leak
  // into a test: no user file unless the test names one.
  if (process.env.NODE_TEST_CONTEXT) return join(tmpdir(), "spidair-tests-no-user-settings.json");
  return join(homedir(), ".config", "spidair", "user-settings.json");
}

// The namespace object in one file, or {} when the file is missing, not valid JSON, or the namespace is not an object.
function namespaceIn(path: string, namespace: string): Record<string, unknown> {
  let all: unknown;
  try {
    all = JSON.parse(readFileSync(path, "utf8"));
  } catch {
    return {};
  }
  const mine = typeof all === "object" && all !== null ? (all as Record<string, unknown>)[namespace] : undefined;
  return typeof mine === "object" && mine !== null && !Array.isArray(mine) ? (mine as Record<string, unknown>) : {};
}

// The one place the layers meet: defaults, then the repo config, then the user settings (user wins per key).
export function loadConfig<T extends Record<string, unknown>>(namespace: string, defaults: T): T {
  return { ...defaults, ...namespaceIn(configPath(), namespace), ...namespaceIn(userConfigPath(), namespace) } as T;
}

// Sets one key in one namespace and keeps everything else. A broken file throws and is never overwritten.
// The write is atomic: a temp file, then a rename.
export function saveConfigValue(namespace: string, key: string, value: unknown, path = configPath()): void {
  let all: Record<string, unknown> = {};
  try {
    const parsed: unknown = JSON.parse(readFileSync(path, "utf8"));
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) throw new Error("config is not an object");
    all = Object.fromEntries(Object.entries(parsed));
  } catch (err) {
    if (!isMissing(path)) throw err;
  }
  const current = all[namespace];
  const mine = typeof current === "object" && current !== null && !Array.isArray(current) ? Object.fromEntries(Object.entries(current)) : {};
  mine[key] = value;
  all[namespace] = mine;
  writeFileAtomic(path, `${JSON.stringify(all, null, 2)}\n`);
}

function isMissing(path: string): boolean {
  try {
    readFileSync(path, "utf8");
    return false;
  } catch {
    return true;
  }
}
