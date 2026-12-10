import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI, ExtensionCommandContext } from "@earendil-works/pi-coding-agent";
import { formatResetCountdown, formatUsageReport, progressBar } from "./format.ts";
import { install } from "./index.ts";
import { fetchAllConnectedUsage, fetchProviderUsage, resolveConnectedProviders, type FetchLike } from "./providers.ts";

const API_ENV = ["ANTHROPIC", "API", "KEY"].join("_");
const ADMIN_ENV = ["ANTHROPIC", "ADMIN", "KEY"].join("_");

test("resolveConnectedProviders omits unconnected providers and unresolved env indirections", () => {
  const onlyGo = resolveConnectedProviders(
    {
      "anthropic-api": { type: "api_key", key: API_ENV },
      "opencode-go": { type: "api_key", key: "oc_test_123" },
    },
    {},
  );
  assert.deepEqual(
    onlyGo.map((p) => p.id),
    ["opencode-go"],
  );

  const withEnv = resolveConnectedProviders(
    {
      anthropic: { type: "api_key", key: "sk-ant-oat-test" },
      "anthropic-api": { type: "api_key", key: API_ENV },
    },
    { [API_ENV]: "sk-ant-api03-test" },
  );
  assert.deepEqual(
    withEnv.map((p) => p.id),
    ["anthropic", "anthropic-api"],
  );
});

test("Anthropic's utilization is a percent: 1 is 1 %, never 100 %", async () => {
  // The live endpoint answers `five_hour.utilization: 2` for 2 % (2026-12-02). At exactly 1 the old
  // "<= 1 is a fraction" guess showed 100 % in /usage.
  for (const [raw, shown] of [[1, 1], [0.4, 0], [2, 2], [42.4, 42], [100, 100]] as const) {
    const fakeFetch: FetchLike = async () =>
      new Response(JSON.stringify({ five_hour: { utilization: raw, resets_at: "2026-11-25T02:00:00Z" } }), { status: 200 });
    const result = await fetchProviderUsage({ id: "anthropic", label: "Anthropic", credential: "t" }, fakeFetch);
    assert.equal(result.status, "ok", JSON.stringify(result));
    assert.equal((result as { windows: { utilizationPct: number }[] }).windows[0].utilizationPct, shown, `raw ${raw}`);
  }
});

test("fetchAllConnectedUsage parses Anthropic OAuth, Anthropic API balance, and OpenCode Go", async () => {
  const fakeFetch: FetchLike = async (input) => {
    const url = String(input);
    if (url.includes("/api/oauth/usage")) {
      return new Response(
        JSON.stringify({
          five_hour: { utilization: 42, resets_at: "2026-11-25T02:00:00Z" },
          seven_day: { utilization: 18, resets_at: "2026-11-29T00:00:00Z" },
          extra_usage: { is_enabled: true, used_credits: 350, monthly_limit: 5000 },
        }),
        { status: 200 },
      );
    }
    if (url.includes("/v1/organizations/cost_report")) {
      return new Response(JSON.stringify({ remaining_balance_usd: 27.5 }), {
        status: 200,
        headers: {
          "anthropic-ratelimit-requests-limit": "100",
          "anthropic-ratelimit-requests-remaining": "80",
        },
      });
    }
    if (url.includes("opencode.ai/zen/go/v1/usage")) {
      return new Response(
        JSON.stringify({
          five_hour: { used: 30, limit: 100, resets_at: "2026-11-25T03:00:00Z" },
          balance: 12.4,
        }),
        { status: 200 },
      );
    }
    return new Response("not found", { status: 404 });
  };

  const results = await fetchAllConnectedUsage(
    {
      anthropic: { type: "api_key", key: "sk-ant-oat-1" },
      "anthropic-api": { type: "api_key", key: API_ENV },
      "opencode-go": { type: "api_key", key: "oc_sk_1" },
    },
    { [API_ENV]: "sk-ant-api-1", [ADMIN_ENV]: "sk-ant-admin-1" },
    fakeFetch,
  );

  assert.equal(results.length, 3);
  const report = formatUsageReport(results, Date.parse("2026-11-25T00:00:00Z"));
  assert.match(report, /▸ Anthropic/);
  assert.match(report, /5h window.*42%.*resets in 2h 0m/);
  assert.match(report, /Extra usage: \$3\.50 \/ \$50\.00/);
  assert.match(report, /▸ Anthropic API/);
  assert.match(report, /Balance: \$27\.50/);
  assert.match(report, /Req limit.*20%.*80\/100 rem/);
  assert.match(report, /▸ OpenCode Go/);
  assert.match(report, /5h quota.*30%.*30\/100/);
  assert.match(report, /Balance: \$12\.40/);
});

