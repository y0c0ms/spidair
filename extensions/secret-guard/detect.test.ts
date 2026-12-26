import { test } from "node:test";
import assert from "node:assert/strict";
import {
  blockMessage,
  checkCall,
  fill,
  findPatternName,
  globToRegExp,
  isPlaceholderValue,
  redactPatterns,
  RULES,
  ruleFor,
  type CheckEnv,
  type Hit,
  type RuleId,
} from "./detect.ts";

// Every value in this file is fake. SECRET is registered as OMNIROUTE_API_KEY.
const SECRET = "FAKE-SECRET-value-0001";
const GH = `ghp_${"a".repeat(36)}`;
// Built at run time so no token shape sits in this source. FORTY is Cloudflare's 40-character API token.
const CF = `cfut_${"aB3cD4eF5gH6".repeat(2)}`;
const FORTY = "aB3cD4eF5gH6".repeat(4).slice(0, 40);

function env(): CheckEnv {
  return {
    cwd: "/work",
    home: "/home/u",
    sensitiveGlobs: [globToRegExp("/opt/backups/*.txt")],
    extraNames: new Set(),
    knownNames: new Set(["OMNIROUTE_API_KEY"]),
    findKnown: (text) => (text.includes(SECRET) ? "OMNIROUTE_API_KEY" : undefined),
  };
}

const bash = (command: string) => checkCall("bash", { command }, env());

type Case = [string, unknown];

