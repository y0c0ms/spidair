// Port fixture: a field written by untranslated code (a call that reads the host clock) is unavailable everywhere, so the guard stays TODO.
export default function (pi: any) {
  let n = 0;
  pi.on("input", () => {
    n = compute();
  });
  pi.on("agent_start", () => {
    if (n > 0) pi.sendMessage("x", { triggerTurn: false });
  });
}
function compute(): number {
  return Date.now();
}
