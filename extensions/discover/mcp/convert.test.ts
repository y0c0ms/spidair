import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { convertEntry, serverNameFor } from "./convert.ts";
import { parsePage } from "./registry.ts";
import type { RegistryServerEntry, ServerDetail } from "./types.ts";

const PLACEHOLDER = /^(Bearer )?\$\{[A-Za-z_][A-Za-z0-9_]*\}$/;
const DESCRIPTION = "A test server with a description long enough for the filter.";

function entry(server: { name: string } & Partial<ServerDetail>): RegistryServerEntry {
  return { server: { version: "1.0.0", description: DESCRIPTION, ...server } };
}

// Finds one entry in a recorded registry fixture by its server name.
function recorded(file: string, name: string): RegistryServerEntry {
  const page = parsePage(JSON.parse(readFileSync(new URL(`./fixtures/${file}`, import.meta.url), "utf8")));
  const found = page.entries.find((e) => e.server.name === name);
  assert.ok(found, `fixture ${file} has ${name}`);
  return found;
}

test("serverNameFor keeps Pi-safe characters and joins the rest with dashes", () => {
  assert.equal(serverNameFor("ac.inference.sh/mcp"), "ac-inference-sh-mcp");
  assert.equal(serverNameFor("io.github.L337-org/docker-mcp-server"), "io-github-L337-org-docker-mcp-server");
  assert.equal(serverNameFor("@@@"), "server");
});

test("npm: pinned npx command, positional and named arguments, required secret placeholder only", () => {
  const r = convertEntry(
    entry({
      name: "acme.dev/mcp",
      description: "  Multi\n  line   description.  ",
      repository: { url: "https://github.com/acme/mcp" },
      packages: [
        {
          registryType: "npm",
          identifier: "@acme/mcp",
          version: "1.2.3",
          transport: { type: "stdio" },
          packageArguments: [
            { type: "positional", value: "serve" },
            { type: "named", name: "--port", value: "8080" },
          ],
          environmentVariables: [
            { name: "ACME_TOKEN", isRequired: true, isSecret: true, description: "API token" },
            { name: "ACME_REGION" },
          ],
        },
      ],
    }),
  );
  assert.equal(r.ok, true);
  if (!r.ok) return;
  const v = r.value;
  assert.equal(v.kind, "npm");
  assert.equal(v.name, "acme-dev-mcp");
  assert.deepEqual(v.server, {
    command: "npx",
    args: ["-y", "@acme/mcp@1.2.3", "serve", "--port", "8080"],
    env: { ACME_TOKEN: "${ACME_TOKEN}" },
    description: "Multi line description.",
  });
  assert.deepEqual(
    v.required.map((p) => [p.name, p.placeholder, p.secret]),
    [["ACME_TOKEN", "${ACME_TOKEN}", true]],
  );
  assert.deepEqual(
    v.optional.map((p) => [p.name, p.placeholder]),
    [["ACME_REGION", "${ACME_REGION}"]],
  );
  assert.ok(v.risks.some((x) => x.includes("npm package @acme/mcp@1.2.3")));
  assert.ok(v.risks.includes("needs secret ACME_TOKEN"));
});

test("npm without a version runs the bare package name", () => {
  const r = convertEntry(entry({ name: "x.y/z", packages: [{ registryType: "npm", identifier: "@acme/plain", transport: { type: "stdio" } }] }));
  assert.ok(r.ok);
  if (r.ok) assert.deepEqual(r.value.server, { command: "npx", args: ["-y", "@acme/plain"], description: DESCRIPTION });
});

