import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join, parse } from "node:path";
import { addBrief, buildBlock, FILE_MAX_BYTES, FILES_TOTAL_BYTES, INTRO, isBroadWorkspace, LARGE_TREE_MAX_CHARS, listFiles, MARKER, NAME_LIST_MAX, SMALL_MAX_FILES } from "./brief.ts";
import { install } from "./index.ts";

function ws(files: Record<string, string | number>): string {
  const dir = mkdtempSync(join(tmpdir(), "wsbrief-"));
  for (const [rel, body] of Object.entries(files)) {
    const abs = join(dir, rel);
    mkdirSync(join(abs, ".."), { recursive: true });
    writeFileSync(abs, typeof body === "number" ? "x".repeat(body) : body);
  }
  return dir;
}

test("small workspace: tree, intro, and file contents with the marker and intro line", () => {
  const dir = ws({ "a.py": "print(1)\n", "README.md": "hi\n" });
  const block = buildBlock("look", dir);
  assert.ok(block.startsWith(MARKER));
  assert.ok(block.includes(INTRO));
  assert.ok(block.includes("a.py (9 B)"));
  assert.ok(block.includes("--- a.py\nprint(1)\n"));
  assert.ok(block.endsWith("</workspace>"));
});

test("order: named files, then task, readme, docs, instructions, source, tests", () => {
  const dir = ws({
    "src/main.py": "m\n",
    "tests/test_main.py": "t\n",
    "instructions.txt": "i\n",
    ".docs/guide.md": "g\n",
    "README.md": "r\n",
    "TASK.md": "k\n",
    "other.py": "o\n",
    "pick.py": "p\n",
  });
  const block = buildBlock("please fix pick.py and see ./src/main.py", dir);
  const order = [...block.matchAll(/^--- (.+)$/gm)].map((m) => m[1]);
  assert.deepEqual(order, ["pick.py", "src/main.py", "TASK.md", "README.md", ".docs/guide.md", "instructions.txt", "other.py", "tests/test_main.py"]);
});

test("ignore rules: ignored dirs and binaries leave the tree and the count", () => {
  const dir = ws({
    "a.py": "a\n",
    "node_modules/x/index.js": "x\n",
    ".git/HEAD": "ref\n",
    "dist/out.js": "o\n",
    "__pycache__/a.pyc": "c\n",
    "img.png": "png",
    "bin.dat": "a\u0000b",
  });
  const names = listFiles(dir).map((f) => f.rel);
  assert.deepEqual(names, ["a.py"]);
  const block = buildBlock("", dir);
  assert.ok(!block.includes("node_modules"));
  assert.ok(!block.includes(".git/"));
  assert.ok(!block.includes("img.png"));
});

test("secret-looking paths are excluded from tree and contents, even when named", () => {
  const dir = ws({
    "app.py": "a\n",
    ".env": "SECRET=1\n",
    ".env.local": "S=2\n",
    "cert.pem": "p\n",
    "server.key": "k\n",
    "auth.json": "{}\n",
    "id_rsa": "r\n",
    "id_rsa.pub": "r\n",
  });
  const prompt = "read .env, cert.pem, server.key, auth.json, id_rsa and app.py";
  const block = buildBlock(prompt, dir);
  assert.deepEqual(
    listFiles(dir).map((f) => f.rel),
    ["app.py"],
  );
  assert.ok(!block.includes("SECRET=1"));
  assert.ok(!block.includes(".env"));
  assert.ok(!block.includes("cert.pem"));
  assert.ok(!block.includes("auth.json"));
  assert.ok(!block.includes("id_rsa"));
  assert.ok(block.includes("--- app.py"));
});

test("named files: only path-like tokens that exist under cwd, no globs, no escapes", () => {
  const dir = ws({ "a.py": "a\n", "b.py": "b\n" });
  const block = buildBlock("open *.py and ../secret.txt and missing.py", dir);
  assert.ok(!block.includes("--- missing.py"));
  assert.ok(!block.includes("secret.txt"));
  assert.ok(block.includes("--- a.py") || block.includes("--- b.py"));
});

