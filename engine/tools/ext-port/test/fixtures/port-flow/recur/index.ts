import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

function countdown(n: number): number {
  if (n <= 0) return 0;
  return countdown(n - 1);
}

export default function (pi: ExtensionAPI) {
  pi.on("input", (event) => {
    const left = countdown(3);
    pi.sendMessage(`left ${left}`);
  });
}
