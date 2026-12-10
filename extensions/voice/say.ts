// The say tool: schema, the one prompt line, and the handler. The handler is pure: the speaker, the classifier and the
// requirement check come in as dependencies, so tests use fakes. index.ts wires it to Pi.
import { StringEnum } from "@earendil-works/pi-ai";
import { Type } from "typebox";
import type { Utterance } from "./speaker.ts";
import { LABELS, planSentence, type Label, type Table } from "./table.ts";
import { MAX_CHARS, validateSpeech } from "./validate.ts";

export const SAY_TOOL = "say";
export const SAY_DESCRIPTION =
  "Speak a short English summary aloud. Plain sentences only: no code, paths, links, lists or markup. Returns the word count queued.";
// One line in the rules section, only while voice is on. Under 120 tokens with the tool description.
export const SAY_GUIDELINE =
  "Use say to speak a short summary when the owner asks to hear the result or a long task ends. Never speak code, paths or long lists with say.";

export const SAY_PARAMS = Type.Object(
  {
    text: Type.String({ minLength: 1, maxLength: MAX_CHARS, description: "English sentences to speak, on one line" }),
    emotion: Type.Optional(StringEnum(LABELS, { description: "Tone for every sentence. Omit to let the classifier choose." })),
  },
  { additionalProperties: false },
);

export interface SayInput {
  text: string;
  emotion?: Label;
}

export interface Classified {
  label: Label;
  confidence: number;
}

export interface SayDeps {
  table: Table;
  soxAvailable: boolean;
  muted: boolean;
  // Reasons the voice cannot speak (Piper, the voice model, a player). Empty when ready.
  missing: () => string[];
  // The classifier's label for one sentence, or null when it is unavailable.
  classify: (sentence: string) => Classified | null;
  enqueue: (utterances: Utterance[]) => void;
}

export interface SayOutcome {
  text: string;
  isError: boolean;
  words: number;
  sentences: number;
  labels: Label[];
}

function plural(count: number, noun: string): string {
  return `${count} ${noun}${count === 1 ? "" : "s"}`;
}

export function handleSay(input: SayInput, deps: SayDeps): SayOutcome {
  const none = { words: 0, sentences: 0, labels: [] as Label[] };
  const gaps = deps.missing();
  if (gaps.length > 0) return { text: `Voice cannot speak: ${gaps.join("; ")}.`, isError: true, ...none };

  const verdict = validateSpeech(input.text);
  if (!verdict.ok) {
    const why = verdict.reasons.map((r) => r.message).join("; ");
    return {
      text: `Not spoken: ${why}. Rewrite as plain English sentences with no code, markup, paths, links or lists, then call say again.`,
      isError: true,
      ...none,
    };
  }

  const { sentences } = verdict;
  let classifierDown = false;
  const labels: Label[] = [];
  const utterances: Utterance[] = [];
  let effectsDropped = false;
  for (const sentence of sentences) {
    let label: Label = input.emotion ?? "neutral";
    if (input.emotion === undefined) {
      const found = deps.classify(sentence);
      if (found === null) classifierDown = true;
      else label = found.label;
    }
    const plan = planSentence(deps.table, label, deps.soxAvailable);
    effectsDropped ||= plan.effectsDropped;
    labels.push(plan.label);
    utterances.push({ text: sentence, label: plan.label, params: plan.params });
  }

  const words = input.text.split(/\s+/).filter((w) => w !== "").length;
  const notes: string[] = [];
  if (classifierDown) notes.push("classifier unavailable, so neutral was used");
  if (effectsDropped) notes.push("sox is missing, so tempo, pitch and gain were skipped");
  const extra = notes.length > 0 ? ` (${notes.join("; ")})` : "";
  const base = { words, sentences: sentences.length, labels };

  if (deps.muted) {
    return { text: `Voice is muted, nothing played: ${plural(words, "word")} in ${plural(sentences.length, "sentence")}.`, isError: false, ...base };
  }
  deps.enqueue(utterances);
  return {
    text: `Queued for speech: ${plural(words, "word")} in ${plural(sentences.length, "sentence")} (${labels.join(", ")})${extra}.`,
    isError: false,
    ...base,
  };
}
