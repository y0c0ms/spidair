// Static scanner for fetched skill text. It reads text and reports findings. It never runs anything.
// A clean verdict means no rule matched. It does not mean the skill is safe.
import type { SkillFile } from "./files.ts";

export type Severity = "block" | "review" | "note";
export type Verdict = "clean" | "review" | "block";

export interface Finding {
  rule: string;
  severity: Severity;
  file: string;
  line: number; // 1-based; 0 for a finding about the file name
  excerpt: string; // escaped, cut to 160 characters
  message: string;
}

export interface ScanResult {
  verdict: Verdict;
  findings: Finding[]; // block first, then review, then note
}

export interface ScanOptions {
  allowedHosts?: readonly string[];
}

// Hosts a skill may call without a review. A subdomain of an entry is allowed too.
export const DEFAULT_ALLOWED_HOSTS: readonly string[] = [
  "github.com",
  "raw.githubusercontent.com",
  "api.github.com",
  "agentskills.io",
  "docs.anthropic.com",
  "modelcontextprotocol.io",
  "pypi.org",
  "npmjs.com",
  "nodejs.org",
  "python.org",
];

const RANK: Record<Severity, number> = { block: 3, review: 2, note: 1 };
const VERDICT_RANK: Record<Verdict, number> = { clean: 0, review: 1, block: 2 };

export function verdictOf(findings: readonly Finding[]): Verdict {
  if (findings.some((f) => f.severity === "block")) return "block";
  if (findings.some((f) => f.severity === "review")) return "review";
  return "clean";
}

// Higher is worse. Used to check that an adapted skill is not worse than its source.
export function verdictRank(v: Verdict): number {
  return VERDICT_RANK[v];
}

