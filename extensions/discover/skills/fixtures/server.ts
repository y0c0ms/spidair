// Loopback HTTP server for tests. It serves captured fixtures, so no test touches the real network.
import { createServer, type IncomingMessage } from "node:http";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));

export function fixtureText(name: string): string {
  return readFileSync(join(here, name), "utf8");
}

export function fixtureJson(name: string): unknown {
  return JSON.parse(fixtureText(name));
}

export interface Request {
  path: string;
  query: URLSearchParams;
  headers: IncomingMessage["headers"];
}

export interface Reply {
  status?: number;
  headers?: Record<string, string>;
  type?: string;
  body: string;
}

// Returns undefined for an unknown route, which the server answers with 404.
export type Router = (req: Request) => Reply | undefined;

export interface FixtureServer {
  base: string;
  hits: string[];
  close: () => Promise<void>;
}

export function json(value: unknown, headers: Record<string, string> = {}): Reply {
  return { type: "application/json", headers, body: JSON.stringify(value) };
}

export async function startServer(router: Router): Promise<FixtureServer> {
  const hits: string[] = [];
  const server = createServer((req, res) => {
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    hits.push(`${req.method} ${url.pathname}${url.search}`);
    const reply = router({ path: url.pathname, query: url.searchParams, headers: req.headers }) ?? {
      status: 404,
      body: "not found",
    };
    res.writeHead(reply.status ?? 200, { "content-type": reply.type ?? "text/plain", ...reply.headers });
    res.end(reply.body);
  });
  const listening = Promise.withResolvers<void>();
  server.listen(0, "127.0.0.1", () => listening.resolve());
  await listening.promise;
  const addr = server.address();
  const port = addr !== null && typeof addr === "object" ? addr.port : 0;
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

// The raw SKILL.md fixture for a repo file, if we captured it.
export function rawFixtureName(repo: string, file: string): string | undefined {
  const dir = /^skills\/([^/]+)\/SKILL\.md$/.exec(file)?.[1];
  if (repo === "addyosmani/agent-skills" && dir) return `raw-addy-${dir}.md`;
  if (repo === "anthropics/skills" && dir) return `raw-anth-skills_${dir}.md`;
  if (repo === "anthropics/skills" && file === "template/SKILL.md") return "raw-anth-template.md";
  return undefined;
}

interface Tree {
  tree: { path: string; type: string }[];
}

// The captured tree, minus the SKILL.md files we did not capture. A full refresh then gets no 404s.
function servableTree(repo: string, captured: Tree): Tree {
  const tree = captured.tree.filter((item) => {
    if (!item.path.endsWith("SKILL.md")) return true;
    const name = rawFixtureName(repo, item.path);
    return name !== undefined && existsSync(join(here, name));
  });
  return { ...captured, tree };
}

// A GitHub-shaped router over the captured fixtures. Topic search returns the two curated repos only,
// unless `allTopics` is set, which returns all 30 captured items.
export function githubRouter(opts: { allTopics?: boolean } = {}): Router {
  return ({ path }) => {
    const limit = { "x-ratelimit-remaining": "50", "x-ratelimit-reset": "1795372614" };
    if (path === "/repos/addyosmani/agent-skills") return json(fixtureJson("addy-meta.json"), limit);
    if (path === "/repos/anthropics/skills") return json(fixtureJson("anth-meta.json"), limit);
    const tree = /^\/repos\/([^/]+\/[^/]+)\/git\/trees\/[^/]+$/.exec(path)?.[1];
    if (tree === "addyosmani/agent-skills") {
      return json(servableTree(tree, fixtureJson("addy-tree.json") as Tree), limit);
    }
    if (tree === "anthropics/skills") {
      return json(servableTree(tree, fixtureJson("anth-tree.json") as Tree), limit);
    }
    if (path === "/search/repositories") {
      const all = fixtureJson("topic-search.json") as { items: { full_name: string }[] };
      const items = opts.allTopics
        ? all.items
        : all.items.filter((i) => i.full_name === "addyosmani/agent-skills" || i.full_name === "anthropics/skills");
      return json({ total_count: items.length, incomplete_results: false, items }, { ...limit, "x-ratelimit-remaining": "9" });
    }
    const raw = /^\/raw\/([^/]+\/[^/]+)\/[^/]+\/(.+)$/.exec(path);
    if (raw) {
      const name = rawFixtureName(raw[1], decodeURIComponent(raw[2]));
      if (!name || !existsSync(join(here, name))) return undefined;
      return { type: "text/plain; charset=utf-8", body: fixtureText(name) };
    }
    if (path === "/api/v1/skills/search") {
      return json(fixtureJson("skillsmp-search.json"), {
        "x-ratelimit-minute-remaining": "9",
        "x-ratelimit-daily-remaining": "49",
        "x-ratelimit-daily-reset": "1795392000",
      });
    }
    return undefined;
  };
}
