import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {
  pi.on("agent_settled", async (event, ctx) => {
    if (ctx.isIdle()) {
      pi.sendUserMessage("next");
    }
    const ok = await ctx.ui.confirm("go on?");
    if (ok) {
      pi.sendUserMessage("yes");
    }
  });
}
