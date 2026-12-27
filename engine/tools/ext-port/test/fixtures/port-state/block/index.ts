// Port fixture: a tool_call guard whose condition cannot be translated (fail-closed path).
export default function (pi: any) {
  const rules = loadRules();
  pi.on("tool_call", (event: any) => {
    if (rules.includes(event.toolName)) return { block: true, reason: "rule" };
  });
}
function loadRules(): string[] {
  return [];
}
