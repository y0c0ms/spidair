// boot: the second half of the boot animation (extensions/status-line/boot.ts, design .cache/mockups/boot.html).
// The launcher draws the drop and the grab while Pi loads. This extension is loaded last, so its factory runs when
// loading is done. Hand-over without a flash:
//   1. The factory writes <SPIDAIR_BOOT_FILE> ("ready") and mutes Pi's screen output: render frames are dropped and
//      the screen clears stripped, while mode changes (alt screen, mouse, keyboard protocol) still go through. The
//      launcher keeps the spider tugging on screen meanwhile.
//   2. session_start mounts the climb overlay, writes <file>.ack (the launcher stops drawing at once), unmutes and
//      forces a full repaint. The first frame Pi ever shows is the climb at t=0, from the launcher's last pose.
// The overlay draws the real screen Pi composed, shifted down under the sheet edge, so the session rises with it.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { autoGlyphs, bootDepth, climbFrame, climbMsFrom } from "../status-line/boot.ts";

const BEGIN_SYNC = "\x1b[?2026h";
// Safety: never stay muted longer than this, even if session_start never comes.
const MUTE_MAX_MS = 15_000;
const FRAME_MS = 33;

type Tui = {
  requestRender(force?: boolean): void;
  terminal: { rows: number; columns: number };
  compositeOverlays?: (lines: string[], w: number, h: number) => string[];
};

// Mouse off, bracketed paste off, leave the alt screen: only ever written when Pi stops.
const TERMINAL_RESTORE = new RegExp(String.fromCharCode(27) + "[[][?](?:1000l|1006l|2004l|1049l)");

// Drops Pi's render frames and screen clears until unmute() is called.
function muteScreen(): () => void {
  const out = process.stdout;
  const original = out.write.bind(out);
  let muted = true;
  out.write = ((chunk: unknown, ...rest: unknown[]) => {
    if (muted && typeof chunk === "string") {
      // Pi's exit/crash cleanup (mouse off, autowrap on, leave alt screen) is also wrapped in synchronized output:
      // it must reach the terminal, or a crash during the boot leaves mouse tracking on and the shell fills with
      // escape sequences.
      if (TERMINAL_RESTORE.test(chunk)) {
        unmute();
        return (original as (c: unknown, ...r: unknown[]) => boolean)(chunk, ...rest);
      }
      if (chunk.includes(BEGIN_SYNC)) return true;
      chunk = chunk.split("\x1b[2J").join("").split("\x1b[3J").join("");
    }
    return (original as (c: unknown, ...r: unknown[]) => boolean)(chunk, ...rest);
  }) as typeof out.write;
  const unmute = () => {
    if (!muted) return;
    muted = false;
    out.write = original;
  };
  setTimeout(unmute, MUTE_MAX_MS).unref();
  return unmute;
}

export default function boot(pi: ExtensionAPI): void {
  const file = process.env.SPIDAIR_BOOT_FILE;
  if (!file) return;
  let unmute: () => void = () => {};
  try {
    unmute = muteScreen();
    writeFileSync(file, "ready");
  } catch {
    unmute();
    return;
  }
  const handOver = () => {
    try {
      writeFileSync(`${file}.ack`, "");
    } catch {}
    unmute();
  };
  let played = false;
  pi.on("session_start", (_e, ctx) => {
    if (played) return;
    played = true;
    if (!ctx.hasUI) {
      handOver();
      return;
    }
    const mode = autoGlyphs(process.env) === "sextant" ? "sextant" : "quadrant";
    const depth = bootDepth(process.env);
    void ctx.ui.custom<void>(
      (tui, _theme, _kb, done) => {
        const t = tui as unknown as Tui;
        // The base screen: what Pi composed before overlays, captured from the compositor on every frame.
        let base: string[] = [];
        const original = t.compositeOverlays?.bind(t);
        if (original) t.compositeOverlays = (lines, w, h) => ((base = lines), original(lines, w, h));
        let started: number | undefined;
        let timer: ReturnType<typeof setInterval> | undefined;
        let finished = false;
        const finish = () => {
          if (finished) return;
          finished = true;
          if (timer) clearInterval(timer);
          if (original) t.compositeOverlays = original;
          handOver();
          done();
        };
        // Start once the launcher has finished the grab and holds the rest pose (<file>.rest): stop the launcher,
        // unmute, full repaint, then 30 fps. A fast Pi waits here (still muted) instead of cutting the drop short.
        const giveUp = Date.now() + MUTE_MAX_MS;
        const begin = () => {
          if (!existsSync(`${file}.rest`) && Date.now() < giveUp) {
            setTimeout(begin, 10);
            return;
          }
          try {
            const rest = JSON.parse(readFileSync(`${file}.rest`, "utf8")) as { sy?: number };
            if (typeof rest.sy === "number") fromSy = rest.sy;
          } catch {}
          handOver();
          started = Date.now();
          t.requestRender(true);
          timer = setInterval(() => t.requestRender(), FRAME_MS);
        };
        let fromSy: number | undefined;
        setTimeout(begin, 0);
        return {
          render(width: number) {
            const rows = t.terminal.rows;
            const elapsed = started === undefined ? 0 : Date.now() - started;
            if (elapsed >= climbMsFrom(fromSy ?? Number.POSITIVE_INFINITY, rows) && started !== undefined) {
              setTimeout(finish, 0);
              return [];
            }
            const padded = base.length >= rows ? base : [...base, ...Array(rows - base.length).fill("")];
            const start = Math.max(0, padded.length - rows);
            return climbFrame(elapsed, padded.slice(start, start + rows), width, rows, mode, depth, fromSy);
          },
          invalidate() {},
          dispose: finish,
        };
      },
      { overlay: true, overlayOptions: { anchor: "top-left", row: 0, col: 0, width: "100%", nonCapturing: true } },
    );
  });
}
