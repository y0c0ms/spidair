// The feedback tool and /feedback command with a fake pi, ctx and Forgejo: the line written, the rate limit, the list,
// the issue filed or commented, and a Forgejo failure that never fails the tool.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir, homedir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import feedback, {
  appendEntry,
  commentBody,
  feedbackFile,
  FEEDBACK_DEFAULTS,
  install,
  issueBody,
  issueTitle,
  listText,
  readEntries,
  readForgejoToken,
  FEEDBACK_TOOL,
  type FeedbackConfig,
  type FeedbackEntry,
} from "./index.ts";

type Handler = (event: any, ctx: any) => any;

// No token file exists, so a test that does not name Forgejo never reaches the network, even on a machine with a real token.
const NO_FORGEJO: FeedbackConfig = {
  forgejoUrl: "http://127.0.0.1:9",
  forgejoRepo: "y0c0ms/spidair",
  forgejoTokenFile: join(mkdtempSync(join(tmpdir(), "feedback-notoken-")), "missing.token"),
};

function load(file: string, deps: { config?: FeedbackConfig; fetch?: typeof fetch } = {}) {
  const handlers = new Map<string, Handler>();
  const tools: Record<string, { execute: Function }> = {};
  const commands: Record<string, { handler: Function }> = {};
  install(
    {
      on: (name: string, fn: Handler) => handlers.set(name, fn),
      registerTool: (t: { name: string; execute: Function }) => (tools[t.name] = t),
      registerCommand: (name: string, c: { handler: Function }) => (commands[name] = c),
    } as unknown as ExtensionAPI,
    { file, config: NO_FORGEJO, ...deps },
  );
  return { handlers, tools, commands };
}

const TOKEN = "tok-SECRET-do-not-print-123";
const API = "http://forgejo.test:3000/api/v1";

// A fake Forgejo: each "METHOD /api/v1/path" key answers with its JSON (or a status), and every request is recorded.
type Route = { status?: number; json?: unknown } | Error;
type Call = { method: string; path: string; search: string; body: any; auth: string | undefined; signal: unknown };
function fakeForgejo(routes: Record<string, Route>) {
  const calls: Call[] = [];
  const fetchFn = async (url: string, init: any) => {
    const u = new URL(url);
    const key = `${init.method} ${u.pathname}`;
    calls.push({ method: init.method, path: u.pathname, search: u.search, body: init.body ? JSON.parse(init.body) : undefined, auth: init.headers.Authorization, signal: init.signal });
    const route = routes[key] ?? { status: 404, json: { message: "no route" } };
    if (route instanceof Error) throw route;
    return new Response(JSON.stringify(route.json ?? {}), { status: route.status ?? 200 });
  };
  return { fetch: fetchFn as unknown as typeof fetch, calls };
}

// A token file and the Forgejo config that reads it.
function forgejoConfig(): FeedbackConfig {
  const tokenFile = join(mkdtempSync(join(tmpdir(), "feedback-token-")), "forgejo-issues.token");
  writeFileSync(tokenFile, `${TOKEN}\n`);
  return { forgejoUrl: "http://forgejo.test:3000/", forgejoRepo: "y0c0ms/spidair", forgejoTokenFile: tokenFile };
}

function fakeCtx(sessionFile: string | null = "/s/abc.jsonl") {
  const notices: { message: string; level: string }[] = [];
  return {
    cwd: "/work/repo",
    model: { id: "qwen3.8-27b" },
    sessionManager: { getSessionFile: () => sessionFile ?? undefined, getSessionId: () => "sid-1" },
    ui: { notify: (message: string, level: string) => notices.push({ message, level }) },
    notices,
  };
}

const newFile = () => join(mkdtempSync(join(tmpdir(), "feedback-")), "agent", "feedback.jsonl");
const lineCount = (file: string) => readFileSync(file, "utf8").trim().split("\n").length;