// Blocked and allowed examples per rule. Each example is one tool call: [tool, input].
const CASES: Record<RuleId, { blocked: Case[]; allowed: Case[] }> = {
  "known-secret-value": {
    blocked: [["bash", { command: `curl -s -H "Authorization: Bearer ${SECRET}" https://example.invalid` }]],
    allowed: [["bash", { command: 'curl -s -H "Authorization: Bearer $OMNIROUTE_API_KEY" https://example.invalid' }]],
  },
  "token-pattern": {
    blocked: [
      ["bash", { command: `curl -H "X-Auth: ${GH}" https://example.invalid` }],
      ["bash", { command: `echo ${CF}` }],
      ["bash", { command: `export CF_API_TOKEN=${FORTY}` }],
    ],
    allowed: [
      ["bash", { command: "echo ghp_short" }],
      ["bash", { command: "CF_API_TOKEN=$CF_TOKEN cargo test" }],
      ["bash", { command: "CLOUDFLARE_API_TOKEN=<token> cargo test" }],
      ["bash", { command: `CLOUDFLARE_API_TOKEN=${"x".repeat(40)} cargo test` }],
    ],
  },
  "print-secret-variable": {
    blocked: [
      ["bash", { command: "echo $OMNIROUTE_API_KEY" }],
      ["bash", { command: 'printf "%s\\n" "${OMNIROUTE_API_KEY}"' }],
      ["bash", { command: "printenv OMNIROUTE_API_KEY" }],
      ["bash", { command: 'echo "key=$OMNIROUTE_API_KEY" | tee notes.txt' }],
    ],
    allowed: [
      ["bash", { command: "printenv OMNIROUTE_API_KEY | wc -c" }],
      ["bash", { command: 'test -n "$OMNIROUTE_API_KEY" && echo set' }],
      ["bash", { command: 'echo "key=$OMNIROUTE_API_KEY" > out.env' }],
      ["bash", { command: "echo '$OMNIROUTE_API_KEY'" }],
      ["bash", { command: 'curl -s -H "Authorization: Bearer $OMNIROUTE_API_KEY" https://example.invalid | jq .' }],
    ],
  },
  "dump-environment": {
    blocked: [
      ["bash", { command: "env" }],
      ["bash", { command: "printenv" }],
      ["bash", { command: "set" }],
      ["bash", { command: "export -p" }],
      ["bash", { command: "declare -x" }],
      ["bash", { command: "env | grep -i key" }],
      ["bash", { command: "printenv | sort" }],
      ["bash", { command: `python3 -c "import os;print(os.environ)"` }],
      ["bash", { command: `python3 -c "import os,json;print(json.dumps(dict(os.environ), indent=2))"` }],
      ["bash", { command: `node -e "console.log(process.env)"` }],
      ["bash", { command: `node -e "console.log({...process.env})"` }],
      ["bash", { command: "Get-ChildItem env:" }],
    ],
    allowed: [
      ["bash", { command: "env | cut -s -d= -f1" }],
      ["bash", { command: "env | grep PATH" }],
      ["bash", { command: "env | grep -v -i key" }],
      ["bash", { command: "env | wc -l" }],
      ["bash", { command: "set -o pipefail" }],
      ["bash", { command: "declare -p OMNIROUTE" }],
      ["bash", { command: "declare -x OMNIROUTE_API_KEY=value" }],
      // One value, a count, and a dict the code builds itself print no environment.
      ["bash", { command: `python3 -c "import os;print(os.environ['HOME'])"` }],
      ["bash", { command: `python3 -c "import os;print(len(os.environ))"` }],
      ["bash", { command: `node -e "console.log(process.env.HOME)"` }],
      ["bash", { command: `python3 -c "print('set')"` }],
      ["bash", { command: `python3 -c "print({'env': 1})"` }],
      // Reading a configuration file, and printing it, is not a dump.
      ["bash", { command: `python3 -c "import json;print(json.load(open('settings.json')))"` }],
      ["bash", { command: "cat config.json | jq ." }],
      ["bash", { command: `python3 -c "import yaml;print(yaml.safe_load(open('config.yaml')))"` }],
      ["bash", { command: `node -e "console.log(require('./config.json'))"` }],
    ],
  },
  "print-secret-file": {
    blocked: [
      ["bash", { command: "cat .env" }],
      ["bash", { command: "grep OMNI ~/.npmrc" }],
      ["bash", { command: "head -n 3 ~/.omp/agent/.env" }],
      ["bash", { command: "cat /opt/backups/passwords.txt" }],
      ["bash", { command: "cat /proc/self/environ" }],
      ["bash", { command: "cat .env | sort" }],
      ["bash", { command: "cat ~/.aws/credentials" }],
      ["bash", { command: "cat ~/ops-folder12/cloudflare.env" }],
      ["bash", { command: "F=~/x/cloudflare.env; cat $F" }],
      ["bash", { command: "sort < secrets.env" }],
    ],
    allowed: [
      ["bash", { command: "cut -s -d= -f1 .env" }],
      ["bash", { command: 'grep -v -i -E "key|token|secret|password" .env' }],
      ["bash", { command: `test -n "$(grep -m1 '^OMNIROUTE_API_KEY=' .env)" && echo set` }],
      ["bash", { command: "cat .env > /dev/null" }],
      ["bash", { command: "cat README.md" }],
      ["bash", { command: "echo .env" }],
      ["bash", { command: "printf '%s\\n' .env" }],
      ["bash", { command: "git commit -m .env" }],
      ["bash", { command: "cat env" }],
      ["bash", { command: "cat .env.example" }],
    ],
  },
  "read-secret-file": {
    blocked: [
      ["read", { path: ".env" }],
      ["read", { path: "~/.npmrc" }],
      ["grep", { pattern: "OMNI", path: ".env" }],
    ],
    allowed: [
      ["read", { path: "README.md" }],
      ["grep", { pattern: "x", path: "src" }],
    ],
  },
  "trace-with-secret": {
    blocked: [
      ["bash", { command: 'curl -v -H "Authorization: Bearer $OMNIROUTE_API_KEY" https://example.invalid' }],
      ["bash", { command: 'curl -i https://example.invalid -H "X: $OMNIROUTE_API_KEY"' }],
      ["bash", { command: 'set -x; curl -H "Authorization: Bearer $OMNIROUTE_API_KEY" https://example.invalid' }],
      ["bash", { command: 'wget -d --header="Authorization: $OMNIROUTE_API_KEY" https://example.invalid' }],
    ],
    allowed: [
      ["bash", { command: "curl -v https://example.invalid" }],
      [
        "bash",
        { command: 'curl -s -o /dev/null -w "%{http_code}" -H "Authorization: Bearer $OMNIROUTE_API_KEY" https://example.invalid' },
      ],
    ],
  },
  "source-secret-file": {
    blocked: [
      ["bash", { command: "source .env" }],
      ["bash", { command: ". ~/.omp/agent/.env" }],
      ["bash", { command: "set -a; . ./.env; set +a" }],
      ["bash", { command: "set -a && source ~/.npmrc" }],
    ],
    allowed: [
      ["bash", { command: "source ./scripts/setup.sh" }],
      ["bash", { command: "NAME=$(grep -m1 '^OMNIROUTE_API_KEY=' .env | cut -d= -f2-)" }],
      ["bash", { command: 'curl -H "Authorization: Bearer $(spidair-secret get OMNIROUTE_API_KEY)" https://example.invalid' }],
    ],
  },
  "load-secret-file": {
    blocked: [
      ["bash", { command: "export $(cat .env)" }],
      ["bash", { command: 'eval "$(cat ~/.omp/agent/.env)"' }],
      ["bash", { command: 'env -S "$(cat .env)" node x.js' }],
      ["bash", { command: "xargs -a .env echo" }],
    ],
    allowed: [
      ["bash", { command: "export FOO=bar" }],
      ["bash", { command: 'eval "echo hi"' }],
      ["bash", { command: "env FOO=1 node x.js" }],
      ["bash", { command: "xargs -I{} echo x" }],
    ],
  },
};

