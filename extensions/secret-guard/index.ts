// secret-guard: keeps credentials out of the transcript, the conversation and the model.
// Layers: (1) the registry of known values (registry.ts), (2) checks before a call (tool_call, detect.ts),
// (3) redaction after a call (tool_result) and on the wire (before_provider_request).
// Pi API (docs: node_modules/@earendil-works/pi-coding-agent/docs/extensions.md):
//   session_start, session_shutdown ("#### session_start", "#### session_shutdown"): load config, start the first
//     refresh in the background, drop every value on shutdown.
//   tool_call ("#### tool_call"): returns { block, reason } to stop the call before it runs. The handler awaits
//     the registry first. Mutating event.input is not used here.
//   ctx.ui.select(title, options, { signal }) and ctx.hasUI ("### Dialogs", "### ctx.hasUI"): the user decides in
//     the dialog. A headless run never gets a dialog and blocks.
//   tool_result ("#### tool_result"): returns partial patches (content, details, structuredContent). The model
//     gets the redacted result, and so does the session file, because the patch is what Pi stores.
//   before_provider_request ("#### before_provider_request"): returning a value replaces the payload for the
//     request that is sent. Scrubbing builds new objects, so the session keeps its own. ctx.abort() cancels the
//     request when scrubbing fails ("### ctx.isIdle() / ctx.abort()").
//   pi.events ("### pi.events") for spidair:secret-block, spidair:secret-mode and spidair:blocked / spidair:unblocked.
//   pi.registerCommand ("### pi.registerCommand(name, options)") for /secret-guard.
import { mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname } from "node:path";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { configPath, loadConfig } from "../_shared/config.ts";
import { registerSettingRows } from "../_shared/settings-page.ts";
import { SecretResolver } from "../../lib/secrets/chain.mjs";
import { loadPlan } from "../../lib/secrets/config.mjs";
import { installInvalidNameGuard } from "../_shared/fs-invalid-name.ts";
import { blockMessage, checkCall, describe, type CheckEnv, type Hit, type RuleId } from "./detect.ts";
import { conversationKey, SentMessages } from "./sent-messages.ts";
import {
  redactText,
  scrubDeep,
  SecretRegistry,
  sensitivePatterns,
  type SecretEntry,
  KnownScanner,
} from "./registry.ts";

export type Mode = "block" | "redact" | "off";

export interface GuardConfig {
  mode: Mode;
  files: string[];
  bareFiles: string[];
  extraNames: string[];
  allow: string[];
}

export const NAMESPACE = "secret-guard";
// The guard publishes its mode on spidair:secret-mode on session start and on every mode change.
export const SECRET_MODE_CHANNEL = "spidair:secret-mode";
const DEFAULTS: Record<string, unknown> = {
  mode: "block",
  files: ["~/.omp/agent/.env", "~/.npmrc", ".env", "~/.config/spidair/agent/auth.json"],
  bareFiles: [],
  extraNames: [],
  allow: [],
};

const CHOICE_DENY = "Deny";
const CHOICE_ONCE = "Allow once";
const CHOICE_SESSION = "Allow this rule for this session";
const CHOICE_ALWAYS = "Allow this secret name always (saves to allow)";

export interface GuardDeps {
  env?: Record<string, string | undefined>;
  home?: string;
  now?: () => number;
  readChain?: () => Promise<SecretEntry[]>;
  /** How long the block dialog waits for an answer before it denies. The operator asked for an unattended prompt to
   * count as "no": a dialog left open overnight must not hold a call open, and silence is not consent. */
  decisionTimeoutMs?: number;
}

/// A blocked call waits this long for the operator, then stays blocked.
export const DECISION_TIMEOUT_MS = 30_000;

interface State {
  cfg: GuardConfig;
  registry: SecretRegistry;
  home: string;
  sessionAllow: Set<string>;
  fired: Map<RuleId, number>;
  announced: Set<string>;
  // Messages already sent, in the form they were sent (cache D1).
  sent: SentMessages;
  // Values found in a message that was sent before the value was known. Warned once each.
  warned: Set<string>;
  // How long the block dialog waits before it denies (DECISION_TIMEOUT_MS unless a test says otherwise).
  decisionTimeoutMs: number;
}

// Unknown or malformed values fall back to the safe side: block mode, and no list entries that are not strings.
export function parseConfig(raw: Record<string, unknown>): GuardConfig {
  const strings = (v: unknown, fallback: string[]): string[] =>
    Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : fallback;
  const mode: Mode = raw.mode === "redact" || raw.mode === "off" ? raw.mode : "block";
  return {
    mode,
    files: strings(raw.files, DEFAULTS.files as string[]),
    bareFiles: strings(raw.bareFiles, []),
    extraNames: strings(raw.extraNames, []),
    allow: strings(raw.allow, []),
  };
}

