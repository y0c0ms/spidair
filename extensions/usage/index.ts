// /usage command: displays live quota & balance for connected providers only.
// Unconnected providers are completely omitted. Heavy fetch/format modules are lazy-loaded on command invocation.
import type { ExtensionAPI, ExtensionCommandContext } from "@earendil-works/pi-coding-agent";
import type { FetchLike } from "./providers.ts";

export interface UsageOptions {
  authPath?: string;
  env?: Record<string, string | undefined>;
  fetchImpl?: FetchLike;
}

export function install(pi: ExtensionAPI, opts: UsageOptions = {}): void {
  pi.registerCommand("usage", {
    description: "Show usage quotas and balances for connected providers (Anthropic, Anthropic API, OpenCode Go)",
    handler: async (_args: string, ctx: ExtensionCommandContext) => {
      const [{ defaultAuthPath, defaultUsageCachePath, fetchAllConnectedUsage, loadAuthStore }, { formatUsageReport }] = await Promise.all([
        import("./providers.ts"),
        import("./format.ts"),
      ]);
      const env = opts.env ?? process.env;
      const auth = loadAuthStore(opts.authPath ?? defaultAuthPath(env));
      const cachePath = opts.authPath ? undefined : defaultUsageCachePath(env);
      const results = await fetchAllConnectedUsage(auth, env, opts.fetchImpl ?? fetch, cachePath);
      const hasError = results.some((r) => r.status === "error");
      ctx.ui.notify(
        formatUsageReport(results),
        hasError && results.every((r) => r.status === "error") ? "warning" : "info",
      );
    },
  });
}

export default function usageExtension(pi: ExtensionAPI): void {
  install(pi);
}