function hitOf([tool, input]: Case): Hit | null {
  return checkCall(tool, input, env());
}

test("every rule in the table has blocked and allowed examples", () => {
  for (const rule of RULES) {
    assert.ok(CASES[rule.id], `no examples for ${rule.id}`);
    assert.ok(CASES[rule.id].blocked.length > 0 && CASES[rule.id].allowed.length > 0, rule.id);
  }
  assert.equal(RULES.length, Object.keys(CASES).length);
});

for (const rule of RULES) {
  test(`rule ${rule.id}: blocked examples fire it, allowed examples do not`, () => {
    for (const example of CASES[rule.id].blocked) {
      assert.equal(hitOf(example)?.rule, rule.id, JSON.stringify(example));
    }
    for (const example of CASES[rule.id].allowed) {
      assert.equal(hitOf(example), null, JSON.stringify(example));
    }
  });
}

test("rule table: 1 to 3 alternatives each, and reasons name the rule's subject", () => {
  for (const rule of RULES) {
    assert.ok(rule.alternatives.length >= 1 && rule.alternatives.length <= 3, rule.id);
    for (const alt of rule.alternatives) assert.ok(alt.length <= 200, `${rule.id}: long alternative`);
    assert.ok(rule.reason.length > 0, rule.id);
  }
});

