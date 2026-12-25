import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer, type AddressInfo } from "node:http";
import { FetchError, fetchSkill } from "./fetch.ts";
import type { SkillRef } from "./fetch.ts";
import { loadText } from "./test-util.ts";

// Loopback GitHub. The recorded commit and tree responses are served as they were captured.
// The one file body that is not recorded (LICENSE.txt) is a synthetic placeholder.
const SHA = "e4bb5d960d87126ff3b3a8af1a104b7db67560ba";
const REF: SkillRef = { repo: "anthropics/skills", path: "skills/brand-guidelines", ref: "main" };

interface Reply {
  status?: number;
  headers?: Record<string, string>;
  body?: string | Uint8Array;
}

async function serve(route: (url: string) => Reply | undefined) {
  const hits: string[] = [];
  const server = createServer((req, res) => {
    const url = req.url ?? "";
    hits.push(url);
    const r = route(url);
    if (!r) {
      res.statusCode = 404;
      res.end("not found");
      return;
    }
    res.statusCode = r.status ?? 200;
    for (const [k, v] of Object.entries(r.headers ?? {})) res.setHeader(k, v);
    res.end(r.body ?? "");
  });
  const listening = Promise.withResolvers<void>();
  server.listen(0, "127.0.0.1", () => listening.resolve());
  await listening.promise;
  const { port } = server.address() as AddressInfo;
  return {
    base: `http://127.0.0.1:${port}`,
    hits,
    close: () => {
      const closed = Promise.withResolvers<void>();
      server.close(() => closed.resolve());
      return closed.promise;
    },
  };
}

const commitJson = loadText("github/commit-anthropics-skills-main.json");
const treeJson = loadText("github/tree-anthropics-skills.json");
const brandSkill = loadText("github/raw-brand-guidelines-SKILL.md");

function treeOf(entries: Array<{ path: string; size?: number; mode?: string; type?: string }>, truncated = false) {
  return JSON.stringify({
    sha: SHA,
    truncated,
    tree: entries.map((e) => ({ type: "blob", mode: "100644", size: 1, ...e })),
  });
}

function commitReply(sha: string = SHA): Reply {
  return { body: JSON.stringify({ sha, commit: { committer: { date: "2026-11-16T14:22:47Z" } } }) };
}

test("recorded GitHub responses: ref is pinned to the SHA and only the skill folder is read", async () => {
  const srv = await serve((url) => {
    if (url === "/repos/anthropics/skills/commits/main") return { body: commitJson };
    if (url === `/repos/anthropics/skills/git/trees/${SHA}?recursive=1`) return { body: treeJson };
    if (url === `/anthropics/skills/${SHA}/skills/brand-guidelines/SKILL.md`) return { body: brandSkill };
    if (url === `/anthropics/skills/${SHA}/skills/brand-guidelines/LICENSE.txt`) return { body: "synthetic license body" };
    return undefined;
  });
  try {
    const got = await fetchSkill(REF, {
      apiBase: srv.base,
      rawBase: srv.base,
      now: () => new Date("2026-11-22T10:00:00Z"),
    });
    assert.equal(got.sha, SHA);
    assert.equal(got.committedAt, "2026-11-16T14:22:47Z");
    assert.equal(got.fetchedAt, "2026-11-22T10:00:00.000Z");
    assert.deepEqual(
      got.files.map((f) => f.path),
      ["LICENSE.txt", "SKILL.md"],
    );
    assert.equal(got.files.find((f) => f.path === "SKILL.md")?.text, brandSkill);
    assert.equal(got.license.frontmatter, "Complete terms in LICENSE.txt");
    assert.deepEqual(got.license.files, ["LICENSE.txt"]);
    assert.deepEqual(got.skipped, []);
    assert.equal(
      srv.hits.some((u) => u.includes("/main/") || u.includes("/main?")),
      false,
      "raw files must be read at the SHA, never at the branch name",
    );
    assert.equal(
      srv.hits.some((u) => u.includes("skills/pdf") || u.includes("skills/docx")),
      false,
      "sibling skill folders must not be read",
    );
  } finally {
    await srv.close();
  }
});