export function isMode(v: string | undefined): v is Mode {
  return v === "block" || v === "redact" || v === "off";
}

// Sets one key in one namespace of a JSON config file. Other namespaces are kept. Written to a temp file, then renamed.
export function writeNamespace(file: string, ns: string, patch: Record<string, unknown>): void {
  let all: Record<string, unknown> = {};
  try {
    all = JSON.parse(readFileSync(file, "utf8")) as Record<string, unknown>;
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code !== "ENOENT") throw new Error(`cannot update config ${file}`);
  }
  const current = all[ns];
  all[ns] = { ...(current && typeof current === "object" ? (current as object) : {}), ...patch };
  mkdirSync(dirname(file), { recursive: true });
  const tmp = `${file}.${process.pid}.${Date.now()}.tmp`;
  writeFileSync(tmp, `${JSON.stringify(all, null, 2)}\n`);
  renameSync(tmp, file);
}

// The real chain, for the names in secrets.names. Failures are swallowed: the value is just not registered.
export async function readChainValues(): Promise<SecretEntry[]> {
  let resolver: SecretResolver;
  try {
    resolver = new SecretResolver(loadPlan(process.env));
  } catch {
    return [];
  }
  const out: SecretEntry[] = [];
  for (const name of resolver.names()) {
    try {
      const { value } = await resolver.resolve(name);
      if (typeof value === "string") out.push({ name, value });
    } catch {
      // Not registered. The chain error text is not needed here.
    }
  }
  return out;
}

function newState(cfg: GuardConfig, deps: GuardDeps): State {
  const home = deps.home ?? homedir();
  const registry = new SecretRegistry({
    env: deps.env ?? process.env,
    home,
    now: deps.now ?? Date.now,
    readChain: deps.readChain ?? readChainValues,
  });
  registry.configure(cfg);
  return {
    cfg,
    registry,
    decisionTimeoutMs: deps.decisionTimeoutMs ?? DECISION_TIMEOUT_MS,
    home,
    sessionAllow: new Set(),
    fired: new Map(),
    announced: new Set(),
    sent: new SentMessages(),
    warned: new Set(),
  };
}

function checkEnv(s: State, cwd: string): CheckEnv {
  const scanner = s.registry.scanner();
  return {
    cwd,
    home: s.home,
    sensitiveGlobs: sensitivePatterns(s.cfg, s.home, cwd),
    extraNames: new Set([...s.cfg.extraNames, ...s.registry.extraNames]),
    knownNames: s.registry.variableNames(),
    findKnown: (text) => scanner.find(text),
  };
}

// Text that leaves the guard (to the model, the dialog, or a notify) is redacted once more. This covers
// a value that was assembled from quoted pieces, which the raw-input check cannot see.
function guardText(s: State, text: string): string {
  return redactText(text, s.registry.scanner(), new Map());
}

function permitted(s: State, hit: Hit): boolean {
  return [hit.rule, hit.name].some((k) => k !== undefined && (s.sessionAllow.has(k) || s.cfg.allow.includes(k)));
}

function summaryOf(tool: string, input: unknown): string {
  const obj = (input && typeof input === "object" ? input : {}) as Record<string, unknown>;
  if (tool === "bash" && typeof obj.command === "string") return obj.command;
  if (typeof obj.path === "string") return `${tool} ${obj.path}`;
  return `${tool} ${JSON.stringify(input) ?? ""}`.slice(0, 200);
}

function notifyRedacted(ctx: ExtensionContext, where: string, hits: Map<string, number>): void {
  if (!ctx.hasUI) return;
  const total = [...hits.values()].reduce((a, b) => a + b, 0);
  const list = [...hits].map(([name, n]) => `${name} x${n}`).join(", ");
  ctx.ui.notify(`secret-guard: redacted ${total} secret value(s) from ${where} (${list}).`, "warning");
}

