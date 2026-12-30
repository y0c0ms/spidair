// Writes an adapted skill to a staging folder, and promotes it into a skills folder when it is safe.
// Staging never touches the skills folder. Promotion re-checks the staged copy before it copies anything.
import { randomBytes } from "node:crypto";
import { lstat, mkdir, readdir, readFile, rename, rm, writeFile } from "node:fs/promises";
import { basename, dirname, join, resolve } from "node:path";
import { checkRelativePath, contentHash, decodeText, LIMITS, parseFrontmatter, totalBytes } from "./files.ts";
import type { SkillFile } from "./files.ts";
import { countByRule, scanFiles } from "./scan.ts";
import type { Finding, ScanOptions, Verdict } from "./scan.ts";

const PROVENANCE = "PROVENANCE.json";
const NAME = /^[a-z0-9-]{1,64}$/;

export interface SourceInfo {
  repo: string;
  path: string;
  ref: string;
  sha: string; // full commit SHA the files were read at
  committedAt: string;
  fetchedAt: string;
  license: { frontmatter?: string; files: string[] };
}

export interface Provenance {
  schema: 1;
  name: string;
  source: SourceInfo;
  scan: { verdict: Verdict; rules: Record<string, number>; findings: Finding[] };
  sourceHash: string; // hash of the files as fetched
  contentHash: string; // hash of the adapted files; PROVENANCE.json is not part of it
  stagedAt: string;
}

export interface StageInput {
  stagingRoot: string; // the caller's staging folder; the skill goes to <stagingRoot>/<folderName>
  folderName: string;
  files: readonly SkillFile[]; // adapted files
  original: readonly SkillFile[]; // files as fetched, hashed for provenance
  source: SourceInfo;
  scan?: ScanOptions;
  now?: () => Date;
}

export interface Staged {
  skillDir: string;
  written: string[];
  provenance: Provenance;
}

export type PromoteCode = "not-staged" | "invalid" | "blocked" | "hash-mismatch" | "exists";

export class PromoteError extends Error {
  code: PromoteCode;

  constructor(code: PromoteCode, message: string) {
    super(message);
    this.name = "PromoteError";
    this.code = code;
  }
}

// Writes the adapted files and PROVENANCE.json into a new folder. It refuses to reuse a folder that
// already exists, so a staged copy is never overwritten by accident.
export async function stageSkill(input: StageInput): Promise<Staged> {
  if (!NAME.test(input.folderName)) throw new Error(`folder name ${JSON.stringify(input.folderName)} is not a valid skill name`);
  for (const f of input.files) {
    const bad = checkRelativePath(f.path);
    if (bad) throw new Error(`unsafe path ${JSON.stringify(f.path)}: ${bad}`);
    if (f.path === PROVENANCE) throw new Error(`${PROVENANCE} is reserved`);
  }

  const root = resolve(input.stagingRoot);
  const dir = join(root, input.folderName);
  await mkdir(root, { recursive: true });
  await mkdir(dir).catch(() => {
    throw new Error(`${dir} already exists; remove the old staging folder first`);
  });

  const written: string[] = [];
  for (const f of input.files) {
    const target = join(dir, ...f.path.split("/"));
    await mkdir(dirname(target), { recursive: true });
    await writeFile(target, f.text, { encoding: "utf8", flag: "wx" });
    written.push(target);
  }

  const scan = scanFiles(input.files, input.scan);
  const provenance: Provenance = {
    schema: 1,
    name: input.folderName,
    source: input.source,
    scan: { verdict: scan.verdict, rules: countByRule(scan.findings), findings: scan.findings },
    sourceHash: contentHash(input.original),
    contentHash: contentHash(input.files),
    stagedAt: (input.now ?? (() => new Date()))().toISOString(),
  };
  const provPath = join(dir, PROVENANCE);
  await writeFile(provPath, `${JSON.stringify(provenance, null, 2)}\n`, "utf8");
  written.push(provPath);
  return { skillDir: dir, written, provenance };
}