test("binary extensions, binary content and symlinks are skipped with a reason", async () => {
  const srv = await serve((url) => {
    if (url === "/repos/o/r/commits/main") return commitReply();
    if (url === `/repos/o/r/git/trees/${SHA}?recursive=1`) {
      return {
        body: treeOf([
          { path: "skills/x/SKILL.md", size: 20 },
          { path: "skills/x/logo.png", size: 10 },
          { path: "skills/x/data.dat", size: 5 },
          { path: "skills/x/link.md", size: 5, mode: "120000" },
          { path: "skills/x/sub", type: "tree" },
        ]),
      };
    }
    if (url === `/o/r/${SHA}/skills/x/SKILL.md`) return { body: "---\nname: x\n---\n" };
    if (url === `/o/r/${SHA}/skills/x/data.dat`) return { body: Buffer.from([0x61, 0x00, 0x62]) };
    return undefined;
  });
  try {
    const got = await fetchSkill({ repo: "o/r", path: "skills/x", ref: "main" }, { apiBase: srv.base, rawBase: srv.base });
    assert.deepEqual(
      got.files.map((f) => f.path),
      ["SKILL.md"],
    );
    assert.deepEqual(got.skipped, [
      { path: "data.dat", reason: "binary content" },
      { path: "link.md", reason: "symlink" },
      { path: "logo.png", reason: "binary extension" },
    ]);
    assert.equal(
      srv.hits.some((u) => u.includes("logo.png") || u.includes("link.md")),
      false,
      "skipped files must not be downloaded",
    );
  } finally {
    await srv.close();
  }
});

function folderOf(count: number): { entries: Array<{ path: string; size: number }>; bodies: Map<string, string> } {
  const entries = [{ path: "skills/many/SKILL.md", size: 10 }];
  const bodies = new Map<string, string>([[`/o/r/${SHA}/skills/many/SKILL.md`, "---\nname: many\n---\n"]]);
  for (let i = 1; i < count; i++) {
    entries.push({ path: `skills/many/f${i}.md`, size: 10 });
    bodies.set(`/o/r/${SHA}/skills/many/f${i}.md`, "text\n");
  }
  return { entries, bodies };
}

test("exactly 40 files is allowed, 41 is refused before any download", async () => {
  const ok = folderOf(40);
  const okSrv = await serve((url) => {
    if (url === "/repos/o/r/commits/main") return commitReply();
    if (url === `/repos/o/r/git/trees/${SHA}?recursive=1`) return { body: treeOf(ok.entries) };
    return ok.bodies.get(url) ? { body: ok.bodies.get(url) } : undefined;
  });
  try {
    const got = await fetchSkill({ repo: "o/r", path: "skills/many", ref: "main" }, { apiBase: okSrv.base, rawBase: okSrv.base });
    assert.equal(got.files.length, 40);
  } finally {
    await okSrv.close();
  }

  const big = folderOf(41);
  const srv = await serve((url) => {
    if (url === "/repos/o/r/commits/main") return commitReply();
    if (url === `/repos/o/r/git/trees/${SHA}?recursive=1`) return { body: treeOf(big.entries) };
    return undefined;
  });
  try {
    await assert.rejects(
      fetchSkill({ repo: "o/r", path: "skills/many", ref: "main" }, { apiBase: srv.base, rawBase: srv.base }),
      (e: unknown) => e instanceof FetchError && e.code === "limit" && /41 files/.test(e.message),
    );
    assert.equal(
      srv.hits.some((u) => u.startsWith(`/o/r/${SHA}/`)),
      false,
      "no file is downloaded when the count is over the limit",
    );
  } finally {
    await srv.close();
  }
});

test("a folder whose declared size is over 500 KB is refused before any download", async () => {
  const srv = await serve((url) => {
    if (url === "/repos/o/r/commits/main") return commitReply();
    if (url === `/repos/o/r/git/trees/${SHA}?recursive=1`) {
      return { body: treeOf([{ path: "skills/big/SKILL.md", size: 300 * 1024 }, { path: "skills/big/a.md", size: 250 * 1024 }]) };
    }
    return undefined;
  });
  try {
    await assert.rejects(
      fetchSkill({ repo: "o/r", path: "skills/big", ref: "main" }, { apiBase: srv.base, rawBase: srv.base }),
      (e: unknown) => e instanceof FetchError && e.code === "limit",
    );
    assert.equal(srv.hits.filter((u) => u.startsWith(`/o/r/${SHA}/`)).length, 0);
  } finally {
    await srv.close();
  }
});