export function install(pi: ExtensionAPI, deps: GuardDeps = {}): void {
  let s = newState(parseConfig(DEFAULTS), deps);
  // The settings page row. Off is allowed but is a warning: secrets then reach the model unredacted.
  registerSettingRows("secret-guard", () => [
    {
      id: "secret.mode",
      group: "Secrets",
      label: "Secret guard",
      kind: "choice",
      choices: ["block", "redact", "off"],
      help: "block stops a risky call and asks you. redact hides secret values in results. off turns the guard off.",
      value: () => s.cfg.mode,
      set: (v) => {
        const mode = v === "redact" || v === "off" ? v : "block";
        s = { ...s, cfg: { ...s.cfg, mode } };
        pi.events.emit(SECRET_MODE_CHANNEL, { mode });
      },
      warn: (v) => (v === "off" ? "Off: secret values can reach the model and the transcript in this session." : undefined),
      save: { namespace: "secret-guard", key: "mode" },
    },
  ]);

  // The dialog, with a deadline: no answer in time is a "no". The dialog is dismissed (the select's signal aborts) so
  // a late click cannot land on a call that was already blocked, and the operator is told why.
  const selectWithDeadline = async (
    ctx: ExtensionContext,
    title: string,
    options: string[],
    timeoutMs: number,
  ): Promise<string | undefined> => {
    const stop = new AbortController();
    const onAbort = () => stop.abort();
    ctx.signal?.addEventListener("abort", onAbort, { once: true });
    let timer: ReturnType<typeof setTimeout> | undefined;
    const deadline = new Promise<"timeout">((resolve) => {
      timer = setTimeout(() => resolve("timeout"), timeoutMs);
    });
    try {
      const answer = await Promise.race([
        ctx.ui.select(title, options, { signal: stop.signal }),
        deadline,
      ]);
      if (answer !== "timeout") return answer;
      stop.abort();
      const waited = timeoutMs >= 1000 ? `${Math.round(timeoutMs / 1000)}s` : `${timeoutMs}ms`;
      ctx.ui.notify(
        `secret-guard: no answer in ${waited}, so the call stays blocked. The dialog closed; ` +
          "nothing was allowed by silence.",
        "warning",
      );
      return CHOICE_DENY;
    } finally {
      if (timer !== undefined) clearTimeout(timer);
      ctx.signal?.removeEventListener("abort", onAbort);
    }
  };

  const ask = async (ctx: ExtensionContext, hit: Hit, tool: string, input: unknown): Promise<string | undefined> => {
    const summary = guardText(s, summaryOf(tool, input)).slice(0, 400);
    const title = [
      `secret-guard: ${describe(hit)} (rule ${hit.rule}).`,
      `Call: ${summary}`,
      "If you allow, the result is still redacted unless secret-guard.mode is off.",
    ].join("\n");
    const options = [CHOICE_DENY, CHOICE_ONCE, CHOICE_SESSION];
    if (hit.name !== undefined) options.push(CHOICE_ALWAYS);
    pi.events.emit("spidair:blocked", { message: `secret-guard: rule ${hit.rule}` });
    try {
      return await selectWithDeadline(ctx, title, options, s.decisionTimeoutMs);
    } finally {
      pi.events.emit("spidair:unblocked", {});
    }
  };

  const saveAllow = (ctx: ExtensionContext, name: string): boolean => {
    try {
      const allow = [...new Set([...s.cfg.allow, name])];
      writeNamespace(configPath(), NAMESPACE, { allow });
      s.cfg = { ...s.cfg, allow };
      return true;
    } catch (err) {
      ctx.ui.notify(`secret-guard: ${(err as Error).message}. The call stays blocked.`, "error");
      return false;
    }
  };

  // The typed question tool of rpiv-ask-user-question, when that package is loaded (packages.questions in the config).
  const QUESTION_TOOL = "ask_user_question";
  let askTool: string | undefined;
  pi.on("session_start", (_event, ctx) => {
    s = newState(parseConfig(loadConfig(NAMESPACE, DEFAULTS)), deps);
    askTool = pi.getAllTools().some((tool) => tool.name === QUESTION_TOOL) ? QUESTION_TOOL : undefined;
    pi.events.emit(SECRET_MODE_CHANNEL, { mode: s.cfg.mode });
    void s.registry.ensureFresh(ctx.cwd).catch(() => undefined);
  });

  pi.on("session_shutdown", () => {
    s.registry.clear();
    s.sent.clear();
  });

  pi.on("tool_call", async (event, ctx) => {
    if (s.cfg.mode !== "block") return undefined;
    await s.registry.ensureFresh(ctx.cwd);
    const hit = checkCall(event.toolName, event.input, checkEnv(s, ctx.cwd));
    if (!hit) return undefined;
    s.fired.set(hit.rule, (s.fired.get(hit.rule) ?? 0) + 1);
    if (permitted(s, hit)) return undefined;
    pi.events.emit("spidair:secret-block", { rule: hit.rule });
    const reason = guardText(s, blockMessage(hit, configPath(), askTool));
    if (!ctx.hasUI) return { block: true, reason };
    const choice = await ask(ctx, hit, event.toolName, event.input);
    if (choice === CHOICE_ONCE) return undefined;
    if (choice === CHOICE_SESSION) {
      s.sessionAllow.add(hit.rule);
      return undefined;
    }
    if (choice === CHOICE_ALWAYS && hit.name !== undefined && saveAllow(ctx, hit.name)) return undefined;
    return { block: true, reason };
  });

  pi.on("tool_result", (event, ctx) => {
    if (s.cfg.mode === "off") return undefined;
    const scanner: KnownScanner = s.registry.scanner();
    const hits = new Map<string, number>();
    const scrub = (text: string) => redactText(text, scanner, hits);
    const content = event.content.map((part) => {
      const p = part as { type?: unknown; text?: unknown };
      return p.type === "text" && typeof p.text === "string" ? { ...part, text: scrub(p.text) } : part;
    });
    const details = scrubDeep(event.details, scrub);
    const structured = event.structuredContent === undefined ? undefined : scrubDeep(event.structuredContent, scrub);
    if (hits.size === 0) return undefined;
    notifyRedacted(ctx, `the ${event.toolName} result`, hits);
    return { content, details, ...(structured === undefined ? {} : { structuredContent: structured }) };
  });

  pi.on("before_provider_request", async (event, ctx) => {
    if (s.cfg.mode === "off") return undefined;
    try {
      await s.registry.ensureFresh(ctx.cwd);
      const scanner = s.registry.scanner();
      const hits = new Map<string, number>();
      const { payload, exposed } = s.sent.scrubRequest(event.payload, (text) => redactText(text, scanner, hits), scanner);
      const fresh = new Map([...hits].filter(([name]) => !s.announced.has(name)));
      if (fresh.size > 0) {
        for (const name of fresh.keys()) s.announced.add(name);
        notifyRedacted(ctx, "the outgoing request", fresh);
      }
      const unwarned = exposed.filter((name) => !s.warned.has(name));
      if (unwarned.length > 0) {
        for (const name of unwarned) s.warned.add(name);
        if (ctx.hasUI) {
          ctx.ui.notify(
            `secret-guard: ${unwarned.join(", ")} was already sent to the provider earlier in this session, before it was known here. ` +
              "That message is not rewritten, so the prompt cache holds. New content is redacted.",
            "warning",
          );
        }
      }
      // A request with a conversation is always returned: its earlier messages may hold a redacted form that differs from the raw one.
      if (hits.size === 0 && conversationKey(event.payload) === undefined) return undefined;
      return payload;
    } catch {
      ctx.abort();
      if (ctx.hasUI) ctx.ui.notify("secret-guard: could not scrub the outgoing request, so it was cancelled.", "error");
      return undefined;
    }
  });

  const status = (file: string): string => {
    const names = s.registry.names();
    const fired = [...s.fired].map(([rule, n]) => `${rule} x${n}`);
    return [
      `secret-guard: mode ${s.cfg.mode}`,
      `config: ${file}`,
      `registered secrets: ${names.length}${names.length > 0 ? ` (${names.join(", ")})` : ""}`,
      `rules fired this session: ${fired.length > 0 ? fired.join(", ") : "none"}`,
    ].join("\n");
  };

  pi.registerCommand("secret-guard", {
    description: "Secret guard status and mode",
    handler: async (args, ctx) => {
      const [sub, value] = args.trim().split(/\s+/);
      await s.registry.ensureFresh(ctx.cwd);
      if (sub === "" || sub === undefined) {
        ctx.ui.notify(status(configPath()), "info");
        return;
      }
      if (sub === "mode" && isMode(value)) {
        try {
          writeNamespace(configPath(), NAMESPACE, { mode: value });
          s.cfg = { ...s.cfg, mode: value };
          pi.events.emit(SECRET_MODE_CHANNEL, { mode: value });
          ctx.ui.notify(`secret-guard: mode set to ${value} in ${configPath()}`, "info");
        } catch (err) {
          ctx.ui.notify(`secret-guard: ${(err as Error).message}`, "error");
        }
        return;
      }
      ctx.ui.notify("usage: /secret-guard, or /secret-guard mode <block|redact|off>", "warning");
    },
  });
}

export default function secretGuard(pi: ExtensionAPI): void {
  // cc-safety-net runs in the same process; stop invalid file names in heredocs from making it fail closed.
  installInvalidNameGuard();
  install(pi);
}

export { CHOICE_ALWAYS, CHOICE_DENY, CHOICE_ONCE, CHOICE_SESSION };
