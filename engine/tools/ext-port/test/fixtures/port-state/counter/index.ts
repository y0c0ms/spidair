// Port fixture (test/port-state.test.mjs): a Map counter, a number, an array, and an unsupported event subscription.
export default function (pi: any) {
  const seen = new Map<string, number>();
  const log: string[] = [];
  let hits = 0;
  pi.events.on("spidair:x", () => {});
  pi.on("input", () => {
    hits += 1;
    seen.set("last", hits);
    log.push("input");
  });
  pi.on("agent_start", () => {
    if (seen.has("last") && hits > 1) pi.sendMessage("again", { triggerTurn: false });
  });
  pi.on("agent_end", () => {
    seen.delete("last");
  });
}