// The alternatives are suggestions, so each shell command in them must pass this same guard.
test("every command in the alternatives is allowed by the guard", () => {
  const values: Record<string, string> = {
    NAME: "OMNIROUTE_API_KEY",
    FILE: ".env",
    URL: "https://example.invalid",
  };
  for (const rule of RULES) {
    for (const alt of rule.alternatives) {
      for (const [, span] of alt.matchAll(/`([^`]+)`/g)) {
        const command = span.replace(/\b(NAME|FILE|URL)\b/g, (w) => values[w]);
        assert.equal(bash(command), null, `${rule.id}: ${command}`);
      }
    }
  }
});

test("block message: rule id, alternatives first, the ask last, under 120 words, never the value", () => {
  for (const rule of RULES) {
    const hit: Hit = { rule: rule.id, name: "OMNIROUTE_API_KEY", file: ".env" };
    const msg = blockMessage(hit, "/cfg/spidair.config.json");
    assert.ok(msg.includes(`(rule ${rule.id})`), rule.id);
    assert.ok(msg.split(/\s+/).length <= 120, `${rule.id}: ${msg.split(/\s+/).length} words`);
    const ask = msg.indexOf("Only if none of these can work");
    const headerAt = msg.indexOf("Do the job like this instead");
    assert.ok(headerAt > 0 && ask > headerAt, `${rule.id}: ask must come after the alternatives`);
    for (const alt of rule.alternatives) {
      assert.ok(msg.includes(`- ${fill(alt, hit)}`), `${rule.id}: alternative missing`);
      assert.ok(msg.indexOf(`- ${fill(alt, hit)}`) > headerAt && msg.indexOf(`- ${fill(alt, hit)}`) < ask, rule.id);
    }
    assert.ok(msg.includes("allow once"), rule.id);
    assert.ok(msg.includes("secret-guard.mode"), rule.id);
    assert.ok(msg.includes("/cfg/spidair.config.json"), rule.id);
    assert.ok(!msg.includes(SECRET), rule.id);
  }
});

test("block message names the secret name only and uses the variable name when it is valid", () => {
  const msg = blockMessage({ rule: "print-secret-variable", name: "OMNIROUTE_API_KEY" }, "/c.json");
  assert.ok(msg.includes('"OMNIROUTE_API_KEY"'));
  assert.ok(msg.includes("printenv OMNIROUTE_API_KEY | wc -c"));
  const pattern = blockMessage({ rule: "token-pattern", name: "github-token-pattern" }, "/c.json");
  assert.ok(pattern.includes("(github-token-pattern)"));
  assert.ok(pattern.includes("$NAME"), "a pattern name is not a variable name");
});

test("every ruleFor id resolves", () => {
  for (const rule of RULES) assert.equal(ruleFor(rule.id)?.id, rule.id);
});

test("token patterns: examples match, short or unrelated text does not", () => {
  const examples: [string, string][] = [
    ["sk-key-pattern", `sk-ant-api03-${"a".repeat(30)}`],
    ["github-token-pattern", GH],
    ["github-token-pattern", `github_pat_${"A".repeat(30)}`],
    ["npm-token-pattern", `npm_${"b".repeat(36)}`],
    ["aws-access-key-pattern", `AKIA${"A".repeat(16)}`],
    ["slack-token-pattern", `xoxb-${"1".repeat(12)}`],
    ["jwt-pattern", `eyJ${"a".repeat(10)}.${"b".repeat(10)}.${"c".repeat(10)}`],
    ["pem-private-key-pattern", "-----BEGIN RSA PRIVATE KEY-----\nMIIBOgIBAAJ\n-----END RSA PRIVATE KEY-----"],
    ["bearer-token-pattern", `Bearer ${"x".repeat(20)}`],
  ];
  for (const [name, text] of examples) assert.equal(findPatternName(text), name, text.slice(0, 20));
  for (const text of ["sk-short", "task-manager-long-name-here", "Bearer $TOKEN", "npm_short", "ghp_short"]) {
    assert.equal(findPatternName(text), undefined, text);
  }
});

test("redactPatterns replaces each match with its pattern name and counts it through onHit", () => {
  const hits: string[] = [];
  const out = redactPatterns(`a ${GH} b ${GH} c`, (n) => hits.push(n));
  assert.equal(out, "a [REDACTED:github-token-pattern] b [REDACTED:github-token-pattern] c");
  assert.deepEqual(hits, ["github-token-pattern", "github-token-pattern"]);
});

test("a value inside a file path is caught by the value check", () => {
  // The raw input has no contiguous value, but the dequoted path word does.
  const hit = checkCall("read", { path: "FAKE-SECRET-value-0001.env" }, env());
  assert.equal(hit?.rule, "known-secret-value");
});

test("sensitive path examples use the configured glob and the basename list", () => {
  assert.equal(checkCall("read", { path: "/opt/backups/db.txt" }, env())?.rule, "read-secret-file");
  assert.equal(checkCall("read", { path: "/opt/backups/db.json" }, env()), null);
  assert.equal(checkCall("read", { path: "keys/id_rsa_work" }, env())?.rule, "read-secret-file");
});

test("template files (.env.example, .env.sample, .env.template) can be read and printed, but loading them is still blocked", () => {
  const readable: Case[] = [
    ["read", { path: ".env.example" }],
    ["read", { path: "config/.env.sample" }],
    ["grep", { pattern: "KEY", path: ".env.template" }],
    ["bash", { command: "cat .env.example" }],
    ["bash", { command: "head -n 5 ./.env.sample" }],
    ["bash", { command: "grep -v -i secret .env.template" }],
    ["powershell", { command: "Get-Content .env.example" }],
  ];
  for (const example of readable) assert.equal(hitOf(example), null, JSON.stringify(example));
  const loaded: Case[] = [
    ["bash", { command: "source .env.example" }],
    ["bash", { command: "set -a; . ./.env.sample; set +a" }],
    ["bash", { command: "export $(cat .env.template)" }],
    ["bash", { command: "env -S \"$(cat .env.example)\" node x.js" }],
  ];
  for (const example of loaded) assert.ok(hitOf(example), JSON.stringify(example));
  // A real value is still caught: the template itself is readable, the value is redacted by the result hook.
  assert.equal(checkCall("bash", { command: `cat .env.example; echo ${SECRET}` }, env())?.rule, "known-secret-value");
  // A configured glob that matches a template is still a secret file.
  const configured = { ...env(), sensitiveGlobs: [globToRegExp("/work/*.example")] };
  assert.equal(checkCall("read", { path: "/work/app.example" }, configured)?.rule, "read-secret-file");
  assert.equal(checkCall("read", { path: "/other/.env.example" }, configured), null);
});

test("cmd, PowerShell and their cmdlets are read as the POSIX commands they replace", () => {
  const blocked: Case[] = [
    ["bash", { command: 'powershell -NoProfile -Command "Get-Content .env"' }],
    ["bash", { command: "cmd /c type .env" }],
    ["bash", { command: `pwsh -EncodedCommand ${Buffer.from("Get-Content .env", "utf16le").toString("base64")}` }],
    ["bash", { command: "Get-ChildItem Env:" }],
    ["bash", { command: "echo %OMNIROUTE_API_KEY%" }],
    ["powershell", { command: "Get-Content C:\\Users\\u\\.env" }],
    ["powershell", { command: "Write-Output $env:OMNIROUTE_API_KEY" }],
    ["powershell", { command: "gci env:" }],
  ];
  for (const example of blocked) assert.ok(hitOf(example), JSON.stringify(example));
  const allowed: Case[] = [
    ["bash", { command: 'powershell -NoProfile -Command "Get-Date"' }],
    ["powershell", { command: "Get-ChildItem src" }],
    ["powershell", { command: "Get-Content README.md" }],
  ];
  for (const example of allowed) assert.equal(hitOf(example), null, JSON.stringify(example));
});

test("a Windows shell command that names a secret file is blocked whatever its cmdlet", () => {
  assert.equal(hitOf(["powershell", { command: "Import-Csv .env" }])?.rule, "print-secret-file");
  assert.equal(hitOf(["bash", { command: 'pwsh -c "Import-Csv ~/.npmrc"' }])?.rule, "print-secret-file");
  assert.equal(hitOf(["powershell", { command: "Import-Csv data.csv" }]), null);
});

test("inline interpreter code that reads a secret file is blocked (load-secret-file)", () => {
  const blocked: Case[] = [
    ["bash", { command: "python -c \"open('.env').read()\"" }],
    ["bash", { command: "python3 -c 'print(open(\".env\").read())'" }],
    ["bash", { command: "node -e \"console.log(require('fs').readFileSync('.env','utf8'))\"" }],
    ["bash", { command: "node -e 'fs.readFileSync(\".env\")'" }],
    ["bash", { command: "ruby -e 'puts File.read(\".env\")'" }],
    ["bash", { command: "perl -ne 'print' .env" }],
    ["bash", { command: "deno eval \"Deno.readTextFileSync('.env')\"" }],
    ["bash", { command: "python -c \"open('./.env').read()\"" }],
    ["bash", { command: "node -e \"require('fs').readFileSync('config/.env')\"" }],
    ["bash", { command: "node -e \"require('fs').readFileSync('.env.local')\"" }],
    ["bash", { command: "python -c \"open('.env.production').read()\"" }],
    ["bash", { command: "python -c \"open('~/.npmrc').read()\"" }],
    ["bash", { command: "python3 -c \"print(open('/proc/self/environ').read())\"" }],
  ];
  for (const example of blocked) {
    assert.equal(hitOf(example)?.rule, "load-secret-file", JSON.stringify(example));
  }
  // The same reads are blocked when the code is a shell pipeline stage, not only at the top level.
  assert.equal(bash("node -e \"fs.readFileSync('.env')\" | wc -c")?.rule, "load-secret-file");
});

test("inline interpreter code that only mentions .env, or reads templates and other files, is allowed", () => {
  const allowed: Case[] = [
    ["bash", { command: "node -e \"console.log('.env is ignored')\"" }],
    ["bash", { command: "python -c \"print('.env')\"" }],
    ["bash", { command: "python -c \"open('.env.example').read()\"" }],
    ["bash", { command: "node -e \"require('fs').readFileSync('.env.sample')\"" }],
    ["bash", { command: "ruby -e 'puts File.read(\".env.template\")'" }],
    ["bash", { command: "node -e \"require('fs').readFileSync('README.md')\"" }],
    ["bash", { command: "python -c \"print(1+1)\"" }],
    ["bash", { command: "node -e 'console.log(process.version)'" }],
    ["bash", { command: "node script.js" }],
    ["bash", { command: "perl -ne 'print' README.md" }],
    ["bash", { command: "deno eval \"console.log(1)\"" }],
  ];
  for (const example of allowed) assert.equal(hitOf(example), null, JSON.stringify(example));
  // A grep for the word env in code is a search, not an interpreter read.
  assert.equal(bash("grep -rn 'env' extensions/secret-guard/detect.ts"), null);
  assert.equal(bash("ls .env"), null);
});

test("a search tool's pattern is not a file: grep/rg for '.env' in source is allowed, reading a real .env is not", () => {
  assert.equal(bash(`grep -n "\.env" extensions/secret-guard/detect.ts`), null);
  assert.equal(bash(`rg ".env" src`), null);
  assert.equal(bash(`grep KEY .env`)?.rule, "print-secret-file");
  assert.equal(bash(`grep -e .env .env`)?.rule, "print-secret-file");
  assert.equal(bash(`rg -n token .env.local`)?.rule, "print-secret-file", "rg reads files too");
});

// Item 2: only a real path argument is a path. A heredoc body is text a command receives, echo and printf print what
// they are given, and a -m value is a commit message.
test("heredoc bodies, printed text and commit messages are not file arguments", () => {
  const allowed = [
    // The report that started this: the word "credentials" inside a heredoc body.
    "agent-bridge reply repo 44 <<'EOF'\ncredentials are in ~/.aws/credentials\nEOF",
    "agent-bridge reply repo 44 <<'EOF'\ncat .env\nEOF",
    "cat > notes.md <<'EOF'\n.env is not committed\nEOF",
    "git commit -m credentials",
    "git commit -m 'add credentials to the notes'",
    "git commit -m .env",
    "git commit -m \"$(cat <<'EOF'\nit's fine\nEOF\n)\"",
    "echo .env",
    "printf '%s\\n' .env",
    "echo credentials | wc -c",
    // A heredoc is what `cat` reads: nothing on disk is opened.
    "cat <<'EOF'\n.env\nEOF",
  ];
  for (const command of allowed) assert.equal(bash(command), null, JSON.stringify(command));
  const blocked: [string, string][] = [
    ["cat .env", "print-secret-file"],
    ["cat ~/.aws/credentials", "print-secret-file"],
    ["head -n 1 ~/.aws/credentials", "print-secret-file"],
    ["grep KEY .env", "print-secret-file"],
    ["source .env", "source-secret-file"],
  ];
  for (const [command, rule] of blocked) assert.equal(bash(command)?.rule, rule, command);
});

// Item 1, root cause: a value that names a variable, a command or a placeholder is not a credential. Redacting it
// would rewrite a command that runs: `Bearer $(secret get NAME)` would lose its `$(` and its closing quote.
// These strings are assembled at run time, so no credential-shaped text sits in this source.
const authHeader = (value: string, scheme = "Bearer") =>
  `curl -H "Authorization: ${scheme} ${value}" https://example.invalid`;
const AUTH_VALUE = "aB3cD4eF5gH6".repeat(2);

test("shell references and placeholders are not secrets, a literal value after a key is", () => {
  const kept = [
    authHeader("$TOKEN", "token"),
    authHeader("${T}"),
    authHeader("$BEARER_TOKEN_0123456789"),
    authHeader("$(secret get NAME)"),
    authHeader('`cat /run/secret`'),
    authHeader("<token>"),
    "CF_API_TOKEN=$CF_TOKEN cargo test",
    "CLOUDFLARE_API_TOKEN=<token> cargo test",
    `CLOUDFLARE_API_TOKEN=${"x".repeat(40)} cargo test`,
  ];
  for (const text of kept) {
    assert.equal(findPatternName(text), undefined, text);
    assert.equal(redactPatterns(text, () => {}), text, text);
  }
  const placeholders = ["$TOKEN", "${T}", "$(secret get X)", "`cmd`", "<token>", "%NAME%", "xxx", "[" + "REDACTED:Bearer Token]"];
  for (const value of placeholders) assert.equal(isPlaceholderValue(value), true, value);
  assert.equal(isPlaceholderValue(AUTH_VALUE), false);
  // A literal value is redacted, and only the value: the words around it stay as written.
  const literal = `CF_API_TOKEN=${FORTY}`;
  assert.equal(findPatternName(literal), "cloudflare-token-pattern");
  assert.equal(redactPatterns(literal, () => {}), "CF_API_TOKEN=[REDACTED:cloudflare-token-pattern]");
  // A quoted value keeps its closing quote: the marker replaces the credential, never the text next to it.
  const quoted = redactPatterns(authHeader(AUTH_VALUE), () => {});
  assert.ok(quoted.endsWith('" https://example.invalid'), quoted);
  assert.equal(quoted, 'curl -H "Authorization: [REDACTED:bearer-token-pattern]" https://example.invalid');
});

// Item 1, invariant: the text the model is told to run never carries a marker, whatever a redaction layer did.
test("no rule alternative or block message carries a redaction marker", () => {
  const marker = "[" + "REDACTED";
  for (const rule of RULES) {
    for (const alt of rule.alternatives) assert.ok(!alt.includes(marker), `${rule.id}: ${alt}`);
    assert.ok(!rule.reason.includes(marker), rule.id);
    const msg = blockMessage({ rule: rule.id, name: "OMNIROUTE_API_KEY", file: ".env" }, "/c.json");
    assert.ok(!msg.includes(marker), rule.id);
  }
});

// Item 3: `cloudflare.env` is a secret file, not only `.env`, and a simple assignment is resolved before the check.
test("*.env files are secret file paths, and a NAME=value assignment is resolved first", () => {
  const blocked: Case[] = [
    ["bash", { command: "cat ~/ops-folder12/cloudflare.env" }],
    ["bash", { command: "source ~/ops-folder12/cloudflare.env" }],
    ["bash", { command: "F=~/ops-folder12/cloudflare.env; cat $F" }],
    ["bash", { command: "F=/etc/app/cloudflare.env; . $F" }],
    ["bash", { command: "F=./cloudflare.env; cat ${F}" }],
    ["read", { path: "cloudflare.env" }],
    ["read", { path: "~/ops-folder12/cloudflare.env" }],
  ];
  for (const example of blocked) assert.ok(hitOf(example), JSON.stringify(example));
  const allowed: Case[] = [
    ["bash", { command: "cat env" }],
    ["bash", { command: "cat .env.example" }],
    ["bash", { command: "echo cloudflare.env" }],
    ["read", { path: ".env.example" }],
  ];
  for (const example of allowed) assert.equal(hitOf(example), null, JSON.stringify(example));
});