test("the tool returns noted and appends one JSON line with session, model, cwd, cost and lastToolCallId", async () => {
  const file = newFile();
  const { tools, handlers } = load(file);
  const ctx = fakeCtx();
  handlers.get("tool_result")!({ toolCallId: "call-9" }, ctx);
  const r = await tools[FEEDBACK_TOOL].execute("c1", { target: "read", cost: "tokens", note: "Returned the whole file for a grep." }, undefined, undefined, ctx);
  assert.equal(r.content[0].text, "noted");
  assert.equal(lineCount(file), 1);
  const e = JSON.parse(readFileSync(file, "utf8")) as FeedbackEntry;
  assert.equal(e.target, "read");
  assert.equal(e.cost, "tokens");
  assert.equal(e.note, "Returned the whole file for a grep.");
  assert.equal(e.session, "/s/abc.jsonl");
  assert.equal(e.model, "qwen3.8-27b");
  assert.equal(e.cwd, "/work/repo");
  assert.equal(e.lastToolCallId, "call-9");
  assert.ok(!Number.isNaN(Date.parse(e.ts)));
});

test("no session file: the session id is used; no earlier tool call: no lastToolCallId key", async () => {
  const file = newFile();
  const { tools } = load(file);
  await tools[FEEDBACK_TOOL].execute("c1", { target: "bash", cost: "time", note: "Waited on a hung command." }, undefined, undefined, fakeCtx(null));
  const e = JSON.parse(readFileSync(file, "utf8")) as FeedbackEntry;
  assert.equal(e.session, "sid-1");
  assert.equal("lastToolCallId" in e, false);
});

test("secret-looking text is redacted before it is stored", async () => {
  const file = newFile();
  const { tools } = load(file);
  const key = `ghp_${"a".repeat(36)}`;
  await tools[FEEDBACK_TOOL].execute("c1", { target: `guard ${key}`, cost: "both", note: `the token ${key} was blocked` }, undefined, undefined, fakeCtx());
  const raw = readFileSync(file, "utf8");
  assert.ok(!raw.includes(key));
  assert.match(raw, /\[REDACTED:github-token-pattern\]/);
});

test("rate limit: three reports per session, then noted (limit reached) with nothing stored; session_start resets", async () => {
  const file = newFile();
  const { tools, handlers } = load(file);
  const ctx = fakeCtx();
  const texts: string[] = [];
  for (let i = 0; i < 5; i++) {
    const r = await tools[FEEDBACK_TOOL].execute(`c${i}`, { target: `t${i}`, cost: "tokens", note: "n" }, undefined, undefined, ctx);
    texts.push(r.content[0].text);
  }
  assert.deepEqual(texts, ["noted", "noted", "noted", "noted (limit reached)", "noted (limit reached)"]);
  assert.equal(lineCount(file), 3);

  handlers.get("session_start")!({}, ctx);
  const again = await tools[FEEDBACK_TOOL].execute("c9", { target: "after", cost: "time", note: "n" }, undefined, undefined, ctx);
  assert.equal(again.content[0].text, "noted");
  assert.equal(lineCount(file), 4);
});

test("/feedback says so when the file is empty, and lists the reports grouped by target with counts", async () => {
  const file = newFile();
  const { commands } = load(file);
  const empty = fakeCtx();
  await commands.feedback.handler("", empty);
  assert.equal(empty.notices[0].message, "No feedback yet.");

  const base = { ts: "t", session: "s", model: "m", cwd: "/" };
  appendEntry(file, { ...base, target: "read", cost: "tokens", note: "a" });
  appendEntry(file, { ...base, target: "guard:secret", cost: "time", note: "b" });
  appendEntry(file, { ...base, target: "read", cost: "both", note: "c" });
  const shown = fakeCtx();
  await commands.feedback.handler("", shown);
  assert.equal(shown.notices.length, 1);
  const msg = shown.notices[0].message;
  assert.equal(shown.notices[0].level, "info");
  assert.match(msg, /last 3 report/);
  assert.match(msg, /2× read \(tokens 1, both 1\)/);
  assert.match(msg, /1× guard:secret \(time 1\)/);
  assert.ok(msg.indexOf("2× read") < msg.indexOf("1× guard"));
});

