// Keeps mouse tracking on in Pi's fullscreen (alt-screen) mode.
// Pi turns mouse tracking on once, when it enters the alt screen. If anything turns it off afterwards (a console
// program run by a tool on Windows, ConPTY, a multiplexer redraw), the terminal falls back to "alternate scroll":
// the wheel is sent as Up/Down keys, so scrolling walks the prompt history instead of the transcript, until restart.
// This re-sends the same enable sequence Pi uses after every tool run, at the end of each agent run, on focus-in,
// and every few seconds. The sequence is idempotent: re-sending it while tracking is on changes nothing.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { mouseModes } from "../../lib/terminal.mjs";

const ESC = String.fromCharCode(27);
const PERIOD_MS = 3000;
const FOCUS_IN = `${ESC}[I`;

// The same choice Pi makes: multiplexers get button-motion tracking, everything else all-motion.
export function mouseSequence(env: Record<string, string | undefined>): string {
  return mouseModes(env).map((m) => `${ESC}[?${m}h`).join("");
}

type TuiLike = { altScreenActive?: boolean; mouseEnabled?: boolean; terminal?: { write(s: string): void } };

// Writes the sequence only while Pi itself has mouse tracking on in the alt screen (never in inline mode, nor while
// Pi is stopped for an external editor).
export function reassertMouse(tui: TuiLike | undefined, seq: string): boolean {
  if (!tui?.altScreenActive || !tui.mouseEnabled || !tui.terminal) return false;
  try {
    tui.terminal.write(seq);
    return true;
  } catch {
    return false;
  }
}

export default function mouseKeepalive(pi: ExtensionAPI): void {
  const seq = mouseSequence(process.env);
  let tui: TuiLike | undefined;
  let timer: ReturnType<typeof setInterval> | undefined;
  let unlisten: (() => void) | undefined;
  const reassert = () => {
    reassertMouse(tui, seq);
  };

  pi.on("session_start", (_event, ctx) => {
    if (!ctx.hasUI) return;
    // A widget's factory is how an extension reaches the TUI instance; it is removed again right away, so it never
    // takes a row.
    ctx.ui.setWidget("mouse-keepalive", (t) => {
      tui = t as unknown as TuiLike;
      setTimeout(() => ctx.ui.setWidget("mouse-keepalive", undefined), 0);
      return { render: () => [], invalidate() {} };
    });
    unlisten?.();
    unlisten = ctx.ui.onTerminalInput?.((data: string) => {
      if (data.includes(FOCUS_IN)) setTimeout(reassert, 0);
      return undefined;
    });
    if (timer) clearInterval(timer);
    timer = setInterval(reassert, PERIOD_MS);
    timer.unref?.();
  });
  pi.on("tool_execution_end", () => reassert());
  pi.on("agent_end", () => reassert());
  pi.on("session_shutdown", () => {
    if (timer) clearInterval(timer);
    timer = undefined;
    unlisten?.();
    unlisten = undefined;
    tui = undefined;
  });
}
