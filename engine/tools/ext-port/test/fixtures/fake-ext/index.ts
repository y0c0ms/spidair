// Tiny fixture extension for replay-node.test.mjs. Not a real extension.
interface Pi {
  on(name: string, handler: (payload: any, ctx: any) => unknown): void;
  sendMessage(text: string, opts?: { triggerTurn?: boolean }): void;
  sendUserMessage(content: unknown, opts?: { deliverAs?: string }): void;
  registerTool(tool: { name: string }): void;
  registerCommand(name: string, def: { description: string }): void;
  events: { emit(channel: string, data: unknown): void };
}

export default function fakeExt(pi: Pi): void {
  pi.registerTool({ name: "fake_tool" });
  pi.registerCommand("fake", { description: "fake command" });

  pi.on("input", (event: { text: string }) => ({ action: "transform", text: `${event.text} [seen]` }));

  pi.on("tool_call", (event: { toolName: string }) =>
    event.toolName === "bash" ? { block: true, reason: "bash is blocked" } : undefined,
  );

  pi.on("agent_settled", (_event: unknown, ctx: any) => {
    pi.sendMessage("settled", { triggerTurn: false });
    ctx.ui.notify("agent settled", "info");
    ctx.ui.setStatus("fake", "idle");
    ctx.ui.setWidget("fake", ["line one"]);
    pi.sendUserMessage("continue", { deliverAs: "followUp" });
    pi.events.emit("fake:settled", { count: 1 });
  });
}
