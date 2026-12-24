// test-scope-guard: a child that starts a whole test suite (npm test, vitest or jest with no filter, cargo test with no
// name, pytest with no path, go test ./...) gets a short note on the tool result: run only the related tests.
// The call is not blocked. Children only: the extension is listed in lib/subagents/config.mjs (CHILD_EXTENSION_NAMES)
// and no main-session profile loads it.
// Pi API used (node_modules/@earendil-works/pi-coding-agent/docs/extensions.md):
//   tool_call ("#### tool_call"): sees the bash input before it runs. Returning nothing keeps the call. Input is read only.
//   tool_result ("#### tool_result"): returns a partial patch. The content is the old content plus one text block.
//     The note lands after the run, so it helps the next runs of this child; it does not stop the current one.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { scopeNote, unfilteredSuiteRun } from "../../lib/subagents/long-tests.mjs";

export default function testScopeGuard(pi: ExtensionAPI): void {
  // toolCallId -> the note for that call. Set on tool_call, read and removed on tool_result.
  const pending = new Map<string, string>();

  pi.on("tool_call", (event) => {
    if (event.toolName !== "bash") return undefined;
    const input = event.input as { command?: unknown } | undefined;
    const hit = unfilteredSuiteRun(input?.command);
    if (hit) pending.set(event.toolCallId, scopeNote(hit.form, hit.example));
    return undefined;
  });

  pi.on("tool_result", (event) => {
    const note = pending.get(event.toolCallId);
    if (note === undefined) return undefined;
    pending.delete(event.toolCallId);
    return { content: [...event.content, { type: "text", text: `\n${note}` }] };
  });
}
