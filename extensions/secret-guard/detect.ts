// secret-guard detection rules. Pure functions: no Pi imports and no reads of secret values, so tests load this file directly.
//
// Shell model: quotes are masked, the command line is split into pipelines and stages, and each stage is checked.
// A stage's output is "visible" when it reaches the tool output (the transcript). It is not visible when it is
// redirected to a file or /dev/null, or when it is piped into a stage that does not print (curl, wc, sha256sum...).
// Substitutions $(...) and `...` are checked as commands of their own. They are visible only when the stage that
// holds them prints.
import { basename, isAbsolute, resolve } from "node:path";

export const MIN_VALUE_LENGTH = 8;
export const SECRET_NAME_RE = /(KEY|TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL|AUTH)/i;
const ENV_NAME_RE = /^[A-Za-z_][A-Za-z0-9_]*$/;
const ASSIGN_RE = /^[A-Za-z_][A-Za-z0-9_]*=/;
const MAX_DEPTH = 6;

export type RuleId =
  | "known-secret-value"
  | "token-pattern"
  | "print-secret-variable"
  | "dump-environment"
  | "print-secret-file"
  | "read-secret-file"
  | "trace-with-secret"
  | "source-secret-file"
  | "load-secret-file";

export interface Hit {
  rule: RuleId;
  // Secret name or pattern name. Never a value.
  name?: string;
  // A path as the agent wrote it. Never a value.
  file?: string;
}

export interface Rule {
  id: RuleId;
  reason: string;
  // 1 to 3 short safe ways to do the same job. Commands in backticks are tested against this guard.
  // Placeholders: NAME (the secret name, else NAME) and FILE (the file that matched).
  alternatives: string[];
}

// The rule table. Reason sentences say what was blocked. Placeholders: {name}, {file}.
export const RULES: Rule[] = [
  {
    id: "known-secret-value",
    reason: 'the call text contains the value of the secret "{name}"',
    alternatives: [
      'Use the variable, not its value: `curl -s -H "Authorization: Bearer $NAME" URL | jq ...`',
      'Check that it is set without printing it: `test -n "$NAME" && echo set`',
    ],
  },
  {
    id: "token-pattern",
    reason: "the call text contains something shaped like a credential ({name})",
    alternatives: [
      "Ask the user to export the key in their shell, then use `$NAME` in the command.",
      'Check that it is set without printing it: `test -n "$NAME" && echo set`',
    ],
  },
  {
    id: "print-secret-variable",
    reason: 'the command prints the value of the secret variable "{name}"',
    alternatives: [
      "Print only its length: `printenv NAME | wc -c`",
      'Check that it is set without printing it: `test -n "$NAME" && echo set`',
      'Use it inside a request, not in the output: `curl -s -H "Authorization: Bearer $NAME" URL | jq ...`',
    ],
  },
  {
    id: "dump-environment",
    reason: "the command dumps every environment variable, and secret values are among them",
    alternatives: [
      "List variable names only: `env | cut -s -d= -f1`",
      'Check one variable without printing it: `test -n "$NAME" && echo set`',
    ],
  },
  {
    id: "print-secret-file",
    reason: "the command prints a file that holds secrets ({file})",
    alternatives: [
      "List key names only: `cut -s -d= -f1 FILE`",
      'Read the non-secret lines: `grep -v -i -E "key|token|secret|password" FILE`',
      'Check one key without printing it: `test -n "$(grep -m1 \'^NAME=\' FILE)" && echo set`',
    ],
  },
  {
    id: "read-secret-file",
    reason: "the read or grep tool would return the contents of a file that holds secrets ({file})",
    alternatives: [
      "List key names only, from bash: `cut -s -d= -f1 FILE`",
      'Check one key without printing it: `test -n "$(grep -m1 \'^NAME=\' FILE)" && echo set`',
    ],
  },
  {
    id: "trace-with-secret",
    reason: "a verbose or trace flag would echo headers or commands that hold a secret",
    alternatives: [
      'Print only the HTTP status: `curl -s -o /dev/null -w "%{http_code}" -H "Authorization: Bearer $NAME" URL`',
      "Drop -v, -i, --trace and set -x. They echo the headers and the expanded key.",
    ],
  },
  {
    id: "source-secret-file",
    reason: "the command sources a file that holds secrets ({file}), so its values are loaded at runtime",
    alternatives: [
      "Read one variable inside a script, never printed: `NAME=$(grep -m1 '^NAME=' FILE | cut -d= -f2-)`",
      'Pass it straight to the request: `curl -H "Authorization: Bearer $(spidair-secret get NAME)" URL`',
    ],
  },
  {
    id: "load-secret-file",
    reason: "the command loads a file that holds secrets ({file}) into the shell or a process",
    alternatives: [
      "Read one variable inside a command substitution, never printed: `NAME=$(grep -m1 '^NAME=' FILE | cut -d= -f2-)`",
      'Pass it straight to the request: `curl -H "Authorization: Bearer $(spidair-secret get NAME)" URL`',
    ],
  },
];

const RULE_BY_ID = new Map<RuleId, Rule>(RULES.map((r) => [r.id, r]));

