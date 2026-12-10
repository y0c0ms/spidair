// Port fixture: a command registration with a handler that reads and writes factory state.
export default function (pi: any) {
  let runs = 0;
  pi.registerCommand("stats", {
    description: "stats",
    handler: async (args: string, ctx: any) => {
      runs += 1;
      ctx.ui.notify("runs", "info");
    },
  });
}
