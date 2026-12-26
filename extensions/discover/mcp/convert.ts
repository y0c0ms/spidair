// Turns one registry entry into a candidate Pi mcp.json server entry. Pure: writes no file and fills no secret.
// Required environment variables and headers become placeholders `${NAME}` that the owner fills in Pi's
// own config. Optional ones are listed but left out of the entry.
import type {
  ConvertedServer,
  EnvPlaceholder,
  InstallKind,
  KeyValueInput,
  PiServer,
  RegistryArgument,
  RegistryPackage,
  RegistryRemote,
  RegistryServerEntry,
} from "./types.ts";

export type ConvertResult = { ok: true; value: ConvertedServer } | { ok: false; reason: string };

export interface ConvertOptions {
  // "package" tries npm, pypi, oci and then remote. "remote" tries remote first. Default "package".
  prefer?: "package" | "remote";
}

const ENV_NAME = /^[A-Za-z_][A-Za-z0-9_]*$/;
const PACKAGE_KINDS = ["npm", "pypi", "oci"] as const;

// Pi server names: letters, digits, `_` and `-`. Other characters become `-`.
export function serverNameFor(registryName: string): string {
  const name = registryName.replace(/[^A-Za-z0-9_-]+/g, "-").replace(/^-+|-+$/g, "");
  return name === "" ? "server" : name;
}

// Upper snake case for placeholder names. `ac.inference.sh/mcp` plus `Authorization` gives `AC_INFERENCE_SH_MCP_AUTHORIZATION`.
function envPart(text: string): string {
  return text.replace(/[^A-Za-z0-9]+/g, "_").replace(/^_+|_+$/g, "").toUpperCase();
}

type Step<T> = { ok: true; value: T } | { ok: false; reason: string };