test("caps: a file over 4 KB is not included; total file bytes stay under 12 KB", () => {
  const dir = ws({ "big.py": FILE_MAX_BYTES + 1, "s1.py": 4000, "s2.py": 4000, "s3.py": 4000, "s4.py": 4000 });
  const block = buildBlock("", dir);
  assert.ok(block.includes("Not included: big.py"));
  const bodies = [...block.matchAll(/^--- .+\n(x+)\n/gm)].map((m) => m[1].length);
  assert.ok(bodies.reduce((a, b) => a + b, 0) <= FILES_TOTAL_BYTES);
  assert.equal(bodies.length, 3);
  assert.ok(block.includes("Not included: big.py, s4.py"));
});

test("large workspace: shallow tree, named and doc files only, source and tests not included", () => {
  const files: Record<string, string> = {};
  for (let i = 0; i < SMALL_MAX_FILES + 3; i++) files[`pkg/mod${i}/file${i}.py`] = `x${i}\n`;
  files["README.md"] = "readme\n";
  files["src/deep/keep.py"] = "keep\n";
  files["pick/zz.py"] = "named\n";
  const dir = ws(files);
  const block = buildBlock("check pick/zz.py", dir);
  assert.ok(block.includes("Tree (top 2 levels"));
  assert.ok(!block.includes("pkg/mod0/file0.py (")); // deeper than two levels: shown only as a dir
  assert.ok(block.includes("pkg/mod0/"));
  const tree = block.slice(0, block.indexOf("Files:") === -1 ? undefined : block.indexOf("Files:"));
  assert.ok(tree.length < LARGE_TREE_MAX_CHARS + 400);
  assert.ok(block.includes("--- pick/zz.py\nnamed\n"));
  assert.ok(block.includes("--- README.md\nreadme\n"));
  assert.ok(!block.includes("--- src/deep/keep.py"));
  assert.ok(block.includes("Not included:") && block.includes("src/deep/keep.py"));
});

test("large workspace: tree is cut at the cap with a count of the rest", () => {
  const files: Record<string, string> = {};
  for (let i = 0; i < 400; i++) files[`d${String(i).padStart(3, "0")}/f.py`] = "x\n";
  const dir = ws(files);
  const block = buildBlock("", dir);
  assert.match(block, /\.\.\. \d+ more/);
});

test("no files: no block", () => {
  const dir = ws({});
  assert.equal(addBrief("hello", dir), "hello");
});

test("addBrief appends after the prompt with one blank line", () => {
  const dir = ws({ "a.py": "a\n" });
  const out = addBrief("hello", dir);
  assert.ok(out.startsWith("hello\n\n" + MARKER));
});

test("idempotent: a second call returns the text unchanged", () => {
  const dir = ws({ "a.py": "a\n", "README.md": "r\n" });
  const once = addBrief("hello", dir);
  assert.equal(addBrief(once, dir), once);
});

type Handler = (event: { text: string; source: string }, ctx: { cwd: string }) => unknown;

function fakePi(): { handlers: Record<string, Handler>; pi: never; fire: (name: string, payload: unknown) => void } {
  const handlers: Record<string, Handler> = {};
  const pi = {
    on: (name: string, fn: Handler) => {
      handlers[name] = fn;
    },
    events: { on: () => undefined },
  };
  return { handlers, pi: pi as never, fire: () => undefined };
}

test("input hook: the first user message gets the block once per session", () => {
  process.env.SPIDAIR_CONFIG = join(mkdtempSync(join(tmpdir(), "wsbrief-cfg-")), "missing.json");
  const dir = ws({ "a.py": "a\n" });
  const { handlers, pi } = fakePi();
  install(pi);
  const input = handlers.input;
  const first = input({ text: "hi", source: "interactive" }, { cwd: dir }) as { action: string; text: string };
  assert.equal(first.action, "transform");
  assert.ok(first.text.startsWith("hi\n\n" + MARKER));
  assert.equal(input({ text: "second", source: "interactive" }, { cwd: dir }), undefined);
  handlers.session_start({}, {});
  const again = input({ text: "new session", source: "interactive" }, { cwd: dir }) as { text: string };
  assert.ok(again.text.startsWith("new session\n\n" + MARKER));
});