test("the list keeps the last 20 reports, and a bad line is skipped", () => {
  const file = newFile();
  const base: FeedbackEntry = { ts: "t", session: "s", model: "m", cwd: "/", target: "x", cost: "tokens", note: "" };
  for (let i = 0; i < 25; i++) appendEntry(file, { ...base, target: `t${i}` });
  writeFileSync(file, readFileSync(file, "utf8") + "{not json\n");
  const got = readEntries(file);
  assert.equal(got.length, 20);
  assert.equal(got[0].target, "t5");
  assert.equal(listText([]), "No feedback yet.");
});

test("the default path honours SPIDAIR_AGENT_DIR, else ~/.config/spidair/agent", () => {
  assert.equal(feedbackFile({ SPIDAIR_AGENT_DIR: "/tmp/agent" }), join("/tmp/agent", "feedback.jsonl"));
  assert.equal(feedbackFile({}, "/home/u"), join("/home/u", ".config", "spidair", "agent", "feedback.jsonl"));
});

const ISSUES = `${API}/repos/y0c0ms/spidair/issues`;
const LABELS = `${API}/repos/y0c0ms/spidair/labels`;
const reportLabels = (labels: { id: number; name: string }[], repo = "y0c0ms/spidair") => ({ [`GET /api/v1/repos/${repo}/labels`]: { json: labels } });

test("a new target files an issue titled feedback: <target> with the feedback label; the label is created once", async () => {
  const file = newFile();
  const forgejo = fakeForgejo({
    "GET /api/v1/repos/y0c0ms/spidair/issues": { json: [] },
    ...reportLabels([{ id: 3, name: "bug" }]),
    "POST /api/v1/repos/y0c0ms/spidair/labels": { json: { id: 7, name: "feedback" } },
    "POST /api/v1/repos/y0c0ms/spidair/issues": { json: { number: 12 } },
  });
  const { tools, handlers } = load(file, { config: forgejoConfig(), fetch: forgejo.fetch });
  const ctx = fakeCtx();
  handlers.get("tool_result")!({ toolCallId: "call-9" }, ctx);
  const r = await tools[FEEDBACK_TOOL].execute("c1", { target: "  Read ", cost: "tokens", note: "Returned the whole file for a grep." }, undefined, undefined, ctx);
  assert.equal(r.content[0].text, "noted (filed #12)");

  const search = forgejo.calls[0];
  assert.equal(search.method, "GET");
  assert.equal(search.path, "/api/v1/repos/y0c0ms/spidair/issues");
  assert.match(search.search, /state=open/);
  assert.match(search.search, /labels=feedback/);
  assert.ok(search.signal instanceof AbortSignal, "every request carries the 10 s timeout signal");

  const label = forgejo.calls.find((c) => c.method === "POST" && c.path.endsWith("/labels"));
  assert.deepEqual(label?.body, { name: "feedback", color: "#ca8a04" });

  const issue = forgejo.calls.find((c) => c.method === "POST" && c.path.endsWith("/issues"));
  assert.equal(issue?.body.title, "feedback: read");
  assert.deepEqual(issue?.body.labels, [7]);
  assert.match(issue?.body.body, /\*\*Target:\*\* +Read/);
  assert.match(issue?.body.body, /Returned the whole file for a grep\./);
  assert.match(issue?.body.body, /- model: qwen3\.8-27b/);
  assert.match(issue?.body.body, /- session: \/s\/abc\.jsonl/);
  assert.match(issue?.body.body, /- cwd: \/work\/repo/);
  assert.equal(issue?.auth, `token ${TOKEN}`);
  assert.equal(lineCount(file), 1, "the local line is written too");
});

test("the label is not created again when the repo already has it", async () => {
  const forgejo = fakeForgejo({
    "GET /api/v1/repos/y0c0ms/spidair/issues": { json: [] },
    ...reportLabels([{ id: 4, name: "feedback" }]),
    "POST /api/v1/repos/y0c0ms/spidair/issues": { json: { number: 13 } },
  });
  const { tools } = load(newFile(), { config: forgejoConfig(), fetch: forgejo.fetch });
  const r = await tools[FEEDBACK_TOOL].execute("c1", { target: "bash", cost: "time", note: "Waited." }, undefined, undefined, fakeCtx());
  assert.equal(r.content[0].text, "noted (filed #13)");
  assert.equal(forgejo.calls.some((c) => c.method === "POST" && c.path.endsWith("/labels")), false);
  assert.deepEqual(forgejo.calls.at(-1)?.body.labels, [4]);
});