// Builds the argument list. A required argument without a value, or a value that is a template, cannot be filled here.
function buildArgs(args: RegistryArgument[] | undefined): Step<string[]> {
  const out: string[] = [];
  for (const arg of args ?? []) {
    const value = arg.value ?? arg.default;
    if (value !== undefined && /[<{]/.test(value)) return { ok: false, reason: `argument value is a template: ${value}` };
    if (arg.type === "named") {
      if (!arg.name) return { ok: false, reason: "named argument without a name" };
      out.push(arg.name);
      if (value !== undefined) out.push(value);
    } else if (value !== undefined) {
      out.push(value);
    } else if (arg.isRequired) {
      return { ok: false, reason: `required argument has no value: ${arg.name ?? "positional"}` };
    }
  }
  return { ok: true, value: out };
}

// Splits declared variables into the required and optional placeholders. A required header value is `Bearer ${NAME}` for Authorization.
function placeholdersFor(
  vars: KeyValueInput[],
  source: "env" | "header",
  serverName: string,
): Step<{ required: EnvPlaceholder[]; optional: EnvPlaceholder[]; env: Record<string, string>; headers: Record<string, string> }> {
  const required: EnvPlaceholder[] = [];
  const optional: EnvPlaceholder[] = [];
  const env: Record<string, string> = {};
  const headers: Record<string, string> = {};
  for (const v of vars) {
    const name = source === "env" ? v.name : `${envPart(serverName)}_${envPart(v.name)}`;
    if (!ENV_NAME.test(name)) return { ok: false, reason: `variable name is not a valid shell name: ${v.name}` };
    const placeholder = "${" + name + "}";
    const isRequired = v.isRequired === true;
    const row: EnvPlaceholder = {
      name,
      placeholder,
      required: isRequired,
      secret: v.isSecret === true,
      description: source === "header" ? `header ${v.name}: ${v.description ?? ""}`.trim() : v.description,
      source,
    };
    if (!isRequired) {
      optional.push(row);
      continue;
    }
    required.push(row);
    if (source === "env") env[name] = placeholder;
    else headers[v.name] = v.name.toLowerCase() === "authorization" ? `Bearer ${placeholder}` : placeholder;
  }
  return { ok: true, value: { required, optional, env, headers } };
}

function convertPackage(pkg: RegistryPackage, name: string, description: string, entry: RegistryServerEntry): Step<ConvertedServer> {
  const kind = PACKAGE_KINDS.find((k) => k === pkg.registryType);
  if (!kind) return { ok: false, reason: `${pkg.registryType} packages are not converted` };
  if (pkg.transport.type !== "stdio") {
    return { ok: false, reason: `${kind} transport ${pkg.transport.type} needs a server started elsewhere` };
  }
  const vars = placeholdersFor(pkg.environmentVariables ?? [], "env", name);
  if (!vars.ok) return vars;
  const runtime = buildArgs(pkg.runtimeArguments);
  if (!runtime.ok) return runtime;
  const pkgArgs = buildArgs(pkg.packageArguments);
  if (!pkgArgs.ok) return pkgArgs;

  let command: string;
  let args: string[];
  const risks: string[] = [];
  if (kind === "npm") {
    command = "npx";
    const spec = pkg.version ? `${pkg.identifier}@${pkg.version}` : pkg.identifier;
    args = ["-y", ...runtime.value, spec, ...pkgArgs.value];
    risks.push(`runs npm package ${spec} on this machine with your user permissions`);
  } else if (kind === "pypi") {
    command = "uvx";
    args = [...runtime.value, pkg.identifier, ...pkgArgs.value];
    risks.push(`runs PyPI package ${pkg.identifier} on this machine with your user permissions`);
    risks.push("PyPI version is not pinned: uvx resolves the newest release on each start");
  } else {
    command = "docker";
    // Flags are added only when the registry runtime arguments do not already give them.
    const flags = new Set(runtime.value);
    args = ["run"];
    if (!flags.has("-i") && !flags.has("--interactive")) args.push("-i");
    if (!flags.has("--rm")) args.push("--rm");
    for (const v of pkg.environmentVariables ?? []) args.push("-e", v.name);
    args.push(...runtime.value, pkg.identifier, ...pkgArgs.value);
    risks.push(`runs container image ${pkg.identifier}; it can reach the network and any mounted paths`);
  }

  const server: PiServer = { command, args };
  if (Object.keys(vars.value.env).length > 0) server.env = vars.value.env;
  return finish(name, kind, server, vars.value.required, vars.value.optional, risks, description, entry);
}

function convertRemote(remote: RegistryRemote, name: string, description: string, entry: RegistryServerEntry): Step<ConvertedServer> {
  if (remote.type !== "streamable-http") {
    return { ok: false, reason: `${remote.type} remote is not supported by Pi (streamable-http only)` };
  }
  if (/[<{]/.test(remote.url)) return { ok: false, reason: `remote URL is a template: ${remote.url}` };
  const vars = placeholdersFor(remote.headers ?? [], "header", name);
  if (!vars.ok) return vars;
  let host: string;
  try {
    host = new URL(remote.url).host;
  } catch {
    return { ok: false, reason: `remote URL is not valid: ${remote.url}` };
  }
  const server: PiServer = { url: remote.url };
  if (Object.keys(vars.value.headers).length > 0) server.headers = vars.value.headers;
  const risks = [`sends every tool call and its arguments to ${host}; any token you configure goes there too`];
  return finish(name, "remote", server, vars.value.required, vars.value.optional, risks, description, entry);
}

function finish(
  name: string,
  kind: InstallKind,
  server: PiServer,
  required: EnvPlaceholder[],
  optional: EnvPlaceholder[],
  risks: string[],
  description: string,
  entry: RegistryServerEntry,
): Step<ConvertedServer> {
  if (description !== "") server.description = description;
  if (!entry.server.repository?.url) risks.push("no source repository in the registry entry: the code cannot be checked from here");
  for (const secret of required.filter((p) => p.secret)) risks.push(`needs secret ${secret.name}`);
  return { ok: true, value: { name, kind, server, required, optional, risks } };
}

// Picks the first usable install option. The reason lists why each option was skipped.
export function convertEntry(entry: RegistryServerEntry, opts: ConvertOptions = {}): ConvertResult {
  const name = serverNameFor(entry.server.name);
  const description = (entry.server.description ?? "").replace(/\s+/g, " ").trim().slice(0, 200);
  const packages = entry.server.packages ?? [];
  const remotes = entry.server.remotes ?? [];
  const reasons: string[] = [];

  const tryPackages = (): ConvertedServer | undefined => {
    // npm, then pypi, then oci. Other registry types go last and only add a reason.
    const rankOf = (p: RegistryPackage): number => {
      const i = PACKAGE_KINDS.findIndex((k) => k === p.registryType);
      return i < 0 ? PACKAGE_KINDS.length : i;
    };
    for (const pkg of [...packages].sort((a, b) => rankOf(a) - rankOf(b))) {
      const r = convertPackage(pkg, name, description, entry);
      if (r.ok) return r.value;
      reasons.push(r.reason);
    }
    return undefined;
  };
  const tryRemotes = (): ConvertedServer | undefined => {
    for (const remote of remotes) {
      const r = convertRemote(remote, name, description, entry);
      if (r.ok) return r.value;
      reasons.push(r.reason);
    }
    return undefined;
  };

  const order = opts.prefer === "remote" ? [tryRemotes, tryPackages] : [tryPackages, tryRemotes];
  for (const attempt of order) {
    const value = attempt();
    if (value) return { ok: true, value };
  }
  if (packages.length === 0 && remotes.length === 0) return { ok: false, reason: "no packages or remotes in the registry entry" };
  return { ok: false, reason: `no usable install route: ${reasons.join("; ")}` };
}
