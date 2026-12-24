// Feature extraction for the distilled emotion classifier. Port of voice/emotion-train/scripts (sklearn 1.9):
//   word:  TfidfVectorizer(analyzer="word", ngram_range=(1, 2), token_pattern=r"(?u)\b\w+\b|[?!.,]", min_df=2)
//   char:  TfidfVectorizer(analyzer="char_wb", ngram_range=(2, 5), min_df=2)
//   hand:  feats.hand_features (10 columns)
// Both TF-IDF parts use sublinear tf, smooth idf and l2 norm, as the Python model does. Python's \b and \w are
// Unicode aware, so this file uses lookarounds and \p{...} classes instead of JavaScript's ASCII \b and \w.
// Pure: no I/O. The weights come from weights.json (see model.ts).

const WORD = "[\\p{L}\\p{N}_]";
const WORD_CHAR = /[\p{L}\p{N}_]/u;

// Same alternatives as feats.py. Each one starts and ends with a word character, so the lookarounds match \b.
const APOLOGY = new RegExp(
  `(?<!${WORD})(?:sorry|apolog${WORD}*|my mistake|my fault|i was wrong|i misread|oops|i broke|i deleted the wrong|` +
    `desculp${WORD}*|lament${WORD}*|foi mal|enganei|enganou|erro meu|a culpa é minha|culpa minha)(?!${WORD})`,
  "iu",
);
const NEGATION = new RegExp(
  `(?<!${WORD})(?:not|no|never|don't|can't|won't|didn't|isn't|nothing|none|não|nunca|nem|sem|nenhum)(?!${WORD})`,
  "iu",
);
const THANKS = new RegExp(`(?<!${WORD})(?:thank${WORD}*|thx|grat${WORD}*|obrigad${WORD}*|agrade${WORD}*)(?!${WORD})`, "iu");
const GREETING = new RegExp(
  `(?<!${WORD})(?:good morning|good afternoon|good evening|hello|hi|hey|bom dia|boa tarde|boa noite|olá)(?!${WORD})`,
  "iu",
);
const DIGIT = /\p{Nd}/u;

export const HAND_COLUMNS = 10;

export interface VectorPart {
  // Term to column index inside this part.
  index: Map<string, number>;
  // Smooth idf per column: ln((n + 1) / (df + 1)) + 1.
  idf: Float64Array;
}

// Python's \w in a token pattern: letters, digits and underscore. Each code point is classified separately.
export function wordTokens(lower: string): string[] {
  const out: string[] = [];
  let run = "";
  for (const ch of lower) {
    if (WORD_CHAR.test(ch)) {
      run += ch;
      continue;
    }
    if (run !== "") {
      out.push(run);
      run = "";
    }
    if (ch === "?" || ch === "!" || ch === "." || ch === ",") out.push(ch);
  }
  if (run !== "") out.push(run);
  return out;
}

// Unigrams, then bigrams joined by one space, as sklearn's _word_ngrams builds them.
export function wordNgrams(tokens: readonly string[]): string[] {
  const out: string[] = [...tokens];
  for (let i = 0; i + 1 < tokens.length; i++) out.push(`${tokens[i]} ${tokens[i + 1]}`);
  return out;
}

// sklearn _char_wb_ngrams for ngram_range (2, 5). Words are padded with one space on each side. Lengths count code points.
export function charWbNgrams(lower: string, minN = 2, maxN = 5): string[] {
  const out: string[] = [];
  for (const word of lower.split(/\s+/)) {
    if (word === "") continue;
    const cps = Array.from(` ${word} `);
    const len = cps.length;
    for (let n = minN; n <= maxN; n++) {
      let offset = 0;
      out.push(cps.slice(offset, offset + n).join(""));
      while (offset + n < len) {
        offset += 1;
        out.push(cps.slice(offset, offset + n).join(""));
      }
      if (offset === 0) break;
    }
  }
  return out;
}

// Counts of known terms, then sublinear tf times idf, then l2 normalised. Returns [column, value] pairs.
export function tfidfEntries(grams: readonly string[], part: VectorPart): Array<[number, number]> {
  const counts = new Map<string, number>();
  for (const gram of grams) counts.set(gram, (counts.get(gram) ?? 0) + 1);
  const entries: Array<[number, number]> = [];
  let sumSquares = 0;
  for (const [term, count] of counts) {
    const column = part.index.get(term);
    if (column === undefined) continue;
    const value = (1 + Math.log(count)) * part.idf[column];
    entries.push([column, value]);
    sumSquares += value * value;
  }
  if (sumSquares > 0) {
    const norm = Math.sqrt(sumSquares);
    for (const entry of entries) entry[1] /= norm;
  }
  return entries;
}

// feats.hand_features for one text. Columns: question, exclamation, question count, exclamation count, apology,
// negation, thanks, greeting, digit, words / 25.
export function handFeatures(text: string): number[] {
  const words = text.split(/\s+/).filter((w) => w !== "").length;
  return [
    text.includes("?") ? 1 : 0,
    text.includes("!") ? 1 : 0,
    text.split("?").length - 1,
    text.split("!").length - 1,
    APOLOGY.test(text) ? 1 : 0,
    NEGATION.test(text) ? 1 : 0,
    THANKS.test(text) ? 1 : 0,
    GREETING.test(text) ? 1 : 0,
    Array.from(text).some((ch) => DIGIT.test(ch)) ? 1 : 0,
    words / 25,
  ];
}