test("pypi (real fixture): uvx command, required env placeholder, optional variables listed, unpinned risk", () => {
  const r = convertEntry(recorded("registry-search-docker.json", "io.github.artemdruzhininad-star/docker-wts-build"));
  assert.ok(r.ok);
  if (!r.ok) return;
  assert.equal(r.value.kind, "pypi");
  assert.deepEqual(r.value.server, {
    command: "uvx",
    args: ["docker-wts-build"],
    env: { DWTB_PROJECT_DIR: "${DWTB_PROJECT_DIR}" },
    description: "Schedule Docker builds via Windows Task Scheduler — survives VS Code terminal timeouts",
  });
  assert.deepEqual(r.value.required.map((p) => p.name), ["DWTB_PROJECT_DIR"]);
  assert.ok(r.value.optional.some((p) => p.name === "DWTB_COMPOSE_FILE"));
  assert.ok(r.value.risks.some((x) => x.includes("not pinned")));
});

test("pypi with runtime arguments keeps them before the package name", () => {
  const r = convertEntry(
    entry({
      name: "x.y/py",
      packages: [
        {
          registryType: "pypi",
          identifier: "py-tool",
          transport: { type: "stdio" },
          runtimeArguments: [{ type: "named", name: "--from", value: "py-tool==2.0" }],
        },
      ],
    }),
  );
  assert.ok(r.ok);
  if (r.ok) assert.deepEqual(r.value.server, { command: "uvx", args: ["--from", "py-tool==2.0", "py-tool"], description: DESCRIPTION });
});

test("oci: docker run with -i, --rm and a forwarded env name, value stays a placeholder", () => {
  const r = convertEntry(
    entry({
      name: "x.y/img",
      packages: [
        {
          registryType: "oci",
          identifier: "ghcr.io/acme/img:1.0.0",
          transport: { type: "stdio" },
          environmentVariables: [{ name: "IMG_KEY", isRequired: true, isSecret: true }],
        },
      ],
    }),
  );
  assert.ok(r.ok);
  if (!r.ok) return;
  assert.equal(r.value.kind, "oci");
  assert.deepEqual(r.value.server, {
    command: "docker",
    args: ["run", "-i", "--rm", "-e", "IMG_KEY", "ghcr.io/acme/img:1.0.0"],
    env: { IMG_KEY: "${IMG_KEY}" },
    description: DESCRIPTION,
  });
});

test("oci: registry runtime flags are not duplicated", () => {
  const r = convertEntry(
    entry({
      name: "x.y/flags",
      packages: [
        {
          registryType: "oci",
          identifier: "ghcr.io/acme/flags:1",
          transport: { type: "stdio" },
          runtimeArguments: [
            { type: "named", name: "--rm" },
            { type: "named", name: "-i" },
          ],
        },
      ],
    }),
  );
  assert.ok(r.ok);
  if (r.ok) assert.deepEqual(r.value.server, { command: "docker", args: ["run", "--rm", "-i", "ghcr.io/acme/flags:1"], description: DESCRIPTION });
});

test("oci with a streamable-http transport needs a server started elsewhere (real fixture)", () => {
  const r = convertEntry(recorded("registry-search-docker.json", "com.xenmcp/docker-agent"));
  assert.equal(r.ok, false);
  if (!r.ok) assert.match(r.reason, /needs a server started elsewhere/);
});

test("remote: required Authorization header becomes Bearer placeholder, optional header is only listed", () => {
  const r = convertEntry(
    entry({
      name: "acme.dev/mcp",
      remotes: [
        {
          type: "streamable-http",
          url: "https://mcp.acme.dev/mcp",
          headers: [
            { name: "Authorization", isRequired: true, isSecret: true },
            { name: "X-Region", description: "region" },
          ],
        },
      ],
    }),
  );
  assert.ok(r.ok);
  if (!r.ok) return;
  assert.equal(r.value.kind, "remote");
  assert.deepEqual(r.value.server, {
    url: "https://mcp.acme.dev/mcp",
    headers: { Authorization: "Bearer ${ACME_DEV_MCP_AUTHORIZATION}" },
    description: DESCRIPTION,
  });
  assert.deepEqual(r.value.required.map((p) => p.name), ["ACME_DEV_MCP_AUTHORIZATION"]);
  assert.deepEqual(r.value.optional.map((p) => p.name), ["ACME_DEV_MCP_X_REGION"]);
  assert.ok(r.value.risks.some((x) => x.includes("mcp.acme.dev")));
});

