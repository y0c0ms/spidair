// role-bash policy: the pure decision. Which bash command a restricted child role may run.
// Restricted roles: spidair-lead and spidair-manager. Every other role (workers, the main session, unknown) gets no change.
// A command line passes only if EVERY simple command in it passes. The line is split on ; && || | & and newlines
// (quotes respected). Anything the lexer cannot read is refused (fail closed).
// Rules (the rule name is part of the refusal text): syntax, substitution, subshell, brace, heredoc, redirect,
// assignment, program, git, git-config, push-main, push-all, push-no-refspec, push-head, push-exec, branch-main,
// eb, cargo, node-test, find, rg, date, tee.

export const RESTRICTED_ROLES: ReadonlySet<string> = new Set(["spidair-lead", "spidair-manager"]);

// The child's system prompt starts with this tag (pi-subagents child-launch.js: taggedPrompt). The main session has none.
const ROLE_TAG = /<active_agent name="([^"]*)"\s*\/>/;

/** The agent name of a child, from its system prompt. Undefined for the main session or any prompt without the tag. */
export function roleOf(systemPrompt: unknown): string | undefined {
  if (typeof systemPrompt !== "string") return undefined;
  return ROLE_TAG.exec(systemPrompt)?.[1];
}

export interface Word {
  value: string; // quotes removed, backslashes resolved
  expandable: boolean; // an unquoted or double-quoted $ (the shell would expand it)
  glob: boolean; // an unquoted * ? or [ (the shell would expand it)
}

export interface Redirect {
  op: string;
  target: Word;
}

export interface Segment {
  words: Word[];
  redirects: Redirect[];
}

export type Verdict = { allowed: true } | { allowed: false; rule: string; detail: string };

export class PolicyRefusal extends Error {
  readonly rule: string;
  readonly detail: string;
  constructor(rule: string, detail: string) {
    super(`${rule}: ${detail}`);
    this.name = "PolicyRefusal";
    this.rule = rule;
    this.detail = detail;
  }
}

const refuse = (rule: string, detail: string): never => {
  throw new PolicyRefusal(rule, detail);
};

interface OpenWord {
  value: string;
  expandable: boolean;
  glob: boolean;
  quoted: boolean;
}

const isBlank = (c: string): boolean => c === " " || c === "\t" || c === "\r";

// Splits a command line into simple commands. Throws PolicyRefusal for constructs that cannot be checked safely.
export function lex(src: string): Segment[] {
  const segments: Segment[] = [];
  let seg: Segment = { words: [], redirects: [] };
  let word: OpenWord | undefined;
  // A redirect operator waits for its target word.
  let awaitingTarget = false;

  const openWord = (): OpenWord => {
    word ??= { value: "", expandable: false, glob: false, quoted: false };
    return word;
  };
  const flushWord = (): void => {
    if (!word) return;
    const done: Word = { value: word.value, expandable: word.expandable, glob: word.glob };
    word = undefined;
    if (awaitingTarget) {
      const last = seg.redirects[seg.redirects.length - 1];
      last.target = done;
      awaitingTarget = false;
    } else {
      seg.words.push(done);
    }
  };
  const endSegment = (): void => {
    flushWord();
    if (awaitingTarget) refuse("redirect", "a redirection has no target");
    if (seg.words.length > 0 || seg.redirects.length > 0) segments.push(seg);
    seg = { words: [], redirects: [] };
  };
  const addRedirect = (op: string): void => {
    seg.redirects.push({ op, target: { value: "", expandable: false, glob: false } });
    awaitingTarget = true;
  };

  let i = 0;
  while (i < src.length) {
    const c = src[i];
    const next = src[i + 1];

    if (c === "'") {
      const end = src.indexOf("'", i + 1);
      if (end < 0) refuse("syntax", "unterminated single quote");
      openWord().value += src.slice(i + 1, end);
      openWord().quoted = true;
      i = end + 1;
      continue;
    }

    if (c === '"') {
      const w = openWord();
      w.quoted = true;
      i++;
      let closed = false;
      while (i < src.length) {
        const d = src[i];
        if (d === '"') {
          closed = true;
          i++;
          break;
        }
        if (d === "\\" && i + 1 < src.length && '"\\$`\n'.includes(src[i + 1])) {
          if (src[i + 1] !== "\n") w.value += src[i + 1];
          i += 2;
          continue;
        }
        if (d === "`") refuse("substitution", "backticks run a command");
        if (d === "$") {
          if (src[i + 1] === "(") refuse("substitution", "$( ) runs a command");
          w.expandable = true;
        }
        w.value += d;
        i++;
      }
      if (!closed) refuse("syntax", "unterminated double quote");
      continue;
    }

    if (c === "\\") {
      if (next === undefined) refuse("syntax", "a trailing backslash");
      if (next !== "\n") {
        const w = openWord();
        w.value += next;
        w.quoted = true;
      }
      i += 2;
      continue;
    }

    if (c === "`") refuse("substitution", "backticks run a command");

    if (c === "$") {
      if (next === "(") refuse("substitution", "$( ) runs a command");
      if (next === "'") refuse("syntax", "$'...' quoting is not allowed");
      const w = openWord();
      w.expandable = true;
      w.value += c;
      i++;
      continue;
    }

    if (isBlank(c)) {
      flushWord();
      i++;
      continue;
    }

    if (c === "\n") {
      endSegment();
      i++;
      continue;
    }

    if (c === ";" || c === "|" || (c === "&" && next !== ">")) {
      endSegment();
      i++;
      continue;
    }

    if (c === "(" || c === ")") refuse("subshell", "( ) groups and subshells are not allowed");
    // A bare {} is literal in bash (find -exec's placeholder). Any other unquoted brace may expand into words.
    if (c === "{" && next === "}") {
      openWord().value += "{}";
      i += 2;
      continue;
    }
    if (c === "{" || c === "}") refuse("brace", "unquoted { or } is not allowed (brace expansion)");

    if (c === ">" || c === "<" || (c === "&" && next === ">")) {
      // A bare fd number right before the operator (2>file) is not a word.
      if (word && !word.quoted && /^\d+$/.test(word.value)) word = undefined;
      else flushWord();
      if (awaitingTarget) refuse("redirect", "two redirections in a row");
      const rest = src.slice(i, i + 4);
      const op = /^(&>>|&>|>>|>\||>&|>|<<<|<<|<>|<&|<)/.exec(rest)?.[1] ?? c;
      if (op === "<<" || op === "<<<") refuse("heredoc", "heredocs are not allowed");
      if (op === "<>") refuse("redirect", "<> opens a file for writing");
      addRedirect(op);
      i += op.length;
      continue;
    }

    const w = openWord();
    if (c === "*" || c === "?" || c === "[") w.glob = true;
    w.value += c;
    i++;
  }
  endSegment();
  return segments;
}