test("input hook: extension-sent messages do not use up the first-message slot", () => {
  process.env.SPIDAIR_CONFIG = join(mkdtempSync(join(tmpdir(), "wsbrief-cfg-")), "missing.json");
  const dir = ws({ "a.py": "a\n" });
  const { handlers, pi } = fakePi();
  install(pi);
  assert.equal(handlers.input({ text: "steer", source: "extension" }, { cwd: dir }), undefined);
  const real = handlers.input({ text: "hi", source: "rpc" }, { cwd: dir }) as { text: string };
  assert.ok(real.text.includes(MARKER));
});

const SECRET_CASES: [string, string][] = [
  ["private key block", "-----BEGIN RSA PRIVATE KEY-----\nMIIEfakefakefake\n"],
  ["AWS access key id", "aws = AKIAABCDEFGHIJKLMNOP\n"],
  ["OpenAI style key", "k = sk-abcdefghijklmnopqrstuvwx\n"],
  ["GitHub token", "t ghp_abcdefghijklmnopqrstuvwxyz0123456789\n"],
  ["Slack token", "s xoxb-1234-5678\n"],
  ["assigned password", "Password = hunter2hunter2\n"],
];

for (const [name, body] of SECRET_CASES) {
  test(`content check: ${name} is not included and not printed`, () => {
    const dir = ws({ "app.py": "a\n", "conf.txt": body });
    const block = buildBlock("", dir);
    assert.ok(block.includes("Not included (looks like a secret): conf.txt"));
    assert.ok(!block.includes("--- conf.txt"));
    assert.ok(!block.includes(body.trim()));
    assert.ok(block.includes("--- app.py"));
  });
}

test("content check: clean file is included", () => {
  const dir = ws({ "clean.py": "def add(a, b):\n    return a + b\n" });
  const block = buildBlock("", dir);
  assert.ok(block.includes("--- clean.py\ndef add(a, b):"));
  assert.ok(!block.includes("looks like a secret"));
});

test("name cap: 2,000 files in 40 folders show 20 names, a count, and stay under 8 KB", () => {
  const files: Record<string, string> = { "TASK.md": "task\n", "README.md": "readme\n", "instructions.md": "do it\n" };
  for (let d = 0; d < 40; d++) {
    for (let f = 0; f < 50; f++) files[`d${String(d).padStart(2, "0")}/f${String(f).padStart(3, "0")}.py`] = "x\n";
  }
  const dir = ws(files);
  const block = buildBlock("", dir);
  assert.ok(block.length < 8 * 1024, `block is ${block.length} chars`);
  const line = block.split("\n").find((l) => l.startsWith("Not included: ")) ?? "";
  assert.equal(line.split(", ").length, NAME_LIST_MAX + 1);
  assert.ok(line.endsWith("... 1980 more"), line.slice(-40));
  assert.ok(block.includes("--- TASK.md"));
});

test("name cap: 30 secret-looking docs show 20 names and the count", () => {
  const files: Record<string, string> = {};
  for (let i = 0; i < 30; i++) files[`.docs/note${String(i).padStart(2, "0")}.md`] = "password = hunter2hunter2\n";
  const dir = ws(files);
  const block = buildBlock("", dir);
  const line = block.split("\n").find((l) => l.startsWith("Not included (looks like a secret): ")) ?? "";
  assert.equal(line.split(", ").length, NAME_LIST_MAX + 1);
  assert.ok(line.endsWith("... 10 more"), line.slice(-40));
  assert.ok(!block.includes("hunter2"));
});

test("walk budget: a tree of folders stops after maxEntries, so a prompt cannot stall on it", () => {
  const files: Record<string, string> = {};
  for (let i = 0; i < 300; i++) files[`d${String(i).padStart(3, "0")}/f.txt`] = "x";
  const dir = ws(files);
  const found = listFiles(dir, Infinity, 50);
  assert.ok(found.length > 0 && found.length <= 50, `found ${found.length}`);
});

test("broad workspace: the home directory and a drive root get no brief, a project below home does", () => {
  const project = mkdtempSync(join(homedir(), "wsbrief-proj-"));
  try {
    writeFileSync(join(project, "README.md"), "hello");
    assert.equal(isBroadWorkspace(homedir()), true);
    assert.equal(isBroadWorkspace(parse(homedir()).root), true);
    assert.equal(isBroadWorkspace(project), false);
    assert.equal(buildBlock("hi", homedir()), "");
  } finally {
    rmSync(project, { recursive: true, force: true });
  }
});
