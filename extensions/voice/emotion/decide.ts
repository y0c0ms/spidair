// The cutoff rule from docs/EMOTION-OWN.md section 8: the top label is applied only at confidence 0.7 or more,
// otherwise the sentence is spoken as neutral. Pure.

export const CUTOFF = 0.7;
export const NEUTRAL = "neutral";

export interface EmotionVerdict {
  top: string;
  confidence: number;
  applied: string;
  cutToNeutral: boolean;
}

export function decide(labels: readonly string[], probs: readonly number[], cutoff = CUTOFF): EmotionVerdict {
  if (labels.length !== probs.length || labels.length === 0) throw new Error("decide: labels and probabilities differ");
  let at = 0;
  for (let i = 1; i < probs.length; i++) if (probs[i] > probs[at]) at = i;
  const top = labels[at];
  const confidence = probs[at];
  const applied = confidence >= cutoff ? top : NEUTRAL;
  return { top, confidence, applied, cutToNeutral: applied !== top };
}
