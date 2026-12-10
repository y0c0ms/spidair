// Formats /usage provider results into a compact terminal-friendly report.
import type { ProviderUsageResult, UsageWindow } from "./providers.ts";

const BAR_WIDTH = 16;

export function progressBar(pct: number, width = BAR_WIDTH): string {
  const clamped = Math.max(0, Math.min(100, Math.round(pct)));
  const cells = Math.max(1, Math.floor(width));
  const filled = Math.round((clamped / 100) * cells);
  return `${"█".repeat(filled)}${"░".repeat(cells - filled)} ${String(clamped).padStart(3)}%`;
}

export function formatResetCountdown(iso: string | undefined, nowMs = Date.now()): string | undefined {
  if (!iso) return undefined;
  const ts = Date.parse(iso);
  if (!Number.isFinite(ts)) return undefined;
  const diffSec = Math.max(0, Math.floor((ts - nowMs) / 1000));
  if (diffSec < 60) return "resets <1m";
  const mins = Math.floor(diffSec / 60);
  const hours = Math.floor(mins / 60);
  const days = Math.floor(hours / 24);
  if (days > 0) return `resets in ${days}d ${hours % 24}h`;
  if (hours > 0) return `resets in ${hours}h ${mins % 60}m`;
  return `resets in ${mins}m`;
}

function formatWindow(w: UsageWindow, nowMs: number): string {
  const parts = [`  ${w.label.padEnd(11)} ${progressBar(w.utilizationPct)}`];
  if (w.detail) parts.push(`(${w.detail})`);
  const reset = formatResetCountdown(w.resetsAt, nowMs);
  if (reset) parts.push(`· ${reset}`);
  return parts.join(" ");
}

function formatAge(ts: number, nowMs: number): string {
  const mins = Math.max(0, Math.floor((nowMs - ts) / 60_000));
  if (mins < 1) return "just now";
  if (mins < 60) return `${mins}m ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h ago`;
  return `${Math.floor(hours / 24)}d ago`;
}

export function formatUsageReport(results: readonly ProviderUsageResult[], nowMs = Date.now()): string {
  if (results.length === 0) {
    return "Usage: no connected providers found (Anthropic, Anthropic API, OpenCode Go). Run /login to connect one.";
  }

  const lines: string[] = ["Provider Usage"];
  for (const r of results) {
    lines.push("");
    const cachedTag = r.cachedAt ? ` (cached ${formatAge(r.cachedAt, nowMs)})` : "";
    lines.push(`▸ ${r.label}${cachedTag}`);
    if (r.status === "error") {
      lines.push(`  ✕ ${r.error ?? "unavailable"}`);
      continue;
    }
    if (r.balance) {
      lines.push(`  ${r.balance}`);
    }
    for (const w of r.windows ?? []) {
      lines.push(formatWindow(w, nowMs));
    }
    if (r.note) {
      lines.push(`  ${r.note}`);
    }
    if (r.cachedAt && r.error) {
      lines.push(`  (live refresh failed: ${r.error})`);
    }
  }
  return lines.join("\n");
}