test("a file that is larger than declared is caught while downloading", async () => {
  const srv = await serve((url) => {
    if (url === "/repos/o/r/commits/main") return commitReply();
    if (url === `/repos/o/r/git/trees/${SHA}?recursive=1`) return { body: treeOf([{ path: "skills/liar/SKILL.md", size: 10 }]) };
    if (url === `/o/r/${SHA}/skills/liar/SKILL.md`) return { body: "x".repeat(600 * 1024) };
    return undefined;
  });
  try {
    await assert.rejects(
      fetchSkill({ repo: "o/r", path: "skills/liar", ref: "main" }, { apiBase: srv.base, rawBase: srv.base }),
      (e: unknown) => e instanceof FetchError && e.code === "limit",
    );
  } finally {
    await srv.close();
  }
});

test("missing SKILL.md, a 404 ref and a truncated tree are refused with a clear code", async () => {
  const noSkill = await serve((url) => {
    if (url === "/repos/o/r/commits/main") return commitReply();
    if (url === `/repos/o/r/git/trees/${SHA}?recursive=1`) return { body: treeOf([{ path: "skills/x/README.md" }]) };
    return undefined;
  });
  try {
    await assert.rejects(
      fetchSkill({ repo: "o/r", path: "skills/x", ref: "main" }, { apiBase: noSkill.base, rawBase: noSkill.base }),
      (e: unknown) => e instanceof FetchError && e.code === "not-found",
    );
  } finally {
    await noSkill.close();
  }

  const unknownRef = await serve(() => undefined);
  try {
    await assert.rejects(
      fetchSkill({ repo: "o/r", path: "skills/x", ref: "nope" }, { apiBase: unknownRef.base, rawBase: unknownRef.base }),
      (e: unknown) => e instanceof FetchError && e.code === "not-found",
    );
  } finally {
    await unknownRef.close();
  }

  const truncated = await serve((url) => {
    if (url === "/repos/o/r/commits/main") return commitReply();
    if (url === `/repos/o/r/git/trees/${SHA}?recursive=1`) return { body: treeOf([], true) };
    return undefined;
  });
  try {
    await assert.rejects(
      fetchSkill({ repo: "o/r", path: "skills/x", ref: "main" }, { apiBase: truncated.base, rawBase: truncated.base }),
      (e: unknown) => e instanceof FetchError && e.code === "tree",
    );
  } finally {
    await truncated.close();
  }
});

test("a rate-limited API reply says when the limit resets", async () => {
  const srv = await serve(() => ({
    status: 403,
    headers: { "x-ratelimit-remaining": "0", "x-ratelimit-reset": "1795372614" },
    body: "{}",
  }));
  try {
    await assert.rejects(
      fetchSkill({ repo: "o/r", path: "skills/x", ref: "main" }, { apiBase: srv.base, rawBase: srv.base }),
      (e: unknown) => e instanceof FetchError && e.code === "rate-limit" && /resets at 2026-11-/.test(e.message),
    );
  } finally {
    await srv.close();
  }
});

test("a ref that does not resolve to a 40-character SHA is refused", async () => {
  const srv = await serve((url) => (url === "/repos/o/r/commits/main" ? commitReply("main") : undefined));
  try {
    await assert.rejects(
      fetchSkill({ repo: "o/r", path: "skills/x", ref: "main" }, { apiBase: srv.base, rawBase: srv.base }),
      (e: unknown) => e instanceof FetchError && e.code === "invalid",
    );
  } finally {
    await srv.close();
  }
});

test("bad input is refused before any network call", async () => {
  const srv = await serve(() => ({ body: "{}" }));
  try {
    const bad: SkillRef[] = [
      { repo: "../etc", path: "skills/x", ref: "main" },
      { repo: "o/r", path: "../x", ref: "main" },
      { repo: "o/r", path: "/abs", ref: "main" },
      { repo: "o/r", path: "skills/x", ref: "-rf" },
    ];
    for (const ref of bad) {
      await assert.rejects(
        fetchSkill(ref, { apiBase: srv.base, rawBase: srv.base }),
        (e: unknown) => e instanceof FetchError && e.code === "invalid",
      );
    }
    assert.equal(srv.hits.length, 0);
  } finally {
    await srv.close();
  }
});