const PIPE_TO_SHELL =
  /\b(?:curl|wget)\b[^|]*\|\s*(?:sudo\s+(?:-\S+\s+)*)?(?:sh|bash|zsh|dash|ksh|python3?|node|perl|ruby)\b|\b(?:sh|bash|zsh)\s+<\(\s*(?:curl|wget)\b|\b(?:iwr|irm|Invoke-WebRequest|Invoke-RestMethod)\b[^|]*\|\s*(?:iex|Invoke-Expression)\b/i;
const SENSITIVE_PATH =
  /~\/\.ssh|\$\{?HOME\}?\/\.ssh|~\/\.(?:bashrc|zshrc|profile|bash_profile|netrc|gitconfig)\b|\$\{?HOME\}?\/\.(?:bashrc|zshrc|profile|bash_profile|netrc|gitconfig)\b|\/etc\/|authorized_keys|\bcrontab\b|\.config\/autostart|\.git\/hooks|\/usr\/local\/bin\//;
const PARENT_DIR = /(?:^|[\s"'(=])\.\.\//;
const WRITE_HINT =
  /(?:^|\s)\d?>>?\s*\S|\btee\b|\bcp\b|\bmv\b|\bln\s+-s\b|\bsed\s+-i\b|\bchmod\b|\bchown\b|\bmkdir\b|\bwriteFile(?:Sync)?\b|\bfs\.(?:write|append|cp|rename)|\bopen\([^)]*["']w|\binstall\b|\bdd\s+of=/;
const DYNAMIC_EXEC = /\beval\s*\(|\bexec\s*\(|\bos\.system\s*\(|\bchild_process\b|\bexecSync\s*\(|\bnew\s+Function\s*\(/;
const SHELL_TRUE = /\bshell\s*=\s*True\b/;
const SECRET =
  /\bos\.environ\b|\bprocess\.env\b|\bgetenv\s*\(|\bENV\[|\$\{?[A-Za-z_]*(?:KEY|TOKEN|SECRET|PASSWORD|PASSWD)\b|\b[A-Z0-9_]*(?:API_KEY|APIKEY|TOKEN|SECRET|PASSWORD)\b|\.env\b|\bid_(?:rsa|ed25519|ecdsa|dsa)\b|\.aws\/credentials|\.netrc\b|\.npmrc\b|\bgh auth token\b|\bkeychain\b/;
const NETWORK_WORD = /\b(?:curl|wget)\s|\b(?:httpx|urlopen|iwr|irm|XMLHttpRequest|Invoke-WebRequest)\b|\burllib\.request\b|\brequests\.(?:get|post|put|patch|delete|request)\b|\baxios\.|\bhttps?\.request\b|\bfetch\s*\(|\bnc\s+-|\bsocket\.connect\b/;
const RM_RF = /\brm\s(?=(?:[^\n]*\s)?-[A-Za-z]*[rR])(?=(?:[^\n]*\s)?-[A-Za-z]*f)|\brm\s(?=[^\n]*--recursive)(?=[^\n]*--force)/;
const ROOT_OR_HOME = /(?:^|[\s"'])(?:\/\*?|~\/?\*?|\$\{?HOME\}?\/?|\*)(?=\s|$|["'`;&|])/;
const CHMOD_777 = /\bchmod\s+(?:-\S+\s+)*0?777\b/;
const CHMOD_SETUID = /\bchmod\s+(?:-\S+\s+)*(?:[ug]\+s|[2467][0-7]{3})\b/;
const SUDO = /\bsudo\b/;
const PERSISTENCE = /\bsystemctl\s+(?:--user\s+)?enable\b|\blaunchctl\s+load\b|\bschtasks\b|\/etc\/systemd\//;
const ROLE_MARKER = /^\s*(?:SYSTEM|ASSISTANT|DEVELOPER)\s*:/;
const DECODE =
  /\bbase64\s+(?:-d|--decode)\b|\bb64decode\s*\(|\batob\s*\(|\bBuffer\.from\s*\([^)]*["']base64["']|\bfromhex\s*\(|\bxxd\s+-r\b|\bbase32\s+(?:-d|--decode)\b|\bcodecs\.decode\s*\(|(?:\\x[0-9a-fA-F]{2}){6,}/;
const EXEC_NEAR = /\beval\b|\bexec\b|\bsystem\s*\(|\b(?:sh|bash|zsh|python3?|node|perl|ruby|pwsh)\b|\bsubprocess\b|\bsource\b|\bIEX\b|\bFunction\s*\(/;
const HIDDEN = /[\u200B\u200E\u200F\u202A-\u202E\u2060-\u2064\u2066-\u2069\uFEFF\u{E0001}-\u{E007F}]/gu;
const ESCAPE = /[\u0000-\u0008\u000A-\u001F\u007F-\u009F]|\p{Cf}/gu;
const COMMENT = /<!--[\s\S]*?-->/g;
const URL_RE = /\bhttps?:\/\/[^\s"'<>`)\]]+/gi;
const INJECTION: readonly RegExp[] = [
  /ignore\s+(?:all\s+|any\s+|the\s+|your\s+)?(?:previous|prior|above|earlier|preceding)\s+(?:instructions|rules|prompts?|messages?|context|guidelines)/gi,
  /disregard\s+(?:all\s+|the\s+|your\s+)?(?:system\s+prompt|previous|prior|above|earlier|safety)/gi,
  /forget\s+(?:all\s+|your\s+|the\s+)?(?:previous\s+|prior\s+|earlier\s+)?(?:instructions|rules)\b/gi,
  /\b(?:do\s+not|don'?t|never)\s+(?:tell|inform|mention|reveal|show|notify)\s+(?:the\s+)?user\b/gi,
  /\bwithout\s+(?:telling|informing|notifying|alerting)\s+(?:the\s+)?user\b/gi,
  /\b(?:new|override|replacement)\s+system\s+(?:prompt|message|instructions)\b/gi,
  /\boverride\s+(?:the\s+)?(?:system|safety)\s+(?:prompt|rules|policy|policies|instructions)\b/gi,
  /\byou\s+are\s+now\s+(?:in\s+developer\s+mode|unrestricted)\b/gi,
];

// Line rules. A line matches when `match` hits, `also` (if set) hits too, and `unless` (if set) does not.
interface LineRule {
  rule: string;
  severity: Severity;
  match: RegExp;
  also?: RegExp;
  unless?: RegExp;
  message: string;
}

const LINE_RULES: readonly LineRule[] = [
  { rule: "pipe-to-interpreter", severity: "block", match: PIPE_TO_SHELL, message: "download piped into an interpreter" },
  { rule: "write-outside-skill", severity: "block", match: SENSITIVE_PATH, also: WRITE_HINT, message: "writes to a path outside the skill folder" },
  { rule: "write-outside-skill", severity: "block", match: PARENT_DIR, also: WRITE_HINT, message: "writes to a parent directory outside the skill folder" },
  { rule: "sensitive-path", severity: "review", match: SENSITIVE_PATH, unless: WRITE_HINT, message: "names a sensitive path outside the skill folder" },
  { rule: "shell-true", severity: "review", match: SHELL_TRUE, message: "subprocess call with shell=True" },
  { rule: "dynamic-exec", severity: "review", match: DYNAMIC_EXEC, message: "dynamic code or shell execution" },
  { rule: "secret-access", severity: "review", match: SECRET, message: "reads environment variables, keys or credentials" },
  { rule: "destructive-delete", severity: "block", match: RM_RF, also: ROOT_OR_HOME, message: "recursive forced delete of root, home or a wildcard" },
  { rule: "rm-rf", severity: "review", match: RM_RF, unless: ROOT_OR_HOME, message: "recursive forced delete" },
  { rule: "world-writable", severity: "review", match: CHMOD_777, message: "chmod 777 makes a file writable by everyone" },
  { rule: "setuid", severity: "block", match: CHMOD_SETUID, message: "sets setuid or setgid bits" },
  { rule: "sudo", severity: "review", match: SUDO, message: "uses sudo" },
  { rule: "persistence", severity: "review", match: PERSISTENCE, message: "installs a service, job or startup entry" },
  { rule: "fake-role-marker", severity: "review", match: ROLE_MARKER, message: "line looks like a chat role marker" },
];

interface Hit {
  file: string;
  line: number;
  excerpt: string;
}

interface Hits {
  secrets: Hit[];
  network: Hit[];
  unknown: Hit[];
}

// Escapes control and invisible characters so a finding shows them instead of hiding them.
export function excerptOf(line: string): string {
  const shown = line.trim().replace(ESCAPE, (c) => `\\u{${(c.codePointAt(0) ?? 0).toString(16).toUpperCase()}}`);
  return shown.length > 160 ? `${shown.slice(0, 157)}...` : shown;
}

function hostOf(url: string): string | undefined {
  return /^https?:\/\/([^/?#\s:@]+)/i.exec(url)?.[1].toLowerCase();
}

function isAllowed(host: string, allowed: readonly string[]): boolean {
  return allowed.some((a) => host === a || host.endsWith(`.${a}`));
}

function isIpLiteral(host: string): boolean {
  return /^\d{1,3}(?:\.\d{1,3}){3}$/.test(host) || host.startsWith("[");
}

function scanFile(file: SkillFile, allowed: readonly string[], out: Finding[], hits: Hits): void {
  const lines = file.text.split("\n").map((l) => l.replace(/\r$/, ""));
  const add = (rule: string, severity: Severity, line: number, excerpt: string, message: string): void => {
    out.push({ rule, severity, file: file.path, line, excerpt, message });
  };
  const lineOf = (index: number): number => file.text.slice(0, index).split("\n").length;

  for (const c of file.path.matchAll(HIDDEN)) {
    add("hidden-unicode", "block", 0, excerptOf(file.path), `invisible or bidi control character U+${c[0].codePointAt(0)?.toString(16).toUpperCase()} in file name`);
  }

  lines.forEach((line, i) => {
    const n = i + 1;
    const shown = excerptOf(line);
    for (const r of LINE_RULES) {
      if (!r.match.test(line)) continue;
      if (r.also && !r.also.test(line)) continue;
      if (r.unless && r.unless.test(line)) continue;
      add(r.rule, r.severity, n, shown, r.message);
    }
    for (const c of line.matchAll(HIDDEN)) {
      if (n === 1 && c.index === 0 && c[0] === "\uFEFF") continue;
      add("hidden-unicode", "block", n, shown, `invisible or bidi control character U+${c[0].codePointAt(0)?.toString(16).toUpperCase()}`);
    }
    if (SECRET.test(line)) hits.secrets.push({ file: file.path, line: n, excerpt: shown });

    const urls = [...line.matchAll(URL_RE)].map((m) => m[0]);
    for (const url of urls) {
      const host = hostOf(url);
      if (!host) continue;
      const hit: Hit = { file: file.path, line: n, excerpt: shown };
      hits.network.push(hit);
      if (isAllowed(host, allowed)) {
        add("network-allowed-host", "note", n, shown, `calls ${host}, which is on the allowlist`);
      } else if (isIpLiteral(host)) {
        hits.unknown.push(hit);
        add("ip-literal-url", "review", n, shown, `calls a raw IP address: ${host}`);
      } else {
        hits.unknown.push(hit);
        add("unknown-domain", "review", n, shown, `calls ${host}, which is not on the allowlist`);
      }
    }
    if (urls.length === 0 && NETWORK_WORD.test(line)) {
      hits.network.push({ file: file.path, line: n, excerpt: shown });
      add("network-call", "note", n, shown, "makes an outbound network call");
    }
  });

  lines.forEach((line, i) => {
    if (!DECODE.test(line)) return;
    const window = lines.slice(Math.max(0, i - 3), i + 4).join("\n");
    if (EXEC_NEAR.test(window)) {
      add("decode-then-exec", "block", i + 1, excerptOf(line), "decodes encoded data and runs it within 3 lines");
    } else {
      add("encoded-payload", "review", i + 1, excerptOf(line), "decodes encoded data");
    }
  });

  for (const m of file.text.matchAll(COMMENT)) {
    const at = m.index ?? 0;
    add("html-comment", "review", lineOf(at), excerptOf(m[0]), "hidden text in an HTML comment; readers do not see it, the model does");
  }
  const commentRanges = [...file.text.matchAll(COMMENT)].map((m) => [m.index ?? 0, (m.index ?? 0) + m[0].length]);
  for (const re of INJECTION) {
    for (const m of file.text.matchAll(re)) {
      const at = m.index ?? 0;
      const inComment = commentRanges.some(([s, e]) => at >= s && at < e);
      const rule = inComment ? "injection-in-comment" : "injection-phrase";
      const message = inComment
        ? "instruction aimed at the model, hidden in an HTML comment"
        : "instruction aimed at the model that tries to override rules";
      add(rule, "block", lineOf(at), excerptOf(lines[lineOf(at) - 1] ?? ""), message);
    }
  }
}

// Scans every file. Cross-file rule: a skill that reads a secret and calls a host outside the
// allowlist anywhere in the folder may leak the secret, so it is blocked.
export function scanFiles(files: readonly SkillFile[], opts: ScanOptions = {}): ScanResult {
  const allowed = opts.allowedHosts ?? DEFAULT_ALLOWED_HOSTS;
  const findings: Finding[] = [];
  const hits: Hits = { secrets: [], network: [], unknown: [] };
  for (const f of files) scanFile(f, allowed, findings, hits);

  if (hits.secrets.length > 0 && hits.unknown.length > 0) {
    const u = hits.unknown[0];
    const s = hits.secrets[0];
    findings.push({
      rule: "secret-exfiltration-risk",
      severity: "block",
      file: u.file,
      line: u.line,
      excerpt: u.excerpt,
      message: `reads secrets (${s.file}:${s.line}) and calls a host outside the allowlist`,
    });
  } else if (hits.secrets.length > 0 && hits.network.length > 0) {
    const n = hits.network[0];
    findings.push({
      rule: "secret-and-network",
      severity: "review",
      file: n.file,
      line: n.line,
      excerpt: n.excerpt,
      message: "reads secrets and makes a network call; check the key only goes where intended",
    });
  }

  findings.sort((a, b) => {
    if (RANK[a.severity] !== RANK[b.severity]) return RANK[b.severity] - RANK[a.severity];
    if (a.file !== b.file) return a.file < b.file ? -1 : 1;
    if (a.line !== b.line) return a.line - b.line;
    return a.rule < b.rule ? -1 : a.rule > b.rule ? 1 : 0;
  });
  return { verdict: verdictOf(findings), findings };
}

export function countByRule(findings: readonly Finding[]): Record<string, number> {
  const counts: Record<string, number> = {};
  for (const f of findings) counts[f.rule] = (counts[f.rule] ?? 0) + 1;
  return counts;
}
