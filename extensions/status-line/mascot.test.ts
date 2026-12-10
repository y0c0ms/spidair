import { test } from "node:test";
import assert from "node:assert/strict";
import { getClip, renderRows } from "../../assets/mascot/render.ts";
import { visibleWidth } from "@earendil-works/pi-tui";
import { MascotPlayer, mascotData, mascotVisible, perchedLines, pickState, tierCells, type StateFlags } from "./mascot.ts";

const none: StateFlags = { blocked: false, error: false, swarm: false, thinking: false, reading: false, working: false, juggling: false, success: false, sleeping: false };
const truecolor = { mode: "half" as const, color: "truecolor" as const };

test("state priority: blocked > error > swarm > thinking > reading > typing > juggling > success > sleeping > idle", () => {
  assert.equal(pickState(none), "idle");
  assert.equal(pickState({ ...none, sleeping: true }), "sleeping");
  assert.equal(pickState({ ...none, success: true, sleeping: true }), "success");
  assert.equal(pickState({ ...none, juggling: true, success: true }), "juggling", "the user typing beats the success flash");
  assert.equal(pickState({ ...none, juggling: true, sleeping: true }), "juggling");
  assert.equal(pickState({ ...none, working: true, success: true }), "typing");
  assert.equal(pickState({ ...none, working: true, juggling: true }), "typing", "the laptop stays while the agent works");
  assert.equal(pickState({ ...none, working: true, reading: true, juggling: true }), "reading");
  assert.equal(pickState({ ...none, working: true, thinking: true }), "thinking");
  assert.equal(pickState({ ...none, working: true, swarm: true }), "swarm");
  assert.equal(pickState({ ...none, swarm: true, error: true }), "error");
  assert.equal(pickState({ ...none, error: true, blocked: true }), "blocked");
});

test("visibility: needs a colour terminal, the setting on, and at least 90 columns and 30 rows", () => {
  assert.equal(mascotVisible(true, truecolor, 120, 40), true);
  assert.equal(mascotVisible(true, { mode: "sextant", color: "ansi256" }, 90, 30), true);
  assert.equal(mascotVisible(true, { mode: "ascii" }, 120, 40), false, "ascii hides it");
  assert.equal(mascotVisible(false, truecolor, 120, 40), false, "setting off");
  assert.equal(mascotVisible(true, truecolor, 89, 40), false);
  assert.equal(mascotVisible(true, truecolor, 120, 29), false);
});

test("the large tier is 34 by 24 pixels: 17 by 8 cells in sextant, 34 by 12 in half", () => {
  const data = mascotData();
  assert.deepEqual(tierCells(data, "large", "sextant"), { columns: 17, rows: 8 });
  assert.deepEqual(tierCells(data, "large", "half"), { columns: 34, rows: 12 });
});

test("the working state uses the typing clip through the alias", () => {
  const data = mascotData();
  assert.equal(getClip(data, "large", "working"), getClip(data, "large", "typing"));
});

test("each frame has the sextant height and width, in the chosen colour depth", () => {
  const cells = tierCells(mascotData(), "large", "sextant");
  const lines = new MascotPlayer(mascotData(), "large", { mode: "sextant", color: "truecolor" }).lines(0);
  assert.equal(lines.length, cells.rows);
  const ascii = new MascotPlayer(mascotData(), "large", { mode: "ascii" }).lines(0);
  assert.equal(ascii.length, 24, "ascii prints one row per pixel");
  assert.ok(renderRows(["."], mascotData().palette, { mode: "half" }).length === 1);
});

test("a state change plays the current clip's exit, then the new clip's enter from its first frame", () => {
  const data = mascotData();
  const idleClip = getClip(data, "large", "idle");
  const exitMs = idleClip.frames.slice(idleClip.exit[0], idleClip.exit[1]).reduce((n, f) => n + f.duration, 0);
  const fresh = new MascotPlayer(data, "large", truecolor);
  fresh.setState("typing");
  const typingFirst = fresh.lines(0);
  const player = new MascotPlayer(data, "large", truecolor);
  player.setState("idle");
  player.lines(0);
  player.setState("typing");
  player.lines(1000);
  assert.deepEqual(player.lines(1000 + exitMs), typingFirst, "the enter starts from its first frame");
});

test("a change to the same clip does not restart anything", () => {
  const player = new MascotPlayer(mascotData(), "large", truecolor);
  player.setState("idle");
  const a = player.lines(0);
  player.setState("idle");
  const b = player.lines(0);
  assert.deepEqual(a, b);
});

test("perchedLines fills every line to the width, the art ends two cells before the right edge", () => {
  for (const width of [60, 90, 120, 200]) {
    const lines = perchedLines(["ab", "cdef"], width);
    for (const line of lines) assert.equal(visibleWidth(line), width, `${width}: ${JSON.stringify(line)}`);
    assert.ok(lines[0].endsWith("ab    "), JSON.stringify(lines[0]));
    assert.ok(lines[1].endsWith("cdef  "), JSON.stringify(lines[1]));
  }
});

test("perchedLines measures colored art by its visible cells, not its length", () => {
  const lines = perchedLines(["\x1b[31mab\x1b[0m", "cdef"], 30);
  for (const line of lines) assert.equal(visibleWidth(line), 30, JSON.stringify(line));
});

test("every mascot state has its clip in the data, on the default tier", () => {
  const data = mascotData();
  for (const name of ["idle", "typing", "juggling", "reading", "thinking", "blocked", "success", "error", "sleeping", "swarm"]) {
    assert.ok(getClip(data, "nano-tall", name).frames.length > 0, name);
  }
});

test("nextChangeMs sleeps to the next frame of the clip that is playing, capped by the caller", () => {
  const player = new MascotPlayer(mascotData(), "large", truecolor);
  player.setState("idle");
  const clip = getClip(mascotData(), "large", "idle");
  player.lines(0);
  assert.equal(player.nextChangeMs(0, 5000), clip.frames[0].duration, "the enter frame, not the frame rate");
  // The caller's cap bounds the wait, so text that changes for another reason is not left stale for a long frame.
  assert.equal(player.nextChangeMs(0, 100), 100);
  // Before anything is drawn there is no frame to time, so the cap is the answer.
  const fresh = new MascotPlayer(mascotData(), "large", truecolor);
  assert.equal(fresh.nextChangeMs(0, 1000), 1000);
});
