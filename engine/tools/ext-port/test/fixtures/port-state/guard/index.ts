// Port fixture: a bool state guard around pi.sendMessage.
export default function (pi: any) {
  let active = false;
  pi.on("session_start", () => {
    active = true;
  });
  pi.on("agent_settled", () => {
    if (active) pi.sendMessage("settled", { triggerTurn: true });
  });
}