test("a second report for the same target comments on the open issue instead of filing another", async () => {
  const file = newFile();
  const forgejo = fakeForgejo({
    "GET /api/v1/repos/y0c0ms/spidair/issues": { json: [{ number: 5, title: "feedback: grep" }, { number: 12, title: "feedback: read" }] },
    "POST /api/v1/repos/y0c0ms/spidair/issues/12/comments": { json: { id: 99 } },
  });
  const { tools } = load(file, { config: forgejoConfig(), fetch: forgejo.fetch });
  const ctx = fakeCtx("/s/second.jsonl");
  const r = await tools[FEEDBACK_TOOL].execute("c2", { target: "READ", cost: "both", note: "Read the same file twice." }, undefined, undefined, ctx);
  assert.equal(r.content[0].text, "noted (filed #12)");
  assert.equal(forgejo.calls.some((c) => c.method === "POST" && c.path.endsWith("/issues")), false, "no new issue");
  const comment = forgejo.calls.find((c) => c.path.endsWith("/issues/12/comments"));
  assert.equal(comment?.method, "POST");
  assert.match(comment?.body.body, /\*\*Cost:\*\* both/);
  assert.match(comment?.body.body, /Read the same file twice\./);
  assert.match(comment?.body.body, /- session: \/s\/second\.jsonl/);
  assert.match(comment?.body.body, /- ts: /);
  assert.equal(lineCount(file), 1);
});

test("Forgejo down or erroring: the tool still answers noted and the line is still written", async () => {
  for (const routes of [
    { "GET /api/v1/repos/y0c0ms/spidair/issues": new TypeError("fetch failed") },
    { "GET /api/v1/repos/y0c0ms/spidair/issues": { status: 500, json: { message: "boom" } } },
  ] as Record<string, Route>[]) {
    const file = newFile();
    const { tools } = load(file, { config: forgejoConfig(), fetch: fakeForgejo(routes).fetch });
    const r = await tools[FEEDBACK_TOOL].execute("c1", { target: "edit", cost: "tokens", note: "Forgejo was down." }, undefined, undefined, fakeCtx());
    assert.equal(r.content[0].text, "noted");
    assert.equal(lineCount(file), 1);
    assert.equal(JSON.parse(readFileSync(file, "utf8")).target, "edit");
  }
});

test("a failed Forgejo write after the lookup still answers noted", async () => {
  const forgejo = fakeForgejo({
    "GET /api/v1/repos/y0c0ms/spidair/issues": { json: [] },
    ...reportLabels([]),
    "POST /api/v1/repos/y0c0ms/spidair/labels": { status: 422, json: { message: "label exists" } },
  });
  const file = newFile();
  const { tools } = load(file, { config: forgejoConfig(), fetch: forgejo.fetch });
  const r = await tools[FEEDBACK_TOOL].execute("c1", { target: "write", cost: "time", note: "n" }, undefined, undefined, fakeCtx());
  assert.equal(r.content[0].text, "noted");
  assert.equal(lineCount(file), 1);
});

test("no token file: no Forgejo request at all, and the tool answers noted", async () => {
  const forgejo = fakeForgejo({});
  const { tools } = load(newFile(), { config: NO_FORGEJO, fetch: forgejo.fetch });
  const r = await tools[FEEDBACK_TOOL].execute("c1", { target: "grep", cost: "time", note: "n" }, undefined, undefined, fakeCtx());
  assert.equal(r.content[0].text, "noted");
  assert.equal(forgejo.calls.length, 0);
});

test("the token never appears in the tool result, the stored line, or the issue and comment bodies", async () => {
  const file = newFile();
  const forgejo = fakeForgejo({
    "GET /api/v1/repos/y0c0ms/spidair/issues": { json: [] },
    ...reportLabels([{ id: 1, name: "feedback" }]),
    "POST /api/v1/repos/y0c0ms/spidair/issues": { json: { number: 2 } },
  });
  const { tools } = load(file, { config: forgejoConfig(), fetch: forgejo.fetch });
  const r = await tools[FEEDBACK_TOOL].execute("c1", { target: "x", cost: "both", note: "n" }, undefined, undefined, fakeCtx());
  const bodies = forgejo.calls.map((c) => JSON.stringify(c.body ?? null) + c.path + c.search);
  for (const text of [r.content[0].text, readFileSync(file, "utf8"), ...bodies]) assert.ok(!text.includes(TOKEN));
});