// A redirect may write only to /tmp/... or /dev/null. Expansions and globs are refused (the target is unknown).
function writableTarget(target: Word): boolean {
  if (target.expandable || target.glob || target.value === "") return false;
  if (target.value === "/dev/null") return true;
  const v = target.value;
  if (!v.startsWith("/tmp/")) return false;
  // A ".." that climbs out of /tmp is refused: normalise by hand, no path module needed for a plain prefix check.
  return !v.split("/").includes("..");
}

function checkRedirect(r: Redirect): void {
  const t = r.target.value;
  if (r.op === "<") return; // reading is allowed
  const fdDup = /^(\d+|-)$/.test(t);
  if ((r.op === ">&" || r.op === "<&") && fdDup) return; // 2>&1, >&2, 0<&-
  if (r.op === "<&") refuse("redirect", `'${r.op} ${t}' duplicates an input from a name`);
  if (!writableTarget(r.target)) refuse("redirect", `'${r.op} ${t}' writes outside /tmp and /dev/null`);
}

const isMainName = (name: string): boolean => {
  const n = name.replace(/^\+/, "").replace(/^refs\/heads\//, "").replace(/^heads\//, "");
  return n === "main" || n === "master" || n.endsWith("/main") || n.endsWith("/master");
};

const GIT_NO_ARG_OPTIONS: ReadonlySet<string> = new Set([
  "--no-pager",
  "-P",
  "--paginate",
  "--no-optional-locks",
  "--bare",
  "--no-replace-objects",
  "--literal-pathspecs",
  "--glob-pathspecs",
  "--noglob-pathspecs",
  "--icase-pathspecs",
  "--no-advice",
]);
const GIT_ARG_OPTIONS: ReadonlySet<string> = new Set(["-C", "-c", "--git-dir", "--work-tree", "--namespace"]);
const GIT_SUBCOMMANDS: ReadonlySet<string> = new Set([
  "status",
  "diff",
  "log",
  "show",
  "branch",
  "fetch",
  "merge",
  "rebase",
  "cherry-pick",
  "worktree",
  "push",
  "rev-parse",
  "merge-base",
  "add",
  "commit",
  "stash",
]);
// Config keys whose values run a program (or alter what runs). A -c with one of these is refused.
const GIT_CONFIG_EXEC = /(command|program|pager|editor|helper|driver|textconv|proxy|hook|askpass|fsmonitor|alias|filter|external|pack|include|url|exec|browser|attributesfile)/i;

function checkOutputPath(value: string): void {
  if (value !== "/dev/null" && !writableTarget({ value, expandable: false, glob: false })) {
    refuse("git", `--output ${value} writes outside /tmp and /dev/null`);
  }
}

function checkPush(rest: Word[]): void {
  const positional: string[] = [];
  for (const w of rest) {
    const v = w.value;
    if (v === "--all" || v === "--mirror" || v === "--tags") refuse("push-all", `git push ${v} can name main`);
    if (v.startsWith("--receive-pack") || v.startsWith("--exec")) refuse("push-exec", `${v} runs a remote program`);
    if (v.startsWith("-")) continue;
    if (w.glob) refuse("push-main", `the shell would expand ${v} into branch names`);
    positional.push(v);
  }
  if (positional.length < 2) {
    refuse("push-no-refspec", "name the remote and a branch: git push origin <branch> (a bare push can reach main)");
  }
  for (const spec of positional.slice(1)) {
    const colon = spec.indexOf(":");
    const src = colon < 0 ? spec : spec.slice(0, colon);
    const dst = colon < 0 ? undefined : spec.slice(colon + 1);
    const srcName = src.replace(/^\+/, "");
    if (dst === undefined && srcName === "HEAD") {
      refuse("push-head", "git push origin HEAD can reach main: name the branch, e.g. git push origin HEAD:<branch>");
    }
    if (dst === undefined && srcName.includes("*")) refuse("push-main", `pattern '${spec}' can name main`);
    if (dst !== undefined && dst.includes("*")) refuse("push-main", `pattern destination '${spec}' can name main`);
    if (isMainName(srcName)) refuse("push-main", `refspec '${spec}' names main or master`);
    if (dst !== undefined && isMainName(dst)) refuse("push-main", `refspec '${spec}' names main or master`);
  }
}

function checkBranch(rest: Word[]): void {
  const hasOption = rest.some((w) => w.value.startsWith("-"));
  const names = rest.filter((w) => !w.value.startsWith("-"));
  if (hasOption && names.some((w) => isMainName(w.value))) {
    refuse("branch-main", "git branch with an option (delete, rename, force) names main or master");
  }
  if (names.some((w) => w.glob) && hasOption) refuse("branch-main", "a glob with a branch option is not allowed");
}

function checkGit(args: Word[]): void {
  let i = 0;
  for (; i < args.length; i++) {
    const v = args[i].value;
    if (GIT_NO_ARG_OPTIONS.has(v)) continue;
    if (GIT_ARG_OPTIONS.has(v)) {
      const value = args[i + 1];
      if (!value) refuse("git", `${v} needs a value`);
      if (v === "-c" && GIT_CONFIG_EXEC.test(value.value.split("=")[0])) {
        refuse("git-config", `-c ${value.value.split("=")[0]} can run a program`);
      }
      i++;
      continue;
    }
    if (/^--(git-dir|work-tree|namespace)=/.test(v)) continue;
    if (v.startsWith("-")) refuse("git", `global option ${v} is not allowed`);
    break;
  }
  if (i >= args.length) refuse("git", "no git subcommand");
  const sub = args[i].value;
  const rest = args.slice(i + 1);
  if (!GIT_SUBCOMMANDS.has(sub)) refuse("git", `git ${sub} is not allowed`);
  for (let j = 0; j < rest.length; j++) {
    const w = rest[j];
    if (w.expandable) refuse("git", "git arguments must be literal: $ is not expanded here");
    if (w.value === "--output") checkOutputPath(rest[j + 1]?.value ?? "");
    else if (w.value.startsWith("--output=")) checkOutputPath(w.value.slice("--output=".length));
  }
  if (sub === "push") checkPush(rest);
  if (sub === "branch") checkBranch(rest);
}

const CARGO_SUBCOMMANDS: ReadonlySet<string> = new Set(["nextest", "clippy", "check", "test", "deny", "metadata", "tree"]);

function checkCargo(args: Word[]): void {
  let i = 0;
  if (args[i]?.value.startsWith("+")) i++;
  const sub = args[i]?.value;
  if (sub === undefined) refuse("cargo", "no cargo subcommand");
  if (sub.startsWith("-")) refuse("cargo", "cargo options before the subcommand are not allowed");
  if (!CARGO_SUBCOMMANDS.has(sub)) refuse("cargo", `cargo ${sub} is not allowed`);
  for (const w of args.slice(i + 1)) {
    if (w.value === "--config" || w.value.startsWith("--config=")) refuse("cargo", "--config can run a program");
  }
}

// node --test with optional arguments: test files, and the runner options that cannot run or write anything.
const NODE_TEST_OPTIONS: ReadonlySet<string> = new Set([
  "--test-name-pattern",
  "--test-skip-pattern",
  "--test-timeout",
  "--test-concurrency",
  "--test-only",
  "--test-force-exit",
  "--test-reporter",
]);

function checkNodeTest(args: Word[]): void {
  for (const w of args) {
    if (!w.value.startsWith("-")) continue;
    const name = w.value.split("=")[0];
    if (!NODE_TEST_OPTIONS.has(name)) refuse("node-test", `node --test option ${name} is not allowed`);
  }
}

const FIND_BAD: ReadonlySet<string> = new Set([
  "-delete",
  "-exec",
  "-execdir",
  "-ok",
  "-okdir",
  "-fprint",
  "-fprint0",
  "-fprintf",
  "-fls",
]);

const PLAIN_PROGRAMS: ReadonlySet<string> = new Set(["ls", "cat", "head", "tail", "wc", "grep", "du", "df", "cd", "echo", "pwd"]);
const GATE_SCRIPTS: ReadonlySet<string> = new Set(["engine/tools/gate.sh", "tools/gate.sh"]);
const EB_PROGRAMS: ReadonlySet<string> = new Set(["eb", "~/scr/eb"]);

// argv: the words of one simple command, program first. Used for the shell line and, recursively, for what eb wraps.
function checkArgv(argv: Word[]): void {
  const program = argv[0];
  if (!program) refuse("program", "empty command");
  if (program.expandable || program.glob) refuse("program", `${program.value} is expanded by the shell`);
  const name = program.value;
  const args = argv.slice(1);
  if (/^[A-Za-z_][A-Za-z0-9_]*=/.test(name)) {
    refuse("assignment", `${name} sets a variable: env prefixes and assignments are not allowed`);
  }
  if (name === "tee") refuse("tee", "tee writes files: use a redirect to /tmp instead");
  if (EB_PROGRAMS.has(name)) {
    if (args.length === 1 && args[0].value === "status") return;
    if (args.length === 0) refuse("eb", "eb needs a command");
    if (args[0].value.startsWith("-")) refuse("eb", "eb options are not allowed");
    checkArgv(args);
    return;
  }
  if (name === "git") return checkGit(args);
  if (name === "cargo") return checkCargo(args);
  if (GATE_SCRIPTS.has(name)) return;
  if (name === "npm") {
    const ok =
      (args.length === 1 && args[0].value === "test") ||
      (args.length === 2 && args[0].value === "run" && args[1].value === "preflight");
    if (!ok) refuse("program", "npm is allowed only as npm test and npm run preflight");
    return;
  }
  if (name === "node") {
    if (args[0]?.value !== "--test") refuse("program", "node is allowed only as node --test");
    return checkNodeTest(args.slice(1));
  }
  if (PLAIN_PROGRAMS.has(name)) return;
  if (name === "rg") {
    for (const w of args) {
      if (w.value === "--pre" || w.value.startsWith("--pre=") || w.value.startsWith("--hostname-bin")) {
        refuse("rg", `${w.value} runs a program`);
      }
    }
    return;
  }
  if (name === "find") {
    for (const w of args) {
      if (FIND_BAD.has(w.value)) refuse("find", `${w.value} runs a command or writes files`);
    }
    return;
  }
  if (name === "date") {
    for (const w of args) {
      if (w.value === "-s" || w.value.startsWith("-s") || w.value.startsWith("--set")) refuse("date", "date can set the clock");
    }
    return;
  }
  refuse("program", `${name} is not an allowed command`);
}

function checkSegment(seg: Segment): void {
  for (const r of seg.redirects) checkRedirect(r);
  if (seg.words.length === 0) refuse("program", "a redirection without a command");
  checkArgv(seg.words);
}

/** The decision for one bash command line. Parse failures come back as refusals (rule syntax and friends). */
export function decideBash(command: string): Verdict {
  try {
    const segments = lex(command);
    if (segments.length === 0) refuse("program", "empty command");
    for (const seg of segments) checkSegment(seg);
    return { allowed: true };
  } catch (err) {
    if (err instanceof PolicyRefusal) return { allowed: false, rule: err.rule, detail: err.detail };
    throw err;
  }
}

export function refusalMessage(role: string, verdict: { rule: string; detail: string }): string {
  return `bash is restricted for role ${role}: ${verdict.rule}: ${verdict.detail}. Lead bash is restricted to git, checks and read-only commands; delegate file edits to a worker.`;
}
