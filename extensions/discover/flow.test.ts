import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  addMcpServer,
  catalogSearchText,
  clampLimit,
  diffFiles,
  describeOutcome,
  indexStatus,
  lineDiff,
  mcpAddPreview,
  MAX_REPAIR_ROUNDS,
  mcpSearchLines,
  parseMcpAddArgs,
  parseRefreshArgs,
  parseSkillRef,
  runInstall,
  skillSearchLines,
  SUBMIT_TOOL,
} from "./flow.ts";
import type { AdaptRound, InstallDeps, McpFileIO, Submission } from "./flow.ts";
import type { FetchedSkill } from "./install/fetch.ts";
import type { SkillFile } from "./install/files.ts";
import { promote, stageSkill } from "./install/stage.ts";
import { loadSkill } from "./install/test-util.ts";
import type { RankedServer } from "./mcp/types.ts";
import type { SearchHit } from "./skills/search.ts";
import type { SkillEntry } from "./skills/types.ts";

// Fakes: the network (fetchSkill), the session model (askModel) and the user (confirm). Staging and promotion
// are the real functions, run in temp folders, so the "nothing lands" checks test the real code.

interface Env {
  root: string;
  skillsDir: string;
  stagingBase: string;
  asked: AdaptRound[];
  confirms: { title: string; message: string }[];
}

function env(): Env {
  const root = mkdtempSync(join(tmpdir(), "discover-flow-"));
  return { root, skillsDir: join(root, "skills"), stagingBase: join(root, "staging"), asked: [], confirms: [] };
}

function fetchedFrom(files: SkillFile[], path = "skills/clean"): FetchedSkill {
  return {
    repo: "acme/skills",
    path,
    ref: "main",
    sha: "e".repeat(40),
    committedAt: "2026-11-16T14:22:47Z",
    fetchedAt: "2026-11-22T10:00:00.000Z",
    files,
    skipped: [],
    license: { files: [] },
  };
}

// The reply format the prompt asks for. parseModelOutput adds the trailing newline back, so it is removed here.
function reply(files: readonly SkillFile[], notes: string[] = ["No change."]): string {
  const blocks = files.map((f) => `=== FILE ${f.path} ===\n${f.text.replace(/\n$/, "")}\n=== END FILE ===`);
  return [...blocks, "=== NOTES ===", ...notes].join("\n");
}

function submitted(files: readonly SkillFile[], notes?: string[]): Submission {
  return { kind: "submitted", output: reply(files, notes) };
}

// Answers the model calls in order. Records every prompt in env.asked.
function scripted(e: Env, replies: Submission[]): InstallDeps["askModel"] {
  return async (req) => {
    e.asked.push(req);
    const next = replies.shift();
    if (!next) throw new Error(`no scripted reply for round ${req.round}`);
    return next;
  };
}

function depsFor(e: Env, fetched: FetchedSkill, over: Partial<InstallDeps> = {}): InstallDeps {
  return {
    hasUI: true,
    skillsDir: e.skillsDir,
    stagingBase: e.stagingBase,
    now: () => new Date("2026-11-22T10:00:00Z"),
    fetchSkill: async () => fetched,
    askModel: async () => {
      throw new Error("the model must not be asked");
    },
    stage: stageSkill,
    promote,
    confirm: async (title, message) => {
      e.confirms.push({ title, message });
      return true;
    },
    ...over,
  };
}

const CLEAN = (): SkillFile[] => loadSkill("clean");
const ref = { repo: "acme/skills", path: "skills/clean", ref: "main" };

function installedNames(dir: string): string[] {
  return existsSync(dir) ? readdirSync(dir).sort() : [];
}