test("remote with only SSE is refused: Pi accepts streamable HTTP only (real fixture)", () => {
  const r = convertEntry(recorded("registry-search-docker.json", "io.github.Evozim/dockerfile-credential-mcp"));
  assert.equal(r.ok, false);
  if (!r.ok) assert.match(r.reason, /sse remote is not supported/);
});

test("prefer remote tries the remote before the package", () => {
  const both = entry({
    name: "x.y/both",
    packages: [{ registryType: "npm", identifier: "both-npm", version: "1.0.0", transport: { type: "stdio" } }],
    remotes: [{ type: "streamable-http", url: "https://both.example/mcp" }],
  });
  const pkg = convertEntry(both);
  const remote = convertEntry(both, { prefer: "remote" });
  assert.ok(pkg.ok && pkg.value.kind === "npm");
  assert.ok(remote.ok && remote.value.kind === "remote");
});

test("an mcpb bundle alone is not converted", () => {
  const r = convertEntry(entry({ name: "x.y/bundle", packages: [{ registryType: "mcpb", identifier: "https://x/y.mcpb", transport: { type: "stdio" } }] }));
  assert.equal(r.ok, false);
  if (!r.ok) assert.match(r.reason, /mcpb packages are not converted/);
});

test("an entry with no packages or remotes is refused", () => {
  const r = convertEntry(entry({ name: "x.y/none" }));
  assert.equal(r.ok, false);
  if (!r.ok) assert.match(r.reason, /no packages or remotes/);
});

test("an invalid variable name is refused rather than written", () => {
  const r = convertEntry(
    entry({ name: "x.y/bad", packages: [{ registryType: "npm", identifier: "bad", transport: { type: "stdio" }, environmentVariables: [{ name: "BAD-NAME", isRequired: true }] }] }),
  );
  assert.equal(r.ok, false);
  if (!r.ok) assert.match(r.reason, /not a valid shell name/);
});

test("a template argument is refused, a required argument with no value is refused", () => {
  const template = convertEntry(
    entry({ name: "x.y/t", packages: [{ registryType: "npm", identifier: "t", transport: { type: "stdio" }, packageArguments: [{ type: "positional", value: "<PATH>" }] }] }),
  );
  assert.equal(template.ok, false);
  if (!template.ok) assert.match(template.reason, /template/);

  const missing = convertEntry(
    entry({ name: "x.y/m", packages: [{ registryType: "npm", identifier: "m", transport: { type: "stdio" }, packageArguments: [{ type: "positional", isRequired: true, name: "root" }] }] }),
  );
  assert.equal(missing.ok, false);
  if (!missing.ok) assert.match(missing.reason, /required argument has no value: root/);
});

test("every converted fixture entry holds only placeholders for secrets, never a literal value", () => {
  const pages = ["registry-latest-page1.json", "registry-latest-page2.json", "registry-search-docker.json"];
  let converted = 0;
  for (const file of pages) {
    const page = parsePage(JSON.parse(readFileSync(new URL(`./fixtures/${file}`, import.meta.url), "utf8")));
    for (const e of page.entries) {
      const r = convertEntry(e);
      if (!r.ok) continue;
      converted++;
      const s = r.value.server;
      for (const v of Object.values("env" in s && s.env ? s.env : {})) assert.match(v, PLACEHOLDER, e.server.name);
      for (const v of Object.values("headers" in s && s.headers ? s.headers : {})) assert.match(v, PLACEHOLDER, e.server.name);
      for (const p of [...r.value.required, ...r.value.optional]) assert.match(p.placeholder, PLACEHOLDER, e.server.name);
    }
  }
  assert.ok(converted > 100, `converted ${converted}`);
});
