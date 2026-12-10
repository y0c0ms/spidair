// Shapes of the official MCP registry (GET /v0/servers) and of the Pi mcp.json entries we produce.
// Field names follow the live responses kept in fixtures/ (captured 2026-11-22). Fields we never read are left out.

export interface KeyValueInput {
  name: string;
  description?: string;
  isRequired?: boolean;
  isSecret?: boolean;
  format?: string;
  default?: string;
  value?: string;
}

// A runtime or package argument. `type` is "named" (a flag, `name`) or "positional" (`value`).
export interface RegistryArgument {
  type: string;
  name?: string;
  value?: string;
  default?: string;
  description?: string;
  isRequired?: boolean;
  isRepeated?: boolean;
  isSecret?: boolean;
}

export interface RegistryTransport {
  type: string;
  url?: string;
  headers?: KeyValueInput[];
}

// `registryType` seen live: "npm", "pypi", "oci" (container image) and "mcpb" (downloadable bundle).
// `runtimeHint` seen live: "npx", "uvx", "docker", "python".
export interface RegistryPackage {
  registryType: string;
  registryBaseUrl?: string;
  identifier: string;
  version?: string;
  fileSha256?: string;
  runtimeHint?: string;
  transport: RegistryTransport;
  runtimeArguments?: RegistryArgument[];
  packageArguments?: RegistryArgument[];
  environmentVariables?: KeyValueInput[];
}

// `type` seen live: "streamable-http" and "sse". Pi accepts only streamable HTTP.
export interface RegistryRemote {
  type: string;
  url: string;
  headers?: KeyValueInput[];
}

export interface RegistryRepository {
  url: string;
  source?: string;
  id?: string;
  subfolder?: string;
}

export interface ServerDetail {
  $schema?: string;
  name: string;
  title?: string;
  description: string;
  version: string;
  websiteUrl?: string;
  repository?: RegistryRepository;
  packages?: RegistryPackage[];
  remotes?: RegistryRemote[];
}

// Registry-written metadata. `status` is "active" for every live entry checked.
export interface OfficialMeta {
  status?: string;
  publishedAt?: string;
  updatedAt?: string;
  isLatest?: boolean;
}

export interface RegistryServerEntry {
  server: ServerDetail;
  _meta?: {
    "io.modelcontextprotocol.registry/official"?: OfficialMeta;
    "io.modelcontextprotocol.registry/publisher-provided"?: Record<string, unknown>;
  };
}

// One page: `{ servers: [...], metadata: { nextCursor, count } }`. `nextCursor` is absent on the last page.
export interface RegistryPage {
  servers: RegistryServerEntry[];
  metadata: { nextCursor?: string; count?: number };
}

// Pi 1.6.0 mcp.json server entries (see node_modules/@earendil-works/pi-coding-agent/docs/mcp.md).
// A stdio server has `command`. A remote server has `url`. Both may carry `description`.
export interface PiStdioServer {
  command: string;
  args?: string[];
  env?: Record<string, string>;
  description?: string;
}

export interface PiRemoteServer {
  url: string;
  headers?: Record<string, string>;
  description?: string;
}

export type PiServer = PiStdioServer | PiRemoteServer;

// An environment variable or header the owner must fill in. `placeholder` is the value written in the entry.
export interface EnvPlaceholder {
  name: string;
  placeholder: string;
  required: boolean;
  secret: boolean;
  description?: string;
  source: "env" | "header";
}

export type InstallKind = "npm" | "pypi" | "oci" | "remote";

export interface ConvertedServer {
  name: string;
  kind: InstallKind;
  server: PiServer;
  required: EnvPlaceholder[];
  optional: EnvPlaceholder[];
  risks: string[];
}

export interface RankedServer {
  name: string;
  title?: string;
  description: string;
  version: string;
  repository?: string;
  kind: InstallKind;
  score: number;
  reasons: string[];
  risks: string[];
  entry: RegistryServerEntry;
}

export interface RejectedServer {
  name: string;
  reason: string;
}

export interface RankResult {
  ranked: RankedServer[];
  rejected: RejectedServer[];
  starLookups: number;
  starErrors: string[];
}

export interface McpConfig {
  registryUrl: string;
  pageSize: number;
  maxRequests: number;
  maxEntries: number;
  cacheTtlHours: number;
  timeoutMs: number;
  topN: number;
  requireRepository: boolean;
  starLookups: number;
}
