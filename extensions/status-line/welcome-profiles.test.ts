// Welcome screen per terminal profile (#9): the real header of createStatusLine, rendered at 120/110/80/56 columns
// with a virtual clock, as plain text. Snapshots live in __snapshots__/welcome-profiles.snap next to this file.
// Refresh them after an intended change with: UPDATE_SNAPSHOTS=1 node --test --experimental-strip-types <this file>
import { after, before, describe, test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import type { Scheduler } from "./animate.ts";
import { createStatusLine } from "./index.ts";
import { strWidth } from "./welcome.ts";

type Env = Record<string, string | undefined>;
type Handler = (event: unknown, ctx: ExtensionContext) => void;

const WIDTHS = [120, 110, 80, 56] as const;
// Long after the intro (about 2 s) and the typing effect (about 1.6 s): the static frame.
const SETTLED_MS = 5000;
// welcomeHold(env) in index.ts: the drop waits this long after the first frame.
const HOLD_MS = 300;
const SNAP_FILE = join(dirname(fileURLToPath(import.meta.url)), "__snapshots__", "welcome-profiles.snap");
const UPDATE = process.env.UPDATE_SNAPSHOTS === "1";

// Whole environments: nothing is inherited from the machine running the tests.
// `art` is the scene the welcome must draw: sextant or quadrant glyphs, or "text" for the text-only form.
const PROFILES: Array<{ name: string; env: Env; art: "sextant" | "quadrant" | "text" }> = [
  { name: "windows-terminal", env: { WT_SESSION: "3f2c1d0e" }, art: "quadrant" },
  { name: "wezterm", env: { TERM_PROGRAM: "WezTerm", TERM: "xterm-256color" }, art: "sextant" },
  { name: "wezterm-in-herdr", env: { HERDR_ENV: "1", TERM: "xterm-256color", WEZTERM_EXECUTABLE: "/usr/bin/wezterm-gui" }, art: "sextant" },
  { name: "tmux", env: { TMUX: "/tmp/tmux-1000/default,4242,0", TERM: "tmux-256color" }, art: "quadrant" },
  // FINDING (see lib/terminal-matrix.test.mjs): no COLORTERM, so no colour, so the text-only welcome.
  { name: "kitty", env: { KITTY_WINDOW_ID: "1", TERM: "xterm-kitty" }, art: "text" },
  { name: "no-color", env: { NO_COLOR: "1", TERM: "xterm-256color" }, art: "text" },
  { name: "linux-console", env: { TERM: "linux" }, art: "text" },
];

const SEXTANTS = /[\u{1FB00}-\u{1FB3B}]/u;
const TEXT_SPIDER = "(●)";

// The snapshot file: "=== <key> ===" then the frame lines.
function readSnapshots(): Map<string, string> {
  const out = new Map<string, string>();
  let key: string | undefined;
  let lines: string[] = [];
  const flush = () => {
    if (key !== undefined) out.set(key, lines.join("\n").replace(/\n$/, ""));
  };
  for (const line of readFileSync(SNAP_FILE, "utf8").split("\n")) {
    const m = /^=== (.+) ===$/.exec(line);
    if (m) {
      flush();
      key = m[1];
      lines = [];
    } else if (key !== undefined) lines.push(line);
  }
  flush();
  return out;
}

const recorded = new Map<string, string>();

function expectSnapshot(key: string, actual: string): void {
  if (UPDATE) {
    recorded.set(key, actual);
    return;
  }
  const snaps = readSnapshots();
  assert.ok(snaps.has(key), `no snapshot for "${key}": run with UPDATE_SNAPSHOTS=1`);
  assert.equal(actual, snaps.get(key), key);
}

// UPDATE_SNAPSHOTS=1 rewrites the entries this run recorded and keeps the others.
after(() => {
  if (!UPDATE) return;
  const merged = new Map([...(existsSync(SNAP_FILE) ? readSnapshots() : []), ...recorded]);
  const body = [...merged.keys()].sort().map((k) => `=== ${k} ===\n${merged.get(k)}\n`).join("");
  mkdirSync(dirname(SNAP_FILE), { recursive: true });
  writeFileSync(SNAP_FILE, body);
});

const noAnsi = (s: string) => s.replace(/\x1b\[[0-9;]*m/g, "").trimEnd();

// The settled welcome frame at `width` for an environment, as plain lines.
async function welcomeFrame(env: Env, width: number, agentDir: string): Promise<string[]> {
  let now = 0;
  const sched: Scheduler = {
    now: () => now,
    // No timers: the frame is rendered by hand, so nothing animates behind the test.
    setTimer: () => 0,
    clearTimer() {},
  };
  const handlers = new Map<string, Handler>();
  const pi = {
    on(name: string, handler: Handler) {
      handlers.set(name, handler);
    },
    events: { on: () => () => {} },
    exec: async () => ({ code: 1, stdout: "", stderr: "", killed: false, truncated: false }),
    registerCommand() {},
  };
  // PI_CODING_AGENT_DIR points at an empty folder: the usage cache and the login file are read from there.
  createStatusLine(pi as unknown as ExtensionAPI, { scheduler: sched, env: { ...env, PI_CODING_AGENT_DIR: agentDir }, home: agentDir });
  const tui = { terminal: { columns: width, rows: 40 }, requestRender() {} };
  const theme = { fg: (_color: string, s: string) => s, bold: (s: string) => s };
  let header: { render(w: number): string[] } | undefined;
  const ctx = {
    hasUI: true,
    cwd: agentDir,
    model: { id: "claude-haiku-5-5" },
    mode: "tui",
    sessionManager: {
      getBranch: () => [],
      getSessionDir() {
        throw new Error("no session folder");
      },
      getSessionFile() {
        throw new Error("no session file");
      },
    },
    getContextUsage: () => ({ tokens: null, contextWindow: 0, percent: null }),
    getSystemPrompt: () => "",
    ui: {
      setHeader(factory: (tui: unknown, theme: unknown) => { render(w: number): string[] }) {
        header = factory(tui, theme);
      },
      setWorkingVisible() {},
      setWidget() {},
      setFooter() {},
      setEditorComponent() {},
      notify() {},
    },
  } as unknown as ExtensionContext;
  handlers.get("session_start")?.({}, ctx);
  if (!header) throw new Error("no header");
  // The first frame starts the clock. Then the welcome data (sessions, todo, usage) loads from the empty folder.
  header.render(width);
  let lines: string[] = [];
  for (let i = 0; i < 100; i++) {
    await new Promise((r) => setTimeout(r, 10));
    now = HOLD_MS + SETTLED_MS;
    lines = header.render(width).map(noAnsi);
    if (lines.some((l) => l.includes("none open"))) break;
  }
  return lines;
}

describe("welcome per terminal profile", () => {
  let agentDir = "";
  let savedConfig: string | undefined;
  let savedArgv: string[] = [];
  before(() => {
    agentDir = mkdtempSync(join(tmpdir(), "welcome-profiles-"));
    // The status-line icons come from the config and the platform; pin them so the dump is the same everywhere.
    const config = join(agentDir, "config.json");
    writeFileSync(config, JSON.stringify({ "status-line": { icons: "unicode" } }));
    savedConfig = process.env.SPIDAIR_CONFIG;
    process.env.SPIDAIR_CONFIG = config;
    // The info row counts the -e and --append-system-prompt arguments of the launcher: none in a test run.
    savedArgv = process.argv;
    process.argv = [process.argv[0], "welcome-profiles.test"];
  });
  after(() => {
    process.argv = savedArgv;
    if (savedConfig === undefined) delete process.env.SPIDAIR_CONFIG;
    else process.env.SPIDAIR_CONFIG = savedConfig;
    rmSync(agentDir, { recursive: true, force: true });
  });

  for (const profile of PROFILES) {
    for (const width of WIDTHS) {
      test(`${profile.name} at ${width} columns`, async () => {
        const lines = await welcomeFrame(profile.env, width, agentDir);
        const text = lines.join("\n");
        for (const line of lines) assert.ok(strWidth(line) <= width, `${width}: ${line}`);
        if (profile.art === "sextant") assert.ok(SEXTANTS.test(text), "sextant art");
        if (profile.art === "quadrant") assert.ok(!SEXTANTS.test(text), "no sextant art");
        assert.equal(text.includes(TEXT_SPIDER), profile.art === "text", "text-only form exactly when there is no colour");
        expectSnapshot(`${profile.name} ${width}`, lines.join("\n"));
      });
    }
  }
});