// Credential shapes we do not have a value for. One combined regex, one named group per pattern.
// A pattern that names a value in `(?<v>...)` hides that value only, for a keyed shape like `CF_API_TOKEN=<token>`.
export const TOKEN_PATTERNS: { name: string; source: string }[] = [
  { name: "sk-key-pattern", source: "\\bsk-(?:ant-|proj-)?[A-Za-z0-9_-]{20,}" },
  { name: "github-token-pattern", source: "\\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{22,})" },
  { name: "npm-token-pattern", source: "\\bnpm_[A-Za-z0-9]{36,}" },
  { name: "aws-access-key-pattern", source: "\\b(?:AKIA|ASIA)[0-9A-Z]{16}\\b" },
  { name: "slack-token-pattern", source: "\\bxox[bpoa]-[A-Za-z0-9-]{10,}" },
  { name: "jwt-pattern", source: "\\beyJ[A-Za-z0-9_-]{8,}\\.[A-Za-z0-9_-]{8,}\\.[A-Za-z0-9_-]{8,}" },
  {
    name: "pem-private-key-pattern",
    source: "-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\\s\\S]*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)",
  },
  { name: "bearer-token-pattern", source: "\\b[Bb]earer\\s+[A-Za-z0-9._~+/=-]{20,}" },
  { name: "cloudflare-token-pattern", source: "\\bcf(?:at|ut)_[A-Za-z0-9_-]{20,}" },
  {
    name: "cloudflare-token-pattern",
    source:
      "\\b(?:[Cc][Ll][Oo][Uu][Dd][Ff][Ll][Aa][Rr][Ee]|[Cc][Ff])_[A-Za-z0-9_]*[ \\t]*=[ \\t]*(?<v>[A-Za-z0-9_-]{40})",
  },
];
const TOKEN_SOURCE = TOKEN_PATTERNS.map((p, i) => `(?<t${i}>${p.source.replace(/\(\?<v>/g, `(?<t${i}v>`)})`).join("|");
// Two instances: one scans (exec, keeps lastIndex) and one replaces, so neither disturbs the other.
const TOKEN_SCAN = new RegExp(TOKEN_SOURCE, "g");
const TOKEN_GLOBAL = new RegExp(TOKEN_SOURCE, "g");

// A shell reference or an obvious placeholder stands for a value; it is not one. `Bearer $(secret get X)` and
// `Authorization: token $TOKEN` carry no credential, and redacting them would rewrite a command that runs.
export function isPlaceholderValue(value: string): boolean {
  if (/^[`$<%]/.test(value) || /^\[redacted/i.test(value)) return true;
  return /^(?:x{3,}|\*{3,}|\.{3,})$/i.test(value);
}

function patternIndex(groups: Record<string, string | undefined> | undefined): number | undefined {
  if (!groups) return undefined;
  for (let i = 0; i < TOKEN_PATTERNS.length; i++) {
    if (groups[`t${i}`] !== undefined) return i;
  }
  return undefined;
}

// True for a match whose named value group holds a placeholder instead of a credential.
function placeholderHit(groups: Record<string, string | undefined>, i: number): boolean {
  const value = groups[`t${i}v`];
  return value !== undefined && isPlaceholderValue(value);
}

export function findPatternName(text: string): string | undefined {
  TOKEN_SCAN.lastIndex = 0;
  for (let m = TOKEN_SCAN.exec(text); m !== null; m = TOKEN_SCAN.exec(text)) {
    const i = patternIndex(m.groups);
    if (i === undefined) return undefined;
    if (!placeholderHit(m.groups ?? {}, i)) return TOKEN_PATTERNS[i].name;
  }
  return undefined;
}

// Replaces every token-pattern match with [REDACTED:<pattern name>]. onHit gets the name only. A pattern's value group
// closes the match, so only the value is replaced and the words around it stay as written.
export function redactPatterns(text: string, onHit: (name: string) => void): string {
  return text.replace(TOKEN_GLOBAL, (...args: unknown[]) => {
    const whole = args[0] as string;
    const groups = args[args.length - 1] as Record<string, string | undefined>;
    const i = patternIndex(groups);
    if (i === undefined || placeholderHit(groups, i)) return whole;
    const name = TOKEN_PATTERNS[i].name;
    onHit(name);
    const value = groups[`t${i}v`];
    return value === undefined ? `[REDACTED:${name}]` : `${whole.slice(0, whole.length - value.length)}[REDACTED:${name}]`;
  });
}

// ---------- paths ----------

// Glob to regexp for one path: * and ? stay inside one directory level. Brackets are not supported.
export function globToRegExp(glob: string): RegExp {
  let out = "";
  for (const ch of glob) {
    if (ch === "*") out += "[^/]*";
    else if (ch === "?") out += "[^/]";
    else out += ch.replace(/[.+^${}()|[\]\\]/g, "\\$&");
  }
  return new RegExp(`^${out}$`);
}

const SENSITIVE_BASENAMES = [
  ".env",
  ".env.*",
  "*.env",
  ".npmrc",
  ".netrc",
  ".git-credentials",
  "credentials",
  "credentials.json",
  "*.pem",
  "*.p12",
  "id_rsa*",
  "id_ed25519*",
  "id_ecdsa*",
].map((glob) => new RegExp(globToRegExp(glob).source, "i"));
const SENSITIVE_PATHS = [/^\/proc\/(?:self|\d+|\*)\/environ$/];
// Template files hold placeholders. A read or a print of one is allowed. Loading one is not (see isSensitivePath).
const TEMPLATE_BASENAME_RE = /^\.env\.(?:example|sample|template)$/i;

export interface PathEnv {
  cwd: string;
  home: string;
  // Configured files and bareFiles as absolute glob regexps.
  sensitiveGlobs: RegExp[];
}

function sensitiveOne(raw: string, env: PathEnv, reading: boolean): boolean {
  if (!raw || raw.length > 4096) return false;
  const text = raw.replace(/\$\{HOME\}|\$HOME/g, env.home);
  const p = text === "~" || /^~[\\/]/.test(text) ? env.home + text.slice(1) : text;
  const abs = isAbsolute(p) ? resolve(p) : resolve(env.cwd, p);
  // Windows paths have a drive letter and backslashes. Match on forward slashes, with and without the drive.
  const slashed = abs.replace(/\\/g, "/");
  const bare = slashed.replace(/^[A-Za-z]:/, "");
  if (SENSITIVE_PATHS.some((r) => r.test(bare))) return true;
  const name = basename(abs);
  if (SENSITIVE_BASENAMES.some((r) => r.test(name)) && !(reading && TEMPLATE_BASENAME_RE.test(name))) return true;
  return env.sensitiveGlobs.some((r) => r.test(slashed) || r.test(bare));
}

// True for a path that holds secrets: a .env, .npmrc, key file, /proc/<pid>/environ, or a configured file.
// A word like --file=.env counts through its value. reading: the path is read or printed, not loaded. Then a template
// file (.env.example, .env.sample, .env.template) is not secret. A configured glob still applies.
export function isSensitivePath(raw: string, env: PathEnv, reading = false): boolean {
  if (sensitiveOne(raw, env, reading)) return true;
  const eq = raw.indexOf("=");
  return eq > 0 && eq < raw.length - 1 && sensitiveOne(raw.slice(eq + 1), env, reading);
}

// ---------- shell model ----------

export const PRINTERS = new Set([
  "echo", "printf", "print", "cat", "tee", "head", "tail", "grep", "egrep", "fgrep", "sed", "awk", "gawk", "nawk",
  "cut", "tr", "sort", "uniq", "rev", "fold", "column", "less", "more", "bat", "xxd", "od", "hexdump", "base64",
  "strings", "jq", "nl", "paste", "tac", "xargs", "printenv", "rg", "ag", "ack",
]);
// Commands that run their arguments or stdin as code or as more arguments.
const LOADERS = new Set(["export", "eval", "xargs"]);
// Commands whose arguments are the text they print, never files they read: `echo .env` prints a word.
const TEXT_PRINTERS = new Set(["echo", "printf", "print"]);
// Options whose value is a message, not a path (`git commit -m "..."`).
const TEXT_OPTIONS = new Set(["-m", "--message", "--body"]);
const WRAPPERS = new Set(["sudo", "nohup", "time", "exec", "command", "builtin", "nice", "ionice", "timeout", "stdbuf"]);
const CURL_TRACE = new Set(["--verbose", "--include", "--trace", "--trace-ascii", "--trace-time"]);
const WGET_TRACE = new Set(["--debug", "--server-response"]);

interface Span {
  start: number;
  end: number;
}

interface Stage {
  masked: string;
  // Dequoted words, redirections removed.
  words: string[];
  // Targets of < redirections.
  inputs: string[];
  // stdout goes to a file or /dev/null.
  hidden: boolean;
  head: string | undefined;
  args: string[];
  // Bodies of $(...) and `...` in this stage, as text.
  bodies: string[];
  // The stage as written, quotes included. Inline interpreter code is read from here.
  raw: string;
}

interface Parsed {
  masked: string;
  pipelines: Stage[][];
}

// Masks the content of '...' and escaped characters with "_". Also computes which characters are unquoted,
// outside $(...) and outside backticks: only those can separate words, stages or pipelines.
function scan(src: string): { masked: string; top: boolean[] } {
  const n = src.length;
  const masked = src.split("");
  const top: boolean[] = new Array<boolean>(n).fill(false);
  let quote = "";
  let depth = 0;
  let backtick = false;
  for (let i = 0; i < n; i++) {
    const c = src[i];
    if (quote === "'") {
      if (c === "'") quote = "";
      else masked[i] = "_";
      continue;
    }
    if (c === "\\" && i + 1 < n) {
      masked[i] = "_";
      masked[i + 1] = "_";
      i++;
      continue;
    }
    if (quote === '"') {
      if (c === '"') quote = "";
      continue;
    }
    if (c === "'") {
      quote = "'";
      continue;
    }
    if (c === '"') {
      quote = '"';
      continue;
    }
    if (c === "`") {
      backtick = !backtick;
      continue;
    }
    if (c === "(") {
      depth++;
      continue;
    }
    if (c === ")") {
      if (depth > 0) depth--;
      continue;
    }
    top[i] = depth === 0 && !backtick;
  }
  return { masked: masked.join(""), top };
}

// Top-level substitution bodies: $(...) and `...`. Nested ones are found when the body is parsed.
function findSubs(masked: string): Span[] {
  const out: Span[] = [];
  let i = 0;
  while (i < masked.length) {
    if (masked[i] === "$" && masked[i + 1] === "(") {
      let depth = 1;
      let j = i + 2;
      for (; j < masked.length && depth > 0; j++) {
        if (masked[j] === "(") depth++;
        else if (masked[j] === ")") depth--;
      }
      out.push({ start: i + 2, end: depth === 0 ? j - 1 : masked.length });
      i = j;
      continue;
    }
    if (masked[i] === "`") {
      let j = masked.indexOf("`", i + 1);
      if (j < 0) j = masked.length;
      out.push({ start: i + 1, end: j });
      i = j + 1;
      continue;
    }
    i++;
  }
  return out;
}

// Splits at top-level ; newline & && || | and background &. Each pipeline is a list of stage spans.
function splitPipelines(src: string, top: boolean[]): Span[][] {
  const out: Span[][] = [];
  let pipe: Span[] = [];
  let start = 0;
  const cut = (end: number) => {
    if (src.slice(start, end).trim() !== "") pipe.push({ start, end });
  };
  const endPipeline = (end: number) => {
    cut(end);
    if (pipe.length > 0) out.push(pipe);
    pipe = [];
  };
  for (let i = 0; i < src.length; i++) {
    if (!top[i]) continue;
    const c = src[i];
    if (c === ";" || c === "\n") {
      endPipeline(i);
      start = i + 1;
    } else if (c === "&") {
      if (src[i + 1] === "&") {
        endPipeline(i);
        i++;
        start = i + 1;
      } else if (src[i - 1] === ">" || src[i - 1] === "<" || src[i + 1] === ">") {
        // &> and >& are redirections, not separators.
      } else {
        endPipeline(i);
        start = i + 1;
      }
    } else if (c === "|") {
      if (src[i + 1] === "|") {
        endPipeline(i);
        i++;
        start = i + 1;
      } else {
        cut(i);
        if (src[i + 1] === "&") i++;
        start = i + 1;
      }
    }
  }
  endPipeline(src.length);
  return out;
}

const ENV_SPLIT_RE = /^-[A-Za-z]*S/;
// Skips assignments and wrappers (sudo, nohup, time...) to find the command word. env with a command is unwrapped.
// env with no command, or with -S, stays as head "env" so the dump and loader rules see it.
function headOf(words: string[]): { head: string | undefined; args: string[] } {
  let i = 0;
  while (i < words.length && ASSIGN_RE.test(words[i])) i++;
  while (i < words.length) {
    const w = words[i];
    if (w === "env") {
      const rest = words.slice(i + 1);
      if (rest.some((x) => ENV_SPLIT_RE.test(x) || x === "--split-string")) return { head: "env", args: rest };
      i++;
      while (i < words.length && (words[i].startsWith("-") || ASSIGN_RE.test(words[i]))) i++;
      if (i >= words.length) return { head: "env", args: rest };
      continue;
    }
    if (!WRAPPERS.has(w)) break;
    i++;
    while (i < words.length && words[i].startsWith("-")) i++;
    if (w === "timeout" && i < words.length) i++;
    while (i < words.length && ASSIGN_RE.test(words[i])) i++;
  }
  if (i >= words.length) return { head: undefined, args: [] };
  return { head: words[i], args: words.slice(i + 1) };
}

// Windows names of commands that print a file or the environment. A model reaches them through bash (cmd /c, powershell -c),
// through the powershell tool, or directly. They are read as their POSIX counterparts, so the same rules apply.
const WINDOWS_NAMES: Record<string, string> = {
  type: "cat",
  "get-content": "cat",
  gc: "cat",
  more: "less",
  "select-string": "grep",
  sls: "grep",
  findstr: "grep",
  "write-output": "echo",
  "write-host": "echo",
};
const ENV_LISTINGS: Record<string, true> = { "get-childitem": true, gci: true, dir: true, ls: true };

// The POSIX reading of a command word. A listing of the env: drive is the environment dump.
function posixHead(head: string | undefined, args: string[]): { head: string | undefined; args: string[] } {
  if (head === undefined) return { head, args };
  const name = head.toLowerCase().replace(/\.exe$/, "");
  if (Object.hasOwn(ENV_LISTINGS, name) && args.some((a) => /^env:$/i.test(a))) return { head: "printenv", args: [] };
  return { head: Object.hasOwn(WINDOWS_NAMES, name) ? WINDOWS_NAMES[name] : head, args };
}

const SHELL_HOSTS: Record<string, true> = { powershell: true, pwsh: true, cmd: true };
const SHELL_COMMAND_FLAGS: Record<string, true> = { "-c": true, "-command": true, "/c": true, "/k": true, "-k": true };
const SHELL_ENCODED_FLAGS: Record<string, true> = { "-e": true, "-ec": true, "-enc": true, "-encodedcommand": true };

// The command text an interpreter runs: cmd /c, powershell -Command, or pwsh -EncodedCommand (UTF-16LE base64). Undefined otherwise.
function interpreterBody(st: Stage): string | undefined {
  const name = st.head?.toLowerCase().replace(/\.exe$/, "");
  if (name === undefined || !Object.hasOwn(SHELL_HOSTS, name)) return undefined;
  const at = st.args.findIndex((a) => Object.hasOwn(SHELL_COMMAND_FLAGS, a.toLowerCase()) || Object.hasOwn(SHELL_ENCODED_FLAGS, a.toLowerCase()));
  if (at < 0) return undefined;
  const rest = st.args.slice(at + 1).join(" ");
  return Object.hasOwn(SHELL_ENCODED_FLAGS, st.args[at].toLowerCase()) ? Buffer.from(rest, "base64").toString("utf16le") : rest;
}

function parseStage(src: string, masked: string, top: boolean[], sp: Span, subs: Span[]): Stage {
  const pieces: string[] = [];
  let cur = "";
  let has = false;
  const flush = () => {
    if (has) pieces.push(cur);
    cur = "";
    has = false;
  };
  for (let i = sp.start; i < sp.end; i++) {
    const c = src[i];
    if (top[i] && /\s/.test(c)) {
      flush();
      continue;
    }
    if (c === "\\" && i + 1 < sp.end) {
      cur += src[i + 1];
      has = true;
      i++;
      continue;
    }
    if (c === '"' || c === "'") {
      has = true;
      continue;
    }
    cur += c;
    has = true;
  }
  flush();

  const words: string[] = [];
  const inputs: string[] = [];
  let hidden = false;
  for (let k = 0; k < pieces.length; k++) {
    const w = pieces[k];
    const out = /^(\d*|&)(>>?)(&?)(.*)$/.exec(w);
    if (out) {
      let target = out[4];
      if (target === "") target = pieces[++k] ?? "";
      const dup = out[3] === "&";
      if (dup && /^\d+$/.test(target)) continue;
      if (out[1] === "" || out[1] === "1" || out[1] === "&") hidden = true;
      continue;
    }
    const inp = /^(\d*)(<<<?-?|<)(.*)$/.exec(w);
    if (inp) {
      let target = inp[3];
      if (target === "") target = pieces[++k] ?? "";
      if (inp[2] === "<") inputs.push(target);
      continue;
    }
    words.push(w);
  }
  const found = headOf(words);
  const { head, args } = posixHead(found.head, found.args);
  const bodies = subs
    .filter((s) => s.start >= sp.start && s.end <= sp.end)
    .map((s) => src.slice(s.start, s.end));
  const raw = src.slice(sp.start, sp.end);
  return { masked: masked.slice(sp.start, sp.end), words, inputs, hidden, head, args, bodies, raw };
}

function parseAll(src: string): Parsed {
  const text = stripHeredocs(src);
  const { masked, top } = scan(text);
  const subs = findSubs(masked);
  const pipelines = splitPipelines(text, top).map((spans) => spans.map((sp) => parseStage(text, masked, top, sp, subs)));
  return { masked, pipelines };
}

// Heredoc delimiters started on one line: `<<EOF`, `<<-EOF` (tab stripped) and `<<'EOF'` (quoted, no expansion).
// `<<<` is a here-string and `<<` inside a quoted word is text, not a delimiter.
function heredocMarkers(line: string): { delim: string; tabs: boolean }[] {
  const out: { delim: string; tabs: boolean }[] = [];
  let rest = line;
  for (let at = rest.indexOf("<<"); at >= 0; at = rest.indexOf("<<")) {
    rest = rest.slice(at + 2);
    if (rest.startsWith("<")) {
      rest = rest.replace(/^</, "");
      continue;
    }
    const tabs = rest.startsWith("-");
    const after = (tabs ? rest.slice(1) : rest).replace(/^[ \t]+/, "");
    const delim = (/^[^\s;|&<>()]*/.exec(after)?.[0] ?? "").replace(/['"\\]/g, "");
    if (delim !== "") out.push({ delim, tabs });
  }
  return out;
}

// The command text without its heredoc bodies. A body is text a command receives, never a command of its own, so
// `agent-bridge reply 44 <<'EOF' ... credentials ... EOF` is one call with no second, hidden command in it.
export function stripHeredocs(src: string): string {
  const lines = src.split("\n");
  const out: string[] = [];
  for (let i = 0; i < lines.length; i++) {
    out.push(lines[i]);
    for (const { delim, tabs } of heredocMarkers(lines[i])) {
      for (i++; i < lines.length; i++) {
        const line = tabs ? lines[i].replace(/^\t+/, "") : lines[i];
        if (line.trimEnd() === delim) break;
      }
    }
  }
  return out.join("\n");
}

// Words of a command and of everything inside its substitutions, dequoted.
function wordsDeep(src: string, depth: number): string[] {
  if (depth > MAX_DEPTH) return [];
  const out: string[] = [];
  for (const stages of parseAll(src).pipelines) {
    for (const st of stages) {
      out.push(...st.words);
      for (const body of st.bodies) out.push(...wordsDeep(body, depth + 1));
    }
  }
  return out;
}

function allWords(st: Stage): string[] {
  const out = [...st.words];
  for (const body of st.bodies) out.push(...wordsDeep(body, 1));
  return out;
}

function isPrinter(head: string | undefined): boolean {
  return head !== undefined && PRINTERS.has(head);
}

// The stage's output reaches the tool output: not hidden, and the last stage (or a chain of printers) ends in the tool output.
function visibleAfter(stages: Stage[], i: number, tail: boolean): boolean {
  if (stages[i].hidden) return false;
  if (i === stages.length - 1) return tail;
  return isPrinter(stages[i + 1].head) && visibleAfter(stages, i + 1, tail);
}

function isSecretName(name: string, env: CheckEnv): boolean {
  return SECRET_NAME_RE.test(name) || env.extraNames.has(name) || env.knownNames.has(name);
}

function secretVarNames(masked: string, env: CheckEnv): string[] {
  const out: string[] = [];
  // $NAME, ${NAME}, PowerShell $env:NAME and cmd %NAME%.
  for (const m of masked.matchAll(/\$env:([A-Za-z_][A-Za-z0-9_]*)|%([A-Za-z_][A-Za-z0-9_]*)%|\$\{?([A-Za-z_][A-Za-z0-9_]*)/gi)) {
    const name = m[1] ?? m[2] ?? m[3];
    if (isSecretName(name, env)) out.push(name);
  }
  return out;
}

function isSplitFlag(x: string): boolean {
  return ENV_SPLIT_RE.test(x) || x === "--split-string";
}

// Dumps: env with no command, printenv with no names, set with no args, export/declare with -p or -x and no name — or
// the code an interpreter one-liner runs printing the whole environment (`print(os.environ)`, `console.log(process.env)`).
function isDump(st: Stage): boolean {
  const a = st.args;
  if (st.head !== undefined && INLINE_RUNNERS.has(st.head)) return a.some(printsEnvironment);
  switch (st.head) {
    case "printenv":
      return a.every((x) => x.startsWith("-"));
    case "env":
      return a.every((x) => x.startsWith("-") || ASSIGN_RE.test(x));
    case "set":
      return a.length === 0;
    case "export":
    case "declare":
    case "typeset":
    case "local":
      return a.length === 0 || (a.every((x) => x.startsWith("-")) && a.some((x) => x === "-p" || x === "-x"));
    default:
      return false;
  }
}

// Calls that only carry the value through to the printer, and members that still hand over every variable.
const ENV_WRAPPERS = ["dict(", "list(", "sorted(", "str(", "json.dumps(", "JSON.stringify(", "pprint.pformat("];
const ENV_WHOLE = ["items()", "keys()", "values()", "entries()", "copy()", "to_dict()"];
const ENV_PRINTERS = ["print(", "console.log(", "console.dir(", "console.table("];
const ENV_NAMES = ["os.environ", "process.env"];

// Interpreter code that prints the whole environment rather than one value of it: `print(os.environ)`,
// `print(dict(os.environ))`, `console.log(process.env)`, `console.log({...process.env})`. `os.environ['HOME']`,
// `process.env.HOME`, `len(os.environ)` and a dict the code builds itself (`print({'env': 1})`) print something else.
function printsEnvironment(code: string): boolean {
  const argument = (at: number): string => {
    let rest = code.slice(at).trimStart();
    for (;;) {
      const wrapper = ENV_WRAPPERS.find((w) => rest.startsWith(w));
      if (wrapper !== undefined) {
        rest = rest.slice(wrapper.length).trimStart();
      } else if (rest.startsWith("{")) {
        rest = rest.slice(1).trimStart();
        rest = (rest.startsWith("**") ? rest.slice(2) : rest.startsWith("...") ? rest.slice(3) : rest).trimStart();
      } else {
        return rest;
      }
    }
  };
  return ENV_PRINTERS.some((printer) => {
    let at = code.indexOf(printer);
    while (at >= 0) {
      const printed = argument(at + printer.length);
      for (const env of ENV_NAMES) {
        if (!printed.startsWith(env)) continue;
        let tail = printed.slice(env.length);
        for (const whole of ENV_WHOLE) if (tail.startsWith(whole)) tail = tail.slice(whole.length);
        tail = tail.trimStart();
        if (tail.startsWith(")") || tail.startsWith("}") || tail.startsWith(",")) return true;
      }
      at = code.indexOf(printer, at + 1);
    }
    return false;
  });
}

const SEARCHERS = new Set(["grep", "egrep", "fgrep", "rg", "ag", "ack"]);

function grepPattern(args: string[]): string | undefined {
  for (let k = 0; k < args.length; k++) {
    const a = args[k];
    if (a === "-e" || a === "--regexp") return args[k + 1];
    if (a.startsWith("-")) continue;
    return a;
  }
  return undefined;
}

function grepInverted(args: string[]): boolean {
  return args.some((a) => a === "--invert-match" || /^-[A-Za-z]*v/.test(a));
}

// cut -s -d= -f1: key names only.
function isNameCut(st: Stage): boolean {
  if (st.head !== "cut") return false;
  const a = st.args;
  const s = a.some((x) => /^-[A-Za-z]*s[A-Za-z]*$/.test(x));
  const d = a.includes("-d=") || (a.includes("-d") && a[a.indexOf("-d") + 1] === "=");
  const f = a.includes("-f1") || (a.includes("-f") && a[a.indexOf("-f") + 1] === "1");
  return s && d && f;
}

// grep -v with a secret-name pattern: the secret-named lines are removed.
function isInvertSecretGrep(st: Stage): boolean {
  if (st.head !== "grep" || !grepInverted(st.args)) return false;
  const p = grepPattern(st.args);
  return p !== undefined && SECRET_NAME_RE.test(p);
}

// Filters that cannot pass a secret-named line. Used for file prints and for dumps.
function isSafeFileFilter(st: Stage): boolean {
  return isNameCut(st) || isInvertSecretGrep(st);
}

// Dumps may also go through a grep whose pattern is not secret-named (env | grep PATH).
function isSafeDumpFilter(st: Stage): boolean {
  if (isSafeFileFilter(st)) return true;
  if (st.head !== "grep" || grepInverted(st.args)) return false;
  const p = grepPattern(st.args);
  return p !== undefined && !SECRET_NAME_RE.test(p);
}

function isTrace(st: Stage): boolean {
  const a = st.args;
  switch (st.head) {
    case "curl":
      return a.some((x) => CURL_TRACE.has(x) || /^-[A-Za-z]*[vi][A-Za-z]*$/.test(x));
    case "wget":
      return a.some((x) => WGET_TRACE.has(x) || /^-[A-Za-z]*[dS][A-Za-z]*$/.test(x));
    case "set":
    case "bash":
    case "sh":
    case "zsh":
      return a.some((x) => /^-[A-Za-z]*x/.test(x) || x === "xtrace");
    default:
      return false;
  }
}

// Interpreters that run inline code (python -c, node -e, ruby -e, perl -e, deno eval).
const INLINE_RUNNERS = new Set(["python", "python2", "python3", "py", "node", "nodejs", "ruby", "perl", "deno"]);
// perl and ruby read their file arguments when given -n or -p (or read ARGV, <> in the code).
const ARGV_READERS = new Set(["perl", "ruby"]);
// Words that mean the code reads a file. Without one, a literal is only mentioned, not read.
const READ_CODE_RE = /read|open|\bcat\b|get-content|ARGV|ARGF|<>/i;

function isInlineCode(head: string, args: string[]): boolean {
  switch (head) {
    case "python":
    case "python2":
    case "python3":
    case "py":
      return args.some((a) => /^-[A-Za-z]*c/.test(a));
    case "node":
    case "nodejs":
      return args.some((a) => a === "-e" || a === "-p" || a === "--eval" || a === "--print");
    case "ruby":
    case "perl":
      return args.some((a) => /^-[A-Za-z]*[eEnp]/.test(a));
    case "deno":
      return args[0] === "eval";
    default:
      return false;
  }
}

// Every quoted string in the text, and the quoted strings inside those (a double-quoted script with '.env' in it).
function quotedLiterals(text: string, depth = 0): string[] {
  const out: string[] = [];
  if (depth > 3) return out;
  for (const m of text.matchAll(/(['"`])(.*?)\1/g)) {
    out.push(m[2], ...quotedLiterals(m[2], depth + 1));
  }
  return out;
}

// An interpreter that reads a secret file: its inline code reads a literal path to one (python -c "open('.env').read()"),
// or perl and ruby read a secret file given as an argument (perl -ne 'print' .env).
function interpreterHit(st: Stage, env: CheckEnv): Hit | null {
  const h = st.head;
  if (h === undefined || !INLINE_RUNNERS.has(h)) return null;
  if (ARGV_READERS.has(h) && (st.args.some((a) => /^-[A-Za-z]*[np]/.test(a)) || /<>|ARGV|ARGF/.test(st.raw))) {
    const file = st.args.find((a) => isSensitivePath(a, env, true));
    if (file !== undefined) return { rule: "load-secret-file", file };
  }
  if (!isInlineCode(h, st.args) || !READ_CODE_RE.test(st.raw)) return null;
  const file = quotedLiterals(st.raw).find((lit) => isSensitivePath(lit, env, true));
  return file !== undefined ? { rule: "load-secret-file", file } : null;
}

function checkStage(
  stages: Stage[],
  i: number,
  tail: boolean,
  env: CheckEnv,
  anySecretVar: boolean,
  vars: Map<string, string>,
): Hit | null {
  const st = stages[i];
  const h = st.head;
  if (h === undefined) return null;
  const next = stages[i + 1];
  const vis = visibleAfter(stages, i, tail);
  // A search tool's pattern is not a file it reads: `grep "\.env" file.ts` prints file.ts, not .env.
  const pattern = SEARCHERS.has(h) ? grepPattern(st.args) : undefined;
  const fileArgs = fileArgsOf(st, pattern).map((a) => expandVars(a, vars));
  if (h === "source" || h === ".") {
    const file = fileArgs.find((a) => isSensitivePath(a, env));
    if (file !== undefined) return { rule: "source-secret-file", file };
  }
  if (LOADERS.has(h) || (h === "env" && st.args.some(isSplitFlag))) {
    const file = allWords(st)
      .map((a) => expandVars(a, vars))
      .find((a) => isSensitivePath(a, env));
    if (file !== undefined) return { rule: "load-secret-file", file };
  }
  if (isDump(st) && vis && !(next && isSafeDumpFilter(next))) return { rule: "dump-environment" };
  if (h === "printenv" && vis) {
    const name = st.args.find((a) => !a.startsWith("-") && isSecretName(a, env));
    if (name !== undefined) return { rule: "print-secret-variable", name };
  }
  if (PRINTERS.has(h) && vis) {
    const name = secretVarNames(st.masked, env)[0];
    if (name !== undefined) return { rule: "print-secret-variable", name };
    const file = fileArgs.find((a) => isSensitivePath(a, env, true));
    if (file !== undefined && !isSafeFileFilter(st) && !(next && isSafeFileFilter(next))) {
      return { rule: "print-secret-file", file };
    }
  }
  if (anySecretVar && isTrace(st)) return { rule: "trace-with-secret" };
  return interpreterHit(st, env);
}

// The words of a stage that can name a file it reads: the arguments that are not a searcher's pattern nor the value of
// a message option, and the targets of < redirections. A printer of text (echo, printf) has no file arguments at all.
function fileArgsOf(st: Stage, pattern: string | undefined): string[] {
  const out = [...st.inputs];
  if (TEXT_PRINTERS.has(st.head ?? "")) return out;
  // Only the first word equal to the pattern is the search expression; later ones are files.
  let skipped = pattern === undefined;
  for (let k = 0; k < st.args.length; k++) {
    const a = st.args[k];
    if (TEXT_OPTIONS.has(a)) {
      k++;
      continue;
    }
    if (!skipped && a === pattern) {
      skipped = true;
      continue;
    }
    out.push(a);
  }
  return out;
}

// `F=~/x/cloudflare.env; cat $F`: the value of a simple assignment on the same command line stands in for its name, so
// the path checks see the file the command really reads.
function assignmentsOf(pipelines: Stage[][]): Map<string, string> {
  const vars = new Map<string, string>();
  for (const stages of pipelines) {
    for (const st of stages) {
      for (const w of st.words) {
        const eq = w.indexOf("=");
        if (eq > 0 && ENV_NAME_RE.test(w.slice(0, eq)) && w.length - eq <= 4096) {
          vars.set(w.slice(0, eq), w.slice(eq + 1));
        }
      }
    }
  }
  return vars;
}

// `$NAME` and `${NAME}` replaced by a simple assignment's value. An unknown name and a substitution stay as written.
export function expandVars(word: string, vars: Map<string, string>): string {
  if (vars.size === 0 || !word.includes("$")) return word;
  return word.replace(/\$(?:\{([A-Za-z_][A-Za-z0-9_]*)\}|([A-Za-z_][A-Za-z0-9_]*))/g, (whole, braced, bare) => {
    const value = vars.get(braced ?? bare);
    return value ?? whole;
  });
}

// Windows shells: the powershell tool, and the powershell and cmd calls inside bash, are checked with backslashes read as
// path separators, because cmd and PowerShell have no backslash escape.
function checkBash(src: string, env: CheckEnv, tail: boolean, depth: number, windows = false): Hit | null {
  if (depth > MAX_DEPTH) return null;
  const text = windows ? src.replace(/\\/g, "/") : src;
  // Fails closed for Windows shells: a secret file named anywhere in the command is a hit, whatever the command is.
  if (windows) {
    const file = wordsDeep(text, 0).find((w) => isSensitivePath(w, env, true));
    if (file !== undefined) return { rule: "print-secret-file", file };
  }
  const parsed = parseAll(text);
  const anySecretVar = secretVarNames(parsed.masked, env).length > 0;
  const vars = assignmentsOf(parsed.pipelines);
  for (const stages of parsed.pipelines) {
    for (let i = 0; i < stages.length; i++) {
      const hit = checkStage(stages, i, tail, env, anySecretVar, vars);
      if (hit) return hit;
      const st = stages[i];
      const vis = isPrinter(st.head) && visibleAfter(stages, i, tail);
      for (const body of st.bodies) {
        const inner = checkBash(body, env, vis, depth + 1);
        if (inner) return inner;
      }
      const shell = interpreterBody(st);
      if (shell !== undefined) {
        const inner = checkBash(shell, env, visibleAfter(stages, i, tail), depth + 1, true);
        if (inner) return inner;
      }
    }
  }
  return null;
}

// ---------- tool calls ----------

export interface CheckEnv extends PathEnv {
  extraNames: ReadonlySet<string>;
  // Environment-style names of registered secrets.
  knownNames: ReadonlySet<string>;
  // Name of the registered value found in text, if any.
  findKnown(text: string): string | undefined;
}

function collectStrings(v: unknown, out: string[] = [], depth = 0): string[] {
  if (depth > 32) return out;
  if (typeof v === "string") out.push(v);
  else if (Array.isArray(v)) for (const x of v) collectStrings(x, out, depth + 1);
  else if (v && typeof v === "object") for (const x of Object.values(v)) collectStrings(x, out, depth + 1);
  return out;
}

// The first rule that fires for one tool call, or null. Layer 1 (known values and token shapes) runs on every
// string of every tool. The shell and path rules run on bash, read and grep.
export function checkCall(tool: string, input: unknown, env: CheckEnv): Hit | null {
  const strings = collectStrings(input);
  for (const s of strings) {
    const name = env.findKnown(s);
    if (name !== undefined) return { rule: "known-secret-value", name };
  }
  for (const s of strings) {
    const name = findPatternName(s);
    if (name !== undefined) return { rule: "token-pattern", name };
  }
  const obj = (input && typeof input === "object" ? input : {}) as Record<string, unknown>;
  let hit: Hit | null = null;
  if ((tool === "bash" || tool === "powershell") && typeof obj.command === "string") {
    hit = checkBash(obj.command, env, true, 0, tool === "powershell");
  } else if ((tool === "read" || tool === "grep") && typeof obj.path === "string" && isSensitivePath(obj.path, env, true)) {
    hit = { rule: "read-secret-file", file: obj.path };
  }
  // A value can be assembled from quoted pieces, so a file word is checked against the values too.
  if (hit?.file !== undefined) {
    const name = env.findKnown(hit.file);
    if (name !== undefined) return { rule: "known-secret-value", name };
  }
  return hit;
}

// ---------- messages ----------

// The rule's reason sentence for one hit.
export function describe(hit: Hit): string {
  const rule = RULE_BY_ID.get(hit.rule);
  return rule ? fill(rule.reason, hit) : hit.rule;
}

export function fill(text: string, hit: Hit): string {
  const name = hit.name ?? "a secret";
  const varName = hit.name !== undefined && ENV_NAME_RE.test(hit.name) ? hit.name : "NAME";
  const file = hit.file ?? "a secret file";
  return text
    .replace(/\{name\}/g, () => name)
    .replace(/\{file\}/g, () => file)
    .replace(/\bNAME\b/g, () => varName)
    .replace(/\bFILE\b/g, () => hit.file ?? "FILE");
}

// What the model reads when a call is blocked. Order: what was blocked and the rule id, the safe alternatives,
// and only last the ask for the user. Never contains a value (the caller also redacts the text).
// askTool: the name of the typed question tool when it is loaded (rpiv-ask-user-question). Then the model asks with it.
export function blockMessage(hit: Hit, configFile: string, askTool?: string): string {
  const rule = RULE_BY_ID.get(hit.rule);
  const alternatives = rule ? rule.alternatives.map((a) => `- ${fill(a, hit)}`) : [];
  const ask = askTool
    ? `Only if none of these can work, ask the user with the ${askTool} tool, with the options allow once, allow this rule for the session, or set secret-guard.mode to redact or off in ${configFile}.`
    : `Only if none of these can work, ask the user to allow it: allow once, allow this rule for the session, or set secret-guard.mode to redact or off in ${configFile}.`;
  return [
    `secret-guard blocked this call: ${describe(hit)} (rule ${hit.rule}).`,
    "The harness never shows keys to the model. Do the job like this instead:",
    ...alternatives,
    `${ask} Do not retry the same call without asking.`,
  ].join("\n");
}

export function ruleFor(id: RuleId): Rule | undefined {
  return RULE_BY_ID.get(id);
}
