// voice: the phase 1 voice (docs/VOICE.md). Off by default. When on, the model gets the say tool and one line in its
// rules, and short English summaries are spoken with Piper. Off costs nothing: no tool, no prompt line, no process.
// Pi APIs (node_modules/@earendil-works/pi-coding-agent/docs/extensions.md):
//   registerTool. Tools cannot be unregistered, so a withdrawn tool is registered again with exposure "hidden".
//   before_agent_start, systemPromptOptions.promptGuidelines (the rules section, one line).
//   input. event.source "interactive" or "rpc" is the owner typing, so speech stops. "extension" is not stopped.
//   agent_settled. event.aborted is true when the owner pressed Escape (app.interrupt), so speech stops.
//   session_start, session_shutdown, ctx.sessionManager.getEntries() and pi.appendEntry for per-session state.
//   registerSettingRows for the settings rows, and registerCommand for /voice.
import { existsSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { getAgentDir } from "@earendil-works/pi-coding-agent";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { loadConfig } from "../_shared/config.ts";
import { registerSettingRows } from "../_shared/settings-page.ts";
import { WavCache } from "./cache.ts";
import { DEFAULTS, expandHome, normalizeConfig, type VoiceConfig } from "./config.ts";
import { decide } from "./emotion/decide.ts";
import { loadEmotionModel, type EmotionModel } from "./emotion/model.ts";
import { detectPlayer, findOnPath, type DetectedPlayer } from "./player.ts";
import { handleSay, SAY_DESCRIPTION, SAY_GUIDELINE, SAY_PARAMS, SAY_TOOL, type Classified, type SayDeps } from "./say.ts";
import { voiceRows } from "./settings.ts";
import { cpuPrefix, Speaker, spawnPlayer, spawnRunner } from "./speaker.ts";
import { LABELS, loadTable, type Label, type Table } from "./table.ts";

export const STATE_ENTRY = "voice-state";
const TABLE_PATH = fileURLToPath(new URL("../../voice/studio/emotion-table.json", import.meta.url));
const WEIGHTS_PATH = fileURLToPath(new URL("./emotion/weights.json", import.meta.url));
const MB = 1024 * 1024;

interface VoiceState {
  enabled: boolean;
  muted: boolean;
}

function textResult(text: string, isError: boolean, details: Record<string, unknown> = {}) {
  return { content: [{ type: "text" as const, text }], details, isError };
}

export default function voice(pi: ExtensionAPI): void {
  let config: VoiceConfig = { ...DEFAULTS };
  let enabled = false;
  let muted = false;
  let sayRegistered = false;
  let speaker: Speaker | null = null;
  let model: EmotionModel | null | undefined;
  let modelError = "";
  let lastError = "";

  const pathEnv = (): string => process.env.PATH ?? "";
  const piperPath = (): string => expandHome(config.piper);
  const voiceModelPath = (): string => join(expandHome(config.voicesDir), `${config.voice}.onnx`);

  // Reasons the voice cannot speak. Empty when Piper, the voice model and a player are all there.
  function missing(): string[] {
    const out: string[] = [];
    if (!existsSync(piperPath())) out.push(`Piper not found at ${piperPath()}`);
    if (!existsSync(voiceModelPath())) out.push(`voice model not found at ${voiceModelPath()}`);
    if (!existsSync(`${voiceModelPath()}.json`)) out.push(`voice config not found at ${voiceModelPath()}.json`);
    if (detectPlayer(pathEnv()) === null) out.push("no audio player (install paplay, pw-play, aplay or ffplay)");
    return out;
  }

  // The classifier loads once. If it fails, speech uses neutral and the status says why.
  function classifier(): EmotionModel | null {
    if (model !== undefined) return model;
    try {
      const loaded = loadEmotionModel(WEIGHTS_PATH);
      const same = loaded.labels.length === LABELS.length && LABELS.every((label) => loaded.labels.includes(label));
      if (!same) throw new Error(`labels ${loaded.labels.join(", ")} differ from ${LABELS.join(", ")}`);
      model = loaded;
    } catch (err) {
      modelError = (err as Error).message;
      model = null;
    }
    return model;
  }

  function classify(sentence: string): Classified | null {
    const loaded = classifier();
    if (loaded === null) return null;
    const verdict = decide(loaded.labels, loaded.probs(sentence));
    const label = LABELS.find((candidate) => candidate === verdict.applied);
    return label === undefined ? null : { label, confidence: verdict.confidence };
  }

  function getSpeaker(player: DetectedPlayer): Speaker {
    if (speaker !== null) return speaker;
    const root = process.env.SPIDAIR_CODING_AGENT_DIR ?? getAgentDir();
    speaker = new Speaker({
      piper: [...cpuPrefix(config.cpus, (name) => findOnPath(name, pathEnv()) !== null), piperPath()],
      model: voiceModelPath(),
      cache: new WavCache(join(root, "voice", "cache"), {
        maxBytes: config.cacheMaxMb * MB,
        maxFiles: config.cacheMaxFiles,
      }),
      tmpDir: join(root, "voice", "tmp"),
      sox: findOnPath("sox", pathEnv()),
      run: spawnRunner,
      play: spawnPlayer(player.argv),
      env: { OMP_NUM_THREADS: "4" },
      log: (message) => {
        lastError = message;
      },
    });
    return speaker;
  }

  function loadedTable(): Table | string {
    try {
      return loadTable(TABLE_PATH);
    } catch (err) {
      return `the emotion table is invalid: ${(err as Error).message}`;
    }
  }

  function sayTool(params: { text: string; emotion?: string }) {
    if (!enabled) return textResult("Voice is off. Nothing was spoken.", true);
    const table = loadedTable();
    if (typeof table === "string") return textResult(table, true);
    const player = detectPlayer(pathEnv());
    const deps: SayDeps = {
      table,
      soxAvailable: findOnPath("sox", pathEnv()) !== null,
      muted,
      missing,
      classify,
      enqueue: (utterances) => {
        if (player !== null) getSpeaker(player).enqueue(utterances);
      },
    };
    const emotion = LABELS.find((candidate) => candidate === params.emotion);
    const outcome = handleSay({ text: params.text, emotion }, deps);
    return textResult(outcome.text, outcome.isError, { words: outcome.words, sentences: outcome.sentences, labels: outcome.labels });
  }

  // The tool exists only once voice has been on in this session. Withdrawn tools are registered again, hidden.
  function applySay(): void {
    if (!enabled && !sayRegistered) return;
    sayRegistered = true;
    pi.registerTool({
      name: SAY_TOOL,
      label: "Say",
      description: SAY_DESCRIPTION,
      parameters: SAY_PARAMS,
      ...(enabled ? {} : { exposure: "hidden" as const }),
      execute: async (_id, params) => sayTool(params),
    });
  }

  function persist(): void {
    const state: VoiceState = { enabled, muted };
    pi.appendEntry(STATE_ENTRY, state);
  }

  function stopSpeech(): void {
    speaker?.stop();
  }

  // Returns false and leaves voice off when something is missing. The report says what.
  function setEnabled(on: boolean, report: (text: string) => void): boolean {
    if (on) {
      const gaps = missing();
      if (gaps.length > 0) {
        report(`Voice stays off: ${gaps.join("; ")}.`);
        return false;
      }
    }
    enabled = on;
    if (!on) stopSpeech();
    persist();
    applySay();
    return true;
  }

  function restore(ctx: ExtensionContext): void {
    stopSpeech();
    speaker = null;
    config = normalizeConfig(loadConfig("voice", DEFAULTS));
    enabled = config.enabled;
    muted = config.mute;
    for (const entry of ctx.sessionManager.getEntries()) {
      if (entry.type === "custom" && entry.customType === STATE_ENTRY) {
        const data = entry.data as Partial<VoiceState> | undefined;
        enabled = data?.enabled === true;
        muted = data?.muted === true;
      }
    }
    if (enabled && missing().length > 0) enabled = false;
    applySay();
  }

  function statusText(): string {
    const gaps = missing();
    const loaded = classifier();
    const lines = [
      `Voice is ${enabled ? "on" : "off"}${muted ? ", muted" : ""}.`,
      gaps.length === 0 ? "Ready: Piper, the voice model and a player were found." : `Not ready: ${gaps.join("; ")}.`,
      loaded === null ? `Emotion classifier unavailable (${modelError}), so sentences are neutral.` : `Emotion classifier: ${loaded.source}.`,
    ];
    if (lastError !== "") lines.push(`Last error: ${lastError}`);
    return lines.join("\n");
  }

  registerSettingRows("voice", () =>
    voiceRows({
      isOn: () => enabled,
      setOn: (on) => {
        setEnabled(on, () => undefined);
      },
      isMuted: () => muted,
      setMuted: (value) => {
        muted = value;
        persist();
      },
      missing,
    }),
  );

  pi.registerCommand("voice", {
    description: "Spoken summaries: /voice on, /voice off, /voice stop, /voice status",
    handler: async (args, ctx) => {
      const word = args.trim().toLowerCase();
      const notify = (text: string) => ctx.ui.notify(text, "info");
      if (word === "on") {
        if (setEnabled(true, (text) => ctx.ui.notify(text, "warning"))) notify("Voice is on. The model may speak short summaries with say.");
        return;
      }
      if (word === "off") {
        setEnabled(false, () => undefined);
        notify("Voice is off.");
        return;
      }
      if (word === "stop") {
        stopSpeech();
        notify("Speech stopped.");
        return;
      }
      if (word === "" || word === "status") {
        notify(statusText());
        return;
      }
      ctx.ui.notify("Usage: /voice on | off | stop | status", "warning");
    },
  });

  pi.on("session_start", (_event, ctx) => {
    restore(ctx);
  });

  pi.on("session_shutdown", () => {
    stopSpeech();
    speaker = null;
  });

  // Anything the owner types, or submits over RPC, ends the speech in progress. Prompts an extension sends do not.
  pi.on("input", (event) => {
    if (event.source !== "extension") stopSpeech();
    return undefined;
  });

  // Escape ends the run. Its speech stops with it.
  pi.on("agent_settled", (event) => {
    if (event.aborted) stopSpeech();
  });

  pi.on("before_agent_start", (event) => {
    if (!enabled) return;
    const options = event.systemPromptOptions;
    const current = options.promptGuidelines ?? [];
    if (!current.includes(SAY_GUIDELINE)) options.promptGuidelines = [...current, SAY_GUIDELINE];
  });
}
