// effort-ladder: the state machine and the payload rewrite. No Pi imports, so the tests load this file directly.
//
// The model starts at reasoning_effort "low". After the first failed verification it moves to "medium" once, for the
// rest of the session. Effort changes the prompt near its start, so a second change would bust the cache again.

export type Level = "low" | "medium";

export const FIELD = "reasoning_effort";
export const START: Level = "low";
export const AFTER_FAILURE: Level = "medium";
// The ladder needs auto-verify, which only the headless profile turns on by default.
export const HEADLESS = "headless";
// The saved value (effortLadder.enabled) is read from config; absent means "follow the default". headlessDefault
// turns the ladder on for a headless run that has no profile set (no UI, e.g. print mode without SPIDAIR_PROFILE).
export const CONFIG_DEFAULTS: { enabled?: boolean; headlessDefault: boolean } = { headlessDefault: false };

export interface LadderState {
  level: Level;
  switched: boolean;
}

export function newState(): LadderState {
  return { level: START, switched: false };
}

// Headless means the headless profile, or a run with no UI. The same test auto-verify uses for its default.
export function isHeadless(profile: string | undefined, hasUI: boolean): boolean {
  return profile === HEADLESS || !hasUI;
}

export interface DefaultOptions {
  // effortLadder.headlessDefault: when true, a headless run is on by default. Off keeps the profile-only default.
  headlessDefault?: boolean;
  hasUI?: boolean;
}

// Precedence: env SPIDAIR_EFFORT_LADDER ("0" or "1") > saved setting effortLadder.enabled > default.
// The default is on in the headless profile, and also in any headless run when headlessDefault is on.
// Any other env value is ignored.
export function resolveEnabled(saved: boolean | undefined, profile: string | undefined, env: string | undefined, opts: DefaultOptions = {}): boolean {
  if (env === "0") return false;
  if (env === "1") return true;
  if (saved !== undefined) return saved;
  if (profile === HEADLESS) return true;
  return opts.headlessDefault === true && isHeadless(profile, opts.hasUI !== false);
}

// Only a boolean ok counts. Anything else is not a verification result, so it is ignored.
export function isVerifyPayload(data: unknown): data is { ok: boolean; exitCode?: number; command?: string } {
  return typeof data === "object" && data !== null && "ok" in data && typeof data.ok === "boolean";
}

// One switch at most: a failure after the switch changes nothing.
export function onVerify(state: LadderState, ok: boolean): { state: LadderState; switched: boolean } {
  if (ok || state.switched) return { state, switched: false };
  return { state: { level: AFTER_FAILURE, switched: true }, switched: true };
}

// Rewrites only a payload that already carries reasoning_effort, the field Pi sets. Any other payload is left alone.
// Returns undefined when nothing changes, so the caller keeps the original payload.
export function applyToPayload(payload: unknown, level: Level): Record<string, unknown> | undefined {
  if (typeof payload !== "object" || payload === null || Array.isArray(payload)) return undefined;
  if (!(FIELD in payload) || typeof payload[FIELD] !== "string" || payload[FIELD] === level) return undefined;
  return { ...payload, [FIELD]: level };
}

export interface SwitchInfo {
  from: Level;
  to: Level;
}

// The controller owns the state and the enabled flag. Index wires it to Pi.
export function createLadder(onSwitch: (info: SwitchInfo) => void) {
  let enabled = false;
  let state = newState();
  return {
    setEnabled(on: boolean): void {
      enabled = on;
    },
    isEnabled(): boolean {
      return enabled;
    },
    level(): Level {
      return state.level;
    },
    reset(): void {
      state = newState();
    },
    // Returns true when this call made the switch.
    verify(ok: boolean): boolean {
      if (!enabled) return false;
      const next = onVerify(state, ok);
      state = next.state;
      if (next.switched) onSwitch({ from: START, to: AFTER_FAILURE });
      return next.switched;
    },
    // Returns the rewritten payload, or undefined to keep the original.
    payload(payload: unknown): Record<string, unknown> | undefined {
      if (!enabled) return undefined;
      return applyToPayload(payload, state.level);
    },
  };
}