test("proxy HTML 403 is summarized cleanly without dumping raw HTML", async () => {
  const fakeFetch: FetchLike = async () =>
    new Response("<!DOCTYPE HTML><html><body>corpprx blocked</body></html>", { status: 403 });

  const results = await fetchAllConnectedUsage(
    { "opencode-go": { type: "api_key", key: "oc_sk_1" } },
    {},
    fakeFetch,
  );
  assert.equal(results.length, 1);
  assert.equal(results[0].status, "error");
  assert.match(results[0].error ?? "", /HTTP 403 \(blocked by proxy\/firewall\)/);
});

test("/usage command only shows connected providers and handles empty auth cleanly", async () => {
  const dir = mkdtempSync(join(tmpdir(), "spidair-usage-"));
  const authPath = join(dir, "auth.json");
  writeFileSync(authPath, JSON.stringify({}), "utf8");

  let handler: ((args: string, ctx: ExtensionCommandContext) => Promise<void>) | undefined;
  const fakePi = {
    registerCommand(name: string, opts: { handler: (args: string, ctx: ExtensionCommandContext) => Promise<void> }) {
      if (name === "usage") handler = opts.handler;
    },
  } as unknown as ExtensionAPI;

  install(fakePi, { authPath, env: {} });
  assert.ok(handler);

  const notes: Array<{ msg: string; level?: string }> = [];
  await handler("", {
    ui: {
      notify(msg: string, level?: string) {
        notes.push({ msg, level });
      },
    },
  } as unknown as ExtensionCommandContext);

  assert.equal(notes.length, 1);
  assert.match(notes[0].msg, /no connected providers/i);
  assert.equal(progressBar(50), "████████░░░░░░░░  50%");
  assert.equal(formatResetCountdown("2026-11-25T01:30:00Z", Date.parse("2026-11-25T00:00:00Z")), "resets in 1h 30m");
});

test("OpenCode Go: the real { usage: { rolling, weekly, monthly } } shape, with an exhausted monthly window", async () => {
  const fakeFetch: FetchLike = async () =>
    new Response(
      JSON.stringify({
        usage: {
          rolling: { status: "ok", percent: 0, resetsAt: "2026-11-25T21:34:43.474Z" },
          weekly: { status: "ok", percent: 0, resetsAt: "2026-11-30T00:00:00.000Z" },
          monthly: { status: "rate-limited", percent: 100, resetsAt: "2026-12-01T21:12:13.000Z" },
        },
      }),
      { status: 200 },
    );
  const results = await fetchAllConnectedUsage({ "opencode-go": { type: "api_key", key: "oc_sk_1" } }, {}, fakeFetch);
  const report = formatUsageReport(results, Date.parse("2026-11-25T20:00:00Z"));
  assert.match(report, /5h quota.*\b0%/);
  assert.match(report, /Weekly.*\b0%/);
  assert.match(report, /Monthly.*100%.*rate-limited/);
});

test("progressBar takes a width; the default stays 16 cells", () => {
  assert.equal(progressBar(50), `${"█".repeat(8)}${"░".repeat(8)}  50%`);
  assert.equal(progressBar(59, 10), `${"█".repeat(6)}${"░".repeat(4)}  59%`);
  assert.equal(progressBar(100, 4), "████ 100%");
});
