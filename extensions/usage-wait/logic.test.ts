import { test } from "node:test";
import assert from "node:assert/strict";
import type { AssistantMessage } from "@earendil-works/pi-ai";
import type { UsageWindow } from "../usage/providers.ts";
import { PROBE_MAX_MS, PROBE_MIN_MS, RESET_MARGIN_MS, clockTime, exhaustedResetAt, isUsageLimit, planResume, resetFromText, resumeStatus } from "./logic.ts";

const NOW = Date.UTC(2026, 10, 25, 12, 0);
const MIN = 60_000;
const HOUR = 3_600_000;
const CONTEXT_WINDOW = 200_000;

const failed = (errorMessage: string, stopReason: AssistantMessage["stopReason"] = "error") =>
  ({ role: "assistant", stopReason, errorMessage }) as unknown as AssistantMessage;

test("a rate or usage limit is a usage limit; context overflow and other errors are not", () => {
  for (const text of [
    '429 {"type":"error","error":{"type":"rate_limit_error","message":"Number of request tokens has exceeded your per-minute rate limit"}}',
    "You've hit your limit · resets 3pm",
    "This request would exceed your account's rate limit. Please try again later.",
    "Usage limit reached for this subscription",
    "insufficient quota: monthly quota exceeded",
  ]) {
    assert.equal(isUsageLimit(failed(text), CONTEXT_WINDOW), true, text);
  }
  for (const text of ["prompt is too long: 213462 tokens > 200000 maximum", "Your input exceeds the context window of this model", "529 overloaded_error: Overloaded", "connection reset"]) {
    assert.equal(isUsageLimit(failed(text), CONTEXT_WINDOW), false, text);
  }
  assert.equal(isUsageLimit(failed("429 rate_limit_error", "stop"), CONTEXT_WINDOW), false, "only an error run");
});

test("the reset is the latest exhausted window that reports one", () => {
  const windows: UsageWindow[] = [
    { label: "5h window", utilizationPct: 100, resetsAt: "2026-11-25T14:00:00Z" },
    { label: "7d window", utilizationPct: 100, resetsAt: "2026-11-27T09:00:00Z" },
    { label: "Quota", utilizationPct: 10, detail: "rate-limited", resetsAt: "2026-11-26T20:00:00Z" },
    { label: "Monthly", utilizationPct: 60, resetsAt: "2026-11-30T00:00:00Z" },
    { label: "Weekly", utilizationPct: 100 },
  ];
  assert.equal(exhaustedResetAt(windows), Date.parse("2026-11-27T09:00:00Z"));
  assert.deepEqual(planResume({ windows, errorText: "", now: NOW, resumes: 0 }), {
    at: Date.parse("2026-11-27T09:00:00Z") + RESET_MARGIN_MS,
    source: "usage window",
  });
  assert.equal(exhaustedResetAt([{ label: "5h window", utilizationPct: 98, resetsAt: "2026-11-25T14:00:00Z" }]), undefined, "98% is not exhausted");
});

test("without an exhausted window, a reset time in the error text is used", () => {
  assert.equal(resetFromText("Please try again in 2 hours.", NOW), NOW + 2 * HOUR);
  assert.equal(resetFromText("retry: try again in 30 minutes", NOW), NOW + 30 * MIN);
  assert.equal(resetFromText("try again in 45 seconds", NOW), NOW + 45_000);
  assert.equal(resetFromText("usage resets 2026-11-25T18:30:00Z", NOW), Date.UTC(2026, 10, 25, 18, 30));
  assert.equal(resetFromText("rate_limit_error", NOW), undefined);
  assert.deepEqual(planResume({ windows: [], errorText: "try again in 2 hours", now: NOW, resumes: 0 }), {
    at: NOW + 2 * HOUR + RESET_MARGIN_MS,
    source: "error text",
  });
});

test("with no reset time anywhere the probe waits 15 minutes, then 30, then 60", () => {
  const probe = (resumes: number) => planResume({ windows: [], errorText: "rate_limit_error", now: NOW, resumes });
  assert.deepEqual(probe(0), { at: NOW + PROBE_MIN_MS, source: "probe" });
  assert.equal(probe(1).at, NOW + 2 * PROBE_MIN_MS);
  assert.equal(probe(2).at, NOW + PROBE_MAX_MS);
  assert.equal(probe(5).at, NOW + PROBE_MAX_MS, "capped at 60 minutes");
});

test("the status line names the resume time and the minutes left, rounded up", () => {
  assert.equal(resumeStatus(NOW + 2 * HOUR + 13 * MIN, NOW), `usage limit · resuming ${clockTime(NOW + 2 * HOUR + 13 * MIN)} (in 2h13m)`);
  assert.match(resumeStatus(NOW + 5 * MIN, NOW), / \(in 5m\)$/);
  assert.match(resumeStatus(NOW + MIN + 1_000, NOW), / \(in 2m\)$/, "a second left still counts as a minute");
  assert.match(resumeStatus(NOW + 1, NOW), /resuming \d\d:\d\d \(in 1m\)$/);
});