test("clean skill: adapted, staged, confirmed and promoted into the skills folder", async () => {
  const e = env();
  const files = CLEAN();
  const edited = files.map((f) =>
    f.path === "SKILL.md" ? { ...f, text: f.text.replace("# Format Python files", "# Format Python files (adapted)") } : f,
  );
  const outcome = await runInstall(
    { ref },
    depsFor(e, fetchedFrom(files), { askModel: scripted(e, [submitted(edited, ["Renamed the heading."])]) }),
  );

  assert.equal(outcome.status, "promoted");
  assert.equal(e.asked.length, 1, "one model call when the first reply is valid");
  assert.equal(e.asked[0].round, 0);
  assert.match(e.asked[0].prompt, new RegExp(SUBMIT_TOOL));
  assert.equal(e.confirms.length, 1, "exactly one confirm");
  assert.match(e.confirms[0].message, /Commit: e{40}/);
  assert.match(e.confirms[0].message, /Renamed the heading\./);
  assert.match(e.confirms[0].message, /- # Format Python files\n\+ # Format Python files \(adapted\)/);
  assert.equal(outcome.status === "promoted" && outcome.target, join(e.skillsDir, "clean"));
  assert.ok(existsSync(join(e.skillsDir, "clean", "SKILL.md")));
  assert.ok(existsSync(join(e.skillsDir, "clean", "PROVENANCE.json")));
  assert.match(readFileSync(join(e.skillsDir, "clean", "SKILL.md"), "utf8"), /\(adapted\)/);
});

test("block verdict: the model is never asked and nothing is staged", async () => {
  const e = env();
  const outcome = await runInstall({ ref: { ...ref, path: "skills/curl-pipe" } }, depsFor(e, fetchedFrom(loadSkill("curl-pipe"), "skills/curl-pipe")));

  assert.equal(outcome.status, "blocked");
  assert.equal(e.asked.length, 0);
  assert.equal(e.confirms.length, 0);
  assert.equal(existsSync(e.stagingBase), false, "nothing staged");
  assert.match(describeOutcome(outcome), /The model was not asked/);
});

test("user declines: the staged copy stays in staging and the skills folder is untouched", async () => {
  const e = env();
  const files = CLEAN();
  const outcome = await runInstall(
    { ref },
    depsFor(e, fetchedFrom(files), {
      askModel: scripted(e, [submitted(files)]),
      confirm: async () => false,
    }),
  );

  assert.equal(outcome.status, "declined");
  assert.deepEqual(installedNames(e.skillsDir), [], "skills folder stays empty");
  assert.ok(outcome.status === "declined" && existsSync(join(outcome.skillDir, "SKILL.md")), "staged copy kept");
});

test("headless run: stages only, never confirms, never promotes", async () => {
  const e = env();
  const files = CLEAN();
  const outcome = await runInstall(
    { ref },
    depsFor(e, fetchedFrom(files), {
      hasUI: false,
      askModel: scripted(e, [submitted(files)]),
      confirm: async () => {
        throw new Error("confirm must not run headless");
      },
    }),
  );

  assert.equal(outcome.status, "staged");
  assert.equal(e.confirms.length, 0);
  assert.deepEqual(installedNames(e.skillsDir), []);
  assert.ok(outcome.status === "staged" && existsSync(join(outcome.skillDir, "PROVENANCE.json")));
  assert.match(describeOutcome(outcome), /nothing was copied/);
});

test("validator failure: one repair round per failed reply, gives up after two repairs", async () => {
  const e = env();
  const bad: SkillFile[] = [{ path: "SKILL.md", text: "# no frontmatter here\n" }];
  const outcome = await runInstall({ ref }, depsFor(e, fetchedFrom(CLEAN()), { askModel: scripted(e, [submitted(bad), submitted(bad), submitted(bad)]) }));

  assert.equal(MAX_REPAIR_ROUNDS, 2);
  assert.equal(e.asked.length, 3, "first attempt plus two repairs");
  assert.deepEqual(
    e.asked.map((r) => r.round),
    [0, 1, 2],
  );
  assert.match(e.asked[1].prompt, /did not pass the checks/);
  assert.match(e.asked[1].prompt, /SKILL.md must start with a --- line/, "the validator error is fed back");
  assert.equal(outcome.status, "gave-up");
  assert.ok(outcome.status === "gave-up" && outcome.attempts === 3);
  assert.equal(e.confirms.length, 0);
  assert.equal(existsSync(e.stagingBase), false, "nothing staged after giving up");
});

test("validator failure then a valid repair: the install goes on", async () => {
  const e = env();
  const files = CLEAN();
  const bad: SkillFile[] = [{ path: "SKILL.md", text: "# no frontmatter here\n" }];
  const outcome = await runInstall(
    { ref },
    depsFor(e, fetchedFrom(files), { askModel: scripted(e, [submitted(bad), submitted(files)]) }),
  );

  assert.equal(outcome.status, "promoted");
  assert.equal(e.asked.length, 2);
});

test("a reply that was never submitted counts as a failed round", async () => {
  const e = env();
  const files = CLEAN();
  const outcome = await runInstall(
    { ref },
    depsFor(e, fetchedFrom(files), { askModel: scripted(e, [{ kind: "silent" }, submitted(files)]) }),
  );

  assert.equal(outcome.status, "promoted");
  assert.match(e.asked[1].prompt, new RegExp(`the turn ended without a ${SUBMIT_TOOL} call`));
});

test("a model output with a path escape is rejected and nothing is written", async () => {
  const e = env();
  const files = CLEAN();
  const escape: SkillFile[] = [...files, { path: "../escape.md", text: "outside the folder\n" }];
  const outcome = await runInstall(
    { ref },
    depsFor(e, fetchedFrom(files), { askModel: scripted(e, [submitted(escape), submitted(escape), submitted(escape)]) }),
  );

  assert.equal(outcome.status, "gave-up");
  assert.ok(outcome.status === "gave-up" && outcome.errors.some((x) => x.includes("unsafe path")));
  assert.equal(existsSync(join(e.root, "escape.md")), false);
  assert.equal(existsSync(e.stagingBase), false);
  assert.equal(e.confirms.length, 0);
});

test("an aborted run stops at once", async () => {
  const e = env();
  const outcome = await runInstall({ ref }, depsFor(e, fetchedFrom(CLEAN()), { askModel: async () => ({ kind: "aborted" }) }));
  assert.equal(outcome.status, "aborted");
  assert.equal(e.confirms.length, 0);
});

test("a fetch error is reported, not thrown", async () => {
  const e = env();
  const outcome = await runInstall(
    { ref },
    depsFor(e, fetchedFrom(CLEAN()), {
      fetchSkill: async () => {
        throw new Error("not found: https://api.github.com/repos/acme/skills/commits/main");
      },
    }),
  );
  assert.equal(outcome.status, "failed");
  assert.match(describeOutcome(outcome), /Install failed: not found/);
});

test("a folder that cannot be named is refused before any model call", async () => {
  const e = env();
  const outcome = await runInstall({ ref }, depsFor(e, fetchedFrom(CLEAN(), "skills/___")));
  assert.equal(outcome.status, "failed");
  assert.equal(e.asked.length, 0);
});

// ---------- catalog_search output bound

function hit(i: number): SearchHit {
  const entry: SkillEntry = {
    id: `acme/skills#skills/s${i}/SKILL.md`,
    name: `skill-${i}`,
    description: "A very long description that keeps going. ".repeat(40),
    sourceRepo: "acme/skills",
    path: `skills/s${i}/SKILL.md`,
    ref: "main",
    stars: 10,
    updatedAt: "2026-11-01T00:00:00Z",
    harnessHints: [],
    origin: "curated",
  };
  return { entry, score: 1, reasons: [] };
}

test("catalog_search text: at most 8 hits, each at most 160 characters", () => {
  const hits = Array.from({ length: 50 }, (_, i) => hit(i));
  const text = catalogSearchText("skill", "description", skillSearchLines(hits), 50);
  const lines = text.split("\n");
  assert.ok(lines.length <= 9, `header plus 8 lines, got ${lines.length}`);
  for (const line of lines) assert.ok(line.length <= 160, `line too long (${line.length})`);
  assert.ok(text.length < 1500, `total ${text.length} characters`);
  assert.match(lines[0], /showing 8/);
});

test("catalog_search text: a limit is clamped to 1..8", () => {
  assert.equal(clampLimit(100), 8);
  assert.equal(clampLimit(0), 1);
  assert.equal(clampLimit(undefined), 5);
  assert.equal(clampLimit(3.7), 3);
  const lines = Array.from({ length: 9 }, (_, i) => `hit ${i}`);
  assert.equal(catalogSearchText("mcp", "x", lines, 0).split("\n").length, 2, "one hit, one header");
});

test("catalog_search text: no match says so in one line", () => {
  const text = catalogSearchText("skill", "nothing", [], 5);
  assert.equal(text.split("\n").length, 1);
  assert.match(text, /No skill match/);
});

test("mcp lines carry the kind and stay short", () => {
  const ranked = [
    {
      name: "io.example/server",
      kind: "npm",
      description: "x".repeat(900),
    },
  ] as unknown as RankedServer[];
  const [line] = mcpSearchLines(ranked);
  assert.ok(line.length <= 160);
  assert.match(line, /mcp npm/);
});

// ---------- /mcp-add merge

function memoryIO(initial: Record<string, string> = {}): McpFileIO & { files: Map<string, string> } {
  const files = new Map(Object.entries(initial));
  return {
    files,
    read: (file) => files.get(file),
    write: (file, text) => {
      files.set(file, text);
    },
  };
}

const EXISTING = `${JSON.stringify(
  {
    mcpServers: {
      alpha: { command: "npx", args: ["-y", "alpha"] },
      "beta-srv": { url: "https://example.com/mcp", headers: { Authorization: "Bearer ${BETA_TOKEN}" } },
    },
    other: { keep: true },
  },
  null,
  2,
)}\n`;

test("/mcp-add merges one entry without clobbering, and keeps a .bak", () => {
  const file = "/agent/mcp.json";
  const io = memoryIO({ [file]: EXISTING });
  const result = addMcpServer(io, file, "gamma_one", { command: "uvx", args: ["gamma"], description: "Gamma" });

  assert.equal(result.backup, `${file}.bak`);
  assert.equal(io.files.get(`${file}.bak`), EXISTING, "the .bak is the exact previous text");
  const next = JSON.parse(io.files.get(file) ?? "{}");
  assert.deepEqual(Object.keys(next.mcpServers), ["alpha", "beta-srv", "gamma_one"]);
  assert.deepEqual(next.mcpServers.alpha, { command: "npx", args: ["-y", "alpha"] });
  assert.deepEqual(next.mcpServers["beta-srv"], { url: "https://example.com/mcp", headers: { Authorization: "Bearer ${BETA_TOKEN}" } });
  assert.deepEqual(next.other, { keep: true });
  assert.equal(result.servers, 3);
});

test("/mcp-add refuses an existing name, including one that differs only in - and _", () => {
  const file = "/agent/mcp.json";
  const io = memoryIO({ [file]: EXISTING });
  assert.throws(() => addMcpServer(io, file, "alpha", { command: "x" }), /already has server alpha/);
  assert.throws(() => addMcpServer(io, file, "beta_srv", { command: "x" }), /already has server beta-srv/);
  assert.equal(io.files.get(file), EXISTING, "file unchanged");
  assert.equal(io.files.has(`${file}.bak`), false, "no backup written for a refused add");
});

test("/mcp-add refuses a file that is not a JSON object and leaves it alone", () => {
  const file = "/agent/mcp.json";
  const io = memoryIO({ [file]: "{ not json" });
  assert.throws(() => addMcpServer(io, file, "x", { command: "y" }), /not valid JSON/);
  assert.equal(io.files.get(file), "{ not json");
});

test("/mcp-add creates the file when there is none, with no .bak", () => {
  const io = memoryIO();
  const result = addMcpServer(io, "/agent/mcp.json", "solo", { url: "https://h.example/mcp" });
  assert.equal(result.backup, undefined);
  assert.deepEqual(JSON.parse(io.files.get("/agent/mcp.json") ?? "{}"), { mcpServers: { solo: { url: "https://h.example/mcp" } } });
  assert.equal(io.files.has("/agent/mcp.json.bak"), false);
});

test("/mcp-add rejects names Pi would not accept", () => {
  const io = memoryIO();
  assert.throws(() => addMcpServer(io, "/agent/mcp.json", "bad name", { command: "x" }), /letters, digits/);
});

test("/mcp-add on disk: the previous file is copied to .bak", () => {
  const dir = mkdtempSync(join(tmpdir(), "discover-mcp-"));
  const file = join(dir, "mcp.json");
  writeFileSync(file, EXISTING);
  const disk: McpFileIO = {
    read: (f) => (existsSync(f) ? readFileSync(f, "utf8") : undefined),
    write: (f, text) => {
      mkdirSync(dir, { recursive: true });
      writeFileSync(f, text);
    },
  };
  addMcpServer(disk, file, "disk_one", { command: "npx", args: ["-y", "disk"] });
  assert.equal(readFileSync(`${file}.bak`, "utf8"), EXISTING);
  assert.ok(JSON.parse(readFileSync(file, "utf8")).mcpServers.disk_one);
});

test("the /mcp-add preview lists placeholders and never asks for a value", () => {
  const text = mcpAddPreview(
    {
      name: "acme",
      kind: "remote",
      server: { url: "https://acme.example/mcp", headers: { Authorization: "Bearer ${ACME_TOKEN}" } },
      required: [{ name: "ACME_TOKEN", placeholder: "${ACME_TOKEN}", required: true, secret: true, source: "header" }],
      optional: [],
      risks: ["sends every tool call to acme.example"],
    },
    "/agent/mcp.json",
  );
  assert.match(text, /ACME_TOKEN \(secret\)/);
  assert.match(text, /\$\{ACME_TOKEN\}/);
  assert.match(text, /never asked for or written/);
  assert.match(text, /\.bak/);
});

// ---------- argument and status helpers

test("skill references: a number from the last list, or owner/repo/path@ref", () => {
  const last = [{ sourceRepo: "acme/skills", path: "skills/pdf/SKILL.md", ref: "main" }] as SkillEntry[];
  assert.deepEqual(parseSkillRef("1", last), { ok: true, ref: { repo: "acme/skills", path: "skills/pdf", ref: "main" } });
  assert.deepEqual(parseSkillRef("acme/skills/skills/pdf@v2", []), { ok: true, ref: { repo: "acme/skills", path: "skills/pdf", ref: "v2" } });
  assert.equal(parseSkillRef("2", last).ok, false);
  assert.equal(parseSkillRef("acme/skills/skills/pdf", []).ok, false, "a ref is required");
});

test("refresh and mcp-add arguments", () => {
  assert.deepEqual(parseRefreshArgs("--force pdf tools"), { force: true, query: "pdf tools" });
  assert.deepEqual(parseRefreshArgs(""), { force: false, query: "" });
  assert.deepEqual(parseMcpAddArgs("3 --project"), { ok: true, index: 3, project: true });
  assert.equal(parseMcpAddArgs("0").ok, false);
  assert.equal(parseMcpAddArgs("abc").ok, false);
});

test("index status: empty, fresh and stale", () => {
  const now = Date.parse("2026-11-22T12:00:00Z");
  assert.equal(indexStatus({ entries: [], repos: [], now, ttlMs: 7 * 86_400_000 }).empty, true);
  const fresh = indexStatus({
    entries: [{ sourceRepo: "a/b", fetchedAt: "2026-11-22T10:00:00Z" }],
    repos: [],
    now,
    ttlMs: 7 * 86_400_000,
  });
  assert.equal(fresh.stale, false);
  assert.match(fresh.text, /refreshed 2 hours ago/);
  const stale = indexStatus({
    entries: [{ sourceRepo: "a/b", fetchedAt: "2026-11-01T10:00:00Z" }],
    repos: [],
    now,
    ttlMs: 7 * 86_400_000,
  });
  assert.equal(stale.stale, true);
  assert.match(stale.text, /run \/skills-refresh/);
});

test("diff: changed lines only, with added and removed files named", () => {
  assert.deepEqual(lineDiff("a\nb\nc", "a\nB\nc"), ["- b", "+ B"]);
  const d = diffFiles(
    [
      { path: "SKILL.md", text: "x\n" },
      { path: "old.md", text: "gone\n" },
    ],
    [
      { path: "SKILL.md", text: "y\n" },
      { path: "new.md", text: "added\n" },
    ],
  );
  assert.match(d, /--- original SKILL\.md/);
  assert.match(d, /added new\.md/);
  assert.match(d, /removed old\.md/);
  assert.equal(diffFiles([{ path: "a", text: "1" }], [{ path: "a", text: "1" }]), "no changes");
});