// Reads every staged file except the root PROVENANCE.json. Symbolic links and binary files are refused.
async function readStaged(root: string): Promise<SkillFile[]> {
  const out: SkillFile[] = [];
  const walk = async (dir: string, rel: string): Promise<void> => {
    for (const entry of await readdir(dir, { withFileTypes: true })) {
      const relPath = rel === "" ? entry.name : `${rel}/${entry.name}`;
      if (relPath === PROVENANCE) continue;
      if (entry.isSymbolicLink()) throw new PromoteError("invalid", `symbolic link in staged skill: ${relPath}`);
      if (entry.isDirectory()) {
        await walk(join(dir, entry.name), relPath);
        continue;
      }
      if (!entry.isFile()) throw new PromoteError("invalid", `not a regular file: ${relPath}`);
      const bad = checkRelativePath(relPath);
      if (bad) throw new PromoteError("invalid", `unsafe path in staged skill: ${relPath}: ${bad}`);
      const text = decodeText(await readFile(join(dir, entry.name)));
      if (text === undefined) throw new PromoteError("invalid", `binary file in staged skill: ${relPath}`);
      out.push({ path: relPath, text });
    }
  };
  await walk(root, "");
  return out;
}

async function describeExisting(target: string): Promise<string> {
  try {
    const p = JSON.parse(await readFile(join(target, PROVENANCE), "utf8")) as Provenance;
    return ` (installed from ${p.source.repo} ${p.source.path} at ${p.source.sha.slice(0, 12)})`;
  } catch {
    return "";
  }
}

export interface PromoteOptions {
  overwrite?: boolean; // default false: an existing skill with the same name is never replaced
}

export interface Promoted {
  target: string;
  written: string[];
}

// Copies a staged skill into skillsDir. Refuses on a block verdict, on a changed content hash, when
// the scan of the staged files is now a block, and when the name is taken, unless overwrite is set.
export async function promote(skillDir: string, skillsDir: string, opts: PromoteOptions = {}): Promise<Promoted> {
  const dir = resolve(skillDir);
  const name = basename(dir);
  let prov: Provenance;
  try {
    prov = JSON.parse(await readFile(join(dir, PROVENANCE), "utf8")) as Provenance;
  } catch {
    throw new PromoteError("not-staged", `no readable ${PROVENANCE} in ${dir}`);
  }
  if (prov.schema !== 1 || prov.name !== name || !NAME.test(name)) {
    throw new PromoteError("invalid", "provenance does not match the staged folder");
  }
  if (typeof prov.contentHash !== "string" || !prov.scan) throw new PromoteError("invalid", `${PROVENANCE} is incomplete`);
  if (prov.scan.verdict === "block") throw new PromoteError("blocked", `scan verdict is block; ${name} is not promoted`);

  const files = await readStaged(dir);
  if (files.length > LIMITS.maxFiles || totalBytes(files) > LIMITS.maxTotalBytes) {
    throw new PromoteError("invalid", "staged skill is over the file or size limits");
  }
  if (contentHash(files) !== prov.contentHash) {
    throw new PromoteError("hash-mismatch", `staged files changed after staging: ${name}`);
  }
  const scan = scanFiles(files);
  if (scan.verdict === "block") {
    const first = scan.findings.find((f) => f.severity === "block");
    throw new PromoteError("blocked", `re-scan blocks ${name}: ${first?.rule ?? "block"} at ${first?.file}:${first?.line}`);
  }
  const skill = files.find((f) => f.path === "SKILL.md");
  const fm = skill ? parseFrontmatter(skill.text) : undefined;
  if (!fm?.ok || fm.fields.name?.value !== name) {
    throw new PromoteError("invalid", `SKILL.md name must equal the folder name ${name}`);
  }

  const root = resolve(skillsDir);
  const target = join(root, name);
  const existing = await lstat(target).catch(() => undefined);
  if (existing && !opts.overwrite) {
    throw new PromoteError("exists", `${name} already exists in ${root}${await describeExisting(target)}; pass overwrite to replace it`);
  }

  await mkdir(root, { recursive: true });
  const suffix = randomBytes(6).toString("hex");
  const tmp = join(root, `.${name}.tmp-${suffix}`);
  await mkdir(tmp);
  try {
    for (const f of files) {
      const p = join(tmp, ...f.path.split("/"));
      await mkdir(dirname(p), { recursive: true });
      await writeFile(p, f.text, { encoding: "utf8", flag: "wx" });
    }
    await writeFile(join(tmp, PROVENANCE), await readFile(join(dir, PROVENANCE)));
  } catch (e) {
    await rm(tmp, { recursive: true, force: true });
    throw e;
  }

  let backup: string | undefined;
  if (existing) {
    backup = join(root, `.${name}.old-${suffix}`);
    await rename(target, backup);
  }
  try {
    await rename(tmp, target);
  } catch (e) {
    if (backup) await rename(backup, target);
    await rm(tmp, { recursive: true, force: true });
    throw e;
  }
  if (backup) await rm(backup, { recursive: true, force: true });

  const written = [...files.map((f) => join(target, ...f.path.split("/"))), join(target, PROVENANCE)];
  return { target, written };
}
