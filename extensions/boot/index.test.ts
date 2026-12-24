// The boot animation's Pi half (#9): while the screen is muted during boot, Pi's mouse-off cleanup must still reach the
// terminal, both when Pi crashes mid-boot and when the boot itself throws. Otherwise mouse tracking stays on.
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import boot from "./index.ts";

const ESC = String.fromCharCode(27);
// Pi's own mouse-off sequence (node_modules/@earendil-works/pi-tui/dist/tui-alt-screen.js, DISABLE_MOUSE).
const PI_DISABLE_MOUSE = `${ESC}[?1006l${ESC}[?1004l${ESC}[?1003l${ESC}[?1002l${ESC}[?1000l`;
const PI_ENABLE_AUTOWRAP = `${ESC}[?7h`;
const BEGIN_SYNC = `${ESC}[?2026h`;
const END_SYNC = `${ESC}[?2026l`;
const FRAME = `${ESC}[H${ESC}[2Jrender frame`;
// Pi renders inside synchronized output: during boot such a frame is dropped.
const SYNC_FRAME = `${BEGIN_SYNC}${FRAME}${END_SYNC}`;

type Write = (chunk: unknown, ...rest: unknown[]) => boolean;

let realWrite: Write;
let fakeWrite: Write;
let written: string[];
let dir: string;
let savedBootFile: string | undefined;

beforeEach(() => {
  // A stand-in for the terminal: whatever reaches the real stdout.write is recorded.
  realWrite = process.stdout.write.bind(process.stdout) as Write;
  written = [];
  fakeWrite = ((chunk: unknown) => {
    written.push(String(chunk));
    return true;
  }) as Write;
  process.stdout.write = fakeWrite as typeof process.stdout.write;
  dir = mkdtempSync(join(tmpdir(), "boot-cleanup-"));
  savedBootFile = process.env.SPIDAIR_BOOT_FILE;
});

afterEach(() => {
  process.stdout.write = realWrite as typeof process.stdout.write;
  if (savedBootFile === undefined) delete process.env.SPIDAIR_BOOT_FILE;
  else process.env.SPIDAIR_BOOT_FILE = savedBootFile;
  rmSync(dir, { recursive: true, force: true });
});

// Registers the extension with a fake Pi and returns its session_start handler (if any).
function loadBoot(): Map<string, (event: unknown, ctx: unknown) => void> {
  const handlers = new Map<string, (event: unknown, ctx: unknown) => void>();
  boot({ on: (name: string, fn: (event: unknown, ctx: unknown) => void) => handlers.set(name, fn) } as unknown as ExtensionAPI);
  return handlers;
}

test("boot: while the screen is muted, frames are dropped and Pi's mouse-off cleanup reaches the terminal", () => {
  process.env.SPIDAIR_BOOT_FILE = join(dir, "boot");
  loadBoot();
  process.stdout.write(SYNC_FRAME);
  assert.deepEqual(written, [], "a synchronized render frame during boot is dropped");

  // Pi's crash cleanup is wrapped in synchronized output: the wrapper is dropped, the mode changes are not.
  process.stdout.write(`${BEGIN_SYNC}${PI_DISABLE_MOUSE}${PI_ENABLE_AUTOWRAP}${END_SYNC}`);
  assert.deepEqual(written, [`${BEGIN_SYNC}${PI_DISABLE_MOUSE}${PI_ENABLE_AUTOWRAP}${END_SYNC}`]);

  // The cleanup unmutes: later output goes straight through, screen clears included.
  process.stdout.write(FRAME);
  assert.equal(written.at(-1), FRAME);
});

test("boot: when the boot throws before Pi takes the screen, the screen is unmuted and the cleanup reaches the terminal", () => {
  // The boot file cannot be written (its folder does not exist): writeFileSync throws inside the extension.
  process.env.SPIDAIR_BOOT_FILE = join(dir, "missing-folder", "boot");
  const handlers = loadBoot();
  assert.equal(handlers.size, 0, "no session_start handler: the boot gave up");
  process.stdout.write(SYNC_FRAME);
  assert.equal(written.at(-1), SYNC_FRAME, "output is not muted after the boot threw");
  process.stdout.write(PI_DISABLE_MOUSE);
  assert.equal(written.at(-1), PI_DISABLE_MOUSE, "mouse-off cleanup goes through");
});

test("boot: without SPIDAIR_BOOT_FILE the extension does nothing and stdout is untouched", () => {
  delete process.env.SPIDAIR_BOOT_FILE;
  loadBoot();
  assert.equal(process.stdout.write, fakeWrite);
  process.stdout.write(SYNC_FRAME);
  assert.equal(written.at(-1), SYNC_FRAME);
});

test("boot: the session_start hand-over unmutes the screen and writes the ack", () => {
  process.env.SPIDAIR_BOOT_FILE = join(dir, "boot");
  const handlers = loadBoot();
  handlers.get("session_start")?.({}, { hasUI: false });
  process.stdout.write(SYNC_FRAME);
  assert.equal(written.at(-1), SYNC_FRAME, "unmuted after hand-over");
});
