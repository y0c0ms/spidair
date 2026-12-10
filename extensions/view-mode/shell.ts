// A small shell highlighter for the bash call header. Not a parser: it tokenizes one line into words, quoted
// strings, variables, operators and numbers, and marks the first word of each command (after ; && || | and line
// start) as the command name. Tones are Pi theme syntax tokens, so colours follow the theme.
export type ShellTone = "syntaxFunction" | "syntaxKeyword" | "syntaxString" | "syntaxVariable" | "syntaxOperator" | "syntaxNumber" | "toolOutput";

export interface ShellToken {
  text: string;
  tone: ShellTone;
}

const OPERATORS = ["&&", "||", "2>&1", "2>", ">>", "<<", ";", "|", ">", "<", "&"];

export function highlightShell(line: string): ShellToken[] {
  const out: ShellToken[] = [];
  let i = 0;
  let commandNext = true;
  const push = (text: string, tone: ShellTone) => {
    const last = out[out.length - 1];
    if (last && last.tone === tone) last.text += text;
    else out.push({ text, tone });
  };
  while (i < line.length) {
    const ch = line[i];
    if (ch === " " || ch === "\t") {
      push(ch, "toolOutput");
      i++;
      continue;
    }
    const op = OPERATORS.find((o) => line.startsWith(o, i));
    if (op) {
      push(op, "syntaxOperator");
      i += op.length;
      if (op !== ">" && op !== ">>" && op !== "2>" && op !== "<" && op !== "2>&1") commandNext = true;
      continue;
    }
    if (ch === "'" || ch === '"') {
      let j = i + 1;
      while (j < line.length && line[j] !== ch) j += line[j] === "\\" && ch === '"' ? 2 : 1;
      push(line.slice(i, Math.min(j + 1, line.length)), "syntaxString");
      i = j + 1;
      commandNext = false;
      continue;
    }
    // A word runs to the next space, quote or operator.
    let j = i;
    while (j < line.length && !" \t'\"".includes(line[j]) && !OPERATORS.some((o) => line.startsWith(o, j))) j++;
    const word = line.slice(i, j);
    i = j;
    const assign = /^([A-Za-z_][A-Za-z0-9_]*)=(.*)$/.exec(word);
    if (commandNext && assign) {
      push(assign[1], "syntaxVariable");
      push("=", "syntaxOperator");
      if (assign[2]) push(assign[2], "syntaxString");
      continue;
    }
    if (commandNext) {
      push(word, "syntaxFunction");
      commandNext = false;
    } else if (/^--?[A-Za-z]/.test(word)) push(word, "syntaxKeyword");
    else if (/^\$/.test(word)) {
      const v = /^\$(\{[^}]*\}|[A-Za-z_][A-Za-z0-9_]*|[0-9@?#$!*-])/.exec(word);
      const head = v ? v[0] : word;
      push(head, "syntaxVariable");
      if (word.length > head.length) push(word.slice(head.length), "toolOutput");
    } else if (/^\d+(\.\d+)?$/.test(word)) push(word, "syntaxNumber");
    else push(word, "toolOutput");
  }
  return out;
}
