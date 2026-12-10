// compaction-guard: every compaction has a deterministic result, so no model ever writes a summary (owner rule).
// Pi API (node_modules/@earendil-works/pi-coding-agent/docs/compaction.md, "session_before_compact"): the runner keeps the
// last non-null result of the handlers, in load order, and stops at the first cancel (dist/core/extensions/runner.js emit).
// This extension loads before the compaction package (extensions/ load before packages in bin/spidair.mjs). So:
//   - a package that returns a cut (pi-vcc, or any other) replaces this result, and this result is never used;
//   - a package that returns nothing (pi-vcc on overflow with a failed cut, before-compact.ts:645-680) leaves this result,
//     so Pi never reaches its own summariser (agent-session.js _runDefaultCompaction);
//   - a package that cancels stops the compaction as before.
//   Assistant notes (notes.ts: the latest todo list and the assistant's own decisions) go into the guard's summary
//   directly. A package's summary cannot carry them, so on session_compact they are built once and stored in a custom
//   entry (NOTES_ENTRY, keyed by the compaction entry id, never sent to the model), and the `context` hook appends exactly
//   that stored text to the compaction summary message, in place: no other message is touched, the array is unchanged
//   (Pi keeps mid-conversation system messages where they are), and the bytes never change for a given compaction, so
//   the cached prefix survives every call and every resume, even after notes.ts changes. A compaction made before this
//   existed gets its notes built and stored on first use.
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { digestMessages } from "./digest.ts";
import { buildNotes, NOTES_HEADER } from "./notes.ts";

export const GUARD_SOURCE = "compaction-guard";
// Minimum assistant turns (turn_end events) between routine threshold auto-compactions so the prompt-cache prefix does not
// churn. Counted per turn, not per agent run: Pi checks the threshold before every assistant response, so a long tool loop
// inside one run would otherwise block compaction until the run ends. Manual /compact and overflow compactions are never suppressed.
export const MIN_TURNS_BETWEEN_AUTO_COMPACT = 4;
export const NOTES_ENTRY = "spidair-compaction-notes";

type BranchEntry = { type?: string; id?: string; customType?: string; data?: unknown; summary?: string; firstKeptEntryId?: string; details?: unknown };
type NotesData = { compactionId: string; text: string };

function isGuardCompaction(entry: BranchEntry): boolean {
  return (entry.details as { source?: unknown } | undefined)?.source === GUARD_SOURCE;
}

/** The stored notes text for a compaction entry on this branch, or undefined when none was stored. */
export function storedNotes(branch: readonly unknown[], compactionId: string): string | undefined {
  for (const e of branch as readonly BranchEntry[]) {
    if (e.type !== "custom" || e.customType !== NOTES_ENTRY) continue;
    const data = e.data as Partial<NotesData> | undefined;
    if (data?.compactionId === compactionId && typeof data.text === "string") return data.text;
  }
  return undefined;
}

export default function compactionGuard(pi: ExtensionAPI): void {
  let compactedOnce = false;
  let turnsSinceCompact = 0;

  // Compaction summary (with its timestamp) -> the text appended to it in context ("" for none).
  const injected = new Map<string, string>();

  pi.on("session_start", () => {
    compactedOnce = false;
    turnsSinceCompact = 0;
    injected.clear();
  });

  // The notes for the compaction entry at `idx` of `branch`: the stored text, else built from the entries before it and stored.
  const notesFor = (branch: readonly unknown[], idx: number): string => {
    const comp = branch[idx] as BranchEntry;
    if (!comp.id || isGuardCompaction(comp) || comp.summary?.includes(NOTES_HEADER)) return "";
    const stored = storedNotes(branch, comp.id);
    if (stored !== undefined) return stored;
    const text = buildNotes(branch.slice(0, idx), comp.firstKeptEntryId);
    pi.appendEntry<NotesData>(NOTES_ENTRY, { compactionId: comp.id, text });
    return text;
  };

  const lastCompactionIndex = (branch: readonly unknown[]): number => {
    for (let i = branch.length - 1; i >= 0; i--) if ((branch[i] as BranchEntry).type === "compaction") return i;
    return -1;
  };

  pi.on("turn_end", () => {
    if (compactedOnce) turnsSinceCompact += 1;
  });

  pi.on("session_compact", (event, ctx: ExtensionContext) => {
    compactedOnce = true;
    turnsSinceCompact = 0;
    const id = event?.compactionEntry?.id;
    const branch = ctx?.sessionManager?.getBranch?.();
    if (!id || !branch) return;
    const idx = branch.findIndex((e) => e.id === id);
    if (idx >= 0) notesFor(branch, idx);
  });

  pi.on("context", (event, ctx: ExtensionContext) => {
    const msg = event.messages.find((m) => m.role === "compactionSummary") as { summary?: unknown; timestamp?: number } | undefined;
    if (!msg || typeof msg.summary !== "string" || msg.summary.includes(NOTES_HEADER)) return;
    const key = `${msg.timestamp}|${msg.summary}`;
    let text = injected.get(key);
    if (text === undefined) {
      const branch = ctx?.sessionManager?.getBranch?.() ?? [];
      const idx = lastCompactionIndex(branch);
      // Only the compaction this summary came from; anything else is left alone.
      text = idx >= 0 && (branch[idx] as BranchEntry).summary === msg.summary ? notesFor(branch, idx) : "";
      injected.set(key, text);
    }
    if (text) msg.summary = `${msg.summary}\n\n${text}`;
  });

  pi.on("session_before_compact", (event) => {
    if (event.reason === "threshold" && compactedOnce && turnsSinceCompact < MIN_TURNS_BETWEEN_AUTO_COMPACT) {
      return { cancel: true };
    }
    const { preparation } = event;
    return {
      compaction: {
        summary: digestMessages(
          preparation.messagesToSummarize,
          preparation.previousSummary,
          buildNotes(event.branchEntries ?? [], preparation.firstKeptEntryId),
        ),
        firstKeptEntryId: preparation.firstKeptEntryId,
        tokensBefore: preparation.tokensBefore,
        details: { source: GUARD_SOURCE, reason: event.reason },
      },
    };
  });
}