test("the feedback config namespace names the Forgejo url, repo and token file; the defaults name the homelab", async () => {
  assert.deepEqual(FEEDBACK_DEFAULTS, {
    forgejoUrl: "",
    forgejoRepo: "y0c0ms/spidair",
    forgejoTokenFile: "~/.config/spidair/forgejo-issues.token",
  });
  const dir = mkdtempSync(join(tmpdir(), "feedback-config-"));
  const tokenFile = join(dir, "t");
  writeFileSync(tokenFile, `${TOKEN}\n`);
  const configFile = join(dir, "config.json");
  writeFileSync(configFile, JSON.stringify({ feedback: { forgejoUrl: "http://forge.lan:3000", forgejoRepo: "me/elsewhere", forgejoTokenFile: tokenFile } }));
  const before = process.env.SPIDAIR_CONFIG;
  process.env.SPIDAIR_CONFIG = configFile;
  try {
    const forgejo = fakeForgejo({
      "GET /api/v1/repos/me/elsewhere/issues": { json: [] },
      ...reportLabels([{ id: 1, name: "feedback" }], "me/elsewhere"),
      "POST /api/v1/repos/me/elsewhere/issues": { json: { number: 1 } },
    });
    const tools: Record<string, { execute: Function }> = {};
    install(
      { on() {}, registerTool: (t: { name: string; execute: Function }) => (tools[t.name] = t), registerCommand() {} } as unknown as ExtensionAPI,
      { file: newFile(), fetch: forgejo.fetch },
    );
    const r = await tools[FEEDBACK_TOOL].execute("c1", { target: "x", cost: "time", note: "n" }, undefined, undefined, fakeCtx());
    assert.equal(r.content[0].text, "noted (filed #1)");
    assert.equal(forgejo.calls[0].path, "/api/v1/repos/me/elsewhere/issues");
    assert.equal(new URL("http://forge.lan:3000").host, "forge.lan:3000");
    assert.equal(forgejo.calls[0].auth, `token ${TOKEN}`);
  } finally {
    if (before === undefined) delete process.env.SPIDAIR_CONFIG;
    else process.env.SPIDAIR_CONFIG = before;
  }
});

test("readForgejoToken expands a leading ~ and treats an empty file as no token", () => {
  const dir = mkdtempSync(join(tmpdir(), "feedback-home-"));
  const before = process.env.HOME;
  process.env.HOME = dir;
  try {
    assert.equal(homedir(), dir);
    writeFileSync(join(dir, "tok"), `${TOKEN}\n`);
    assert.equal(readForgejoToken("~/tok"), TOKEN);
    writeFileSync(join(dir, "empty"), "  \n");
    assert.equal(readForgejoToken("~/empty"), undefined);
    assert.equal(readForgejoToken("~/missing"), undefined);
  } finally {
    process.env.HOME = before;
  }
});

test("the issue title is feedback: <target> with the target lowercased and trimmed, and the comment has no title", () => {
  assert.equal(issueTitle("  Guard:Secret "), "feedback: guard:secret");
  const e: FeedbackEntry = { ts: "2026-01-01T00:00:00.000Z", session: "s", model: "m", cwd: "/", target: "read", cost: "tokens", note: "n" };
  assert.match(issueBody(e), /\*\*Target:\*\* read/);
  assert.equal(commentBody(e).includes("Target"), false);
});

test("the default export registers the tool and the command", () => {
  const names: string[] = [];
  feedback({
    on() {},
    registerTool: (t: { name: string }) => names.push(`tool:${t.name}`),
    registerCommand: (n: string) => names.push(`cmd:${n}`),
  } as unknown as ExtensionAPI);
  assert.deepEqual(names, ["tool:feedback", "cmd:feedback"]);
});
