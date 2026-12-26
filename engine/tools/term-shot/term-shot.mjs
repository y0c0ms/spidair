#!/usr/bin/env node
// Terminal screenshots for visual checks of the TUI (welcome screen, boot animation, side tabs).
// Runs a command in a pseudo-terminal of the given size, reads the screen at the given times (ms after start),
// and renders each screen to PNG: an HTML page (truecolor cells as spans) screenshotted by headless Edge/Chrome.
// Block, quadrant, shade and sextant glyphs (U+2580-259F, U+1FB00-1FB3B) and light box-drawing lines are drawn
// as CSS boxes, so the font does not matter for them.
//
// usage: node engine/tools/term-shot/term-shot.mjs [options] -- <command> [args...]
//   --cols N         terminal columns (default 100)
//   --rows N         terminal rows (default 30)
//   --at T1,T2,...   capture times in ms after start (default 1000)
//   --out PREFIX     output prefix; writes PREFIX-<T>.png (default .cache/shots/shot)
//   --cell WxH       cell size in px (default 12x24)
//   --font NAME      CSS font family for text (default "Cascadia Mono", Consolas)
//   --fg / --bg      default colours (default #cccccc / #0c0c0c)
//   --cursor         draw the cursor
//   --text           also write PREFIX-<T>.txt (plain screen text)
//   --html           keep PREFIX-<T>.html
//   --browser PATH   browser binary (default: env TERM_SHOT_BROWSER, then Edge, then Chrome)
//   --input S@T      write S to the terminal at T ms (repeatable; \r \n \x1b escapes are decoded)
// example:
//   node engine/tools/term-shot/term-shot.mjs --cols 100 --rows 30 --at 500,1500,3000 --out .cache/shots/boot -- spidair
//   -> .cache/shots/boot-500.png, boot-1500.png, boot-3000.png
// The command gets TERM=xterm-256color and COLORTERM=truecolor. On Windows it runs under ConPTY; a bare name
// is looked up on PATH (.exe, .cmd, .bat; .cmd/.bat go through cmd.exe).
// Deps (`npm ci` in this folder): @lydell/node-pty (prebuilt pty), @xterm/headless (terminal emulator).
import { createRequire } from "node:module";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, dirname, extname, join, resolve } from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath, pathToFileURL } from "node:url";

const require = createRequire(import.meta.url);

// ---------- colours ----------

// Campbell (Windows Terminal) for 0-15.
const BASE16 = [
  "#0c0c0c", "#c50f1f", "#13a10e", "#c19c00", "#0037da", "#881798", "#3a96dd", "#cccccc",
  "#767676", "#e74856", "#16c60c", "#f9f1a5", "#3b78ff", "#b4009e", "#61d6d6", "#f2f2f2",
];

export function paletteColor(i) {
  if (i < 16) return BASE16[i];
  const hex = (n) => n.toString(16).padStart(2, "0");
  if (i < 232) {
    const v = [0, 95, 135, 175, 215, 255];
    const n = i - 16;
    return "#" + hex(v[Math.floor(n / 36)]) + hex(v[Math.floor(n / 6) % 6]) + hex(v[n % 6]);
  }
  const g = 8 + (i - 232) * 10;
  return "#" + hex(g) + hex(g) + hex(g);
}

const rgbHex = (n) => "#" + n.toString(16).padStart(6, "0");

// ---------- glyphs drawn as boxes ----------

// Each glyph is a list of [x, y, w, h] in cell fractions, plus an optional fill opacity (shades).
const GLYPHS = new Map();
{
  const put = (cp, rects, alpha = 1) => GLYPHS.set(String.fromCodePoint(cp), { rects, alpha });
  put(0x2580, [[0, 0, 1, 1 / 2]]);
  for (let n = 1; n <= 8; n++) put(0x2580 + n, [[0, 1 - n / 8, 1, n / 8]]); // ▁..█
  for (let n = 7; n >= 1; n--) put(0x2589 + (7 - n), [[0, 0, n / 8, 1]]); // ▉..▏
  put(0x2590, [[1 / 2, 0, 1 / 2, 1]]);
  put(0x2591, [[0, 0, 1, 1]], 0.25);
  put(0x2592, [[0, 0, 1, 1]], 0.5);
  put(0x2593, [[0, 0, 1, 1]], 0.75);
  put(0x2594, [[0, 0, 1, 1 / 8]]);
  put(0x2595, [[7 / 8, 0, 1 / 8, 1]]);
  const UL = [0, 0, 0.5, 0.5], UR = [0.5, 0, 0.5, 0.5], LL = [0, 0.5, 0.5, 0.5], LR = [0.5, 0.5, 0.5, 0.5];
  const quads = [[LL], [LR], [UL], [UL, LL, LR], [UL, LR], [UL, UR, LL], [UL, UR, LR], [UR], [UR, LL], [UR, LL, LR]];
  quads.forEach((r, i) => put(0x2596 + i, r));
  // Sextants: bit k = cell (k % 2, floor(k / 2)) of a 2x3 grid; 0, 21 (▌), 42 (▐) and 63 (█) are not in the block.
  let cp = 0x1fb00;
  for (let bits = 1; bits < 63; bits++) {
    if (bits === 21 || bits === 42) continue;
    const rects = [];
    for (let k = 0; k < 6; k++) if (bits & (1 << k)) rects.push([(k % 2) / 2, Math.floor(k / 2) / 3, 1 / 2, 1 / 3]);
    put(cp++, rects);
  }
  // Light box drawing (rounded corners drawn square), so borders join across rows whatever the line height.
  const tw = 0.12, th = 0.06;
  const seg = {
    L: [0, 0.5 - th / 2, 0.5 + tw / 2, th], R: [0.5 - tw / 2, 0.5 - th / 2, 0.5 + tw / 2, th],
    U: [0.5 - tw / 2, 0, tw, 0.5 + th / 2], D: [0.5 - tw / 2, 0.5 - th / 2, tw, 0.5 + th / 2],
  };
  const box = { 0x2500: "LR", 0x2502: "UD", 0x250c: "RD", 0x2510: "LD", 0x2514: "RU", 0x2518: "LU", 0x251c: "UDR",
    0x2524: "UDL", 0x252c: "LRD", 0x2534: "LRU", 0x253c: "LRUD", 0x256d: "RD", 0x256e: "LD", 0x256f: "LU", 0x2570: "RU" };
  for (const [c, s] of Object.entries(box)) put(+c, [...s].map((k) => seg[k]));
}
export const glyphRects = (ch) => GLYPHS.get(ch);

// ---------- screen model ----------

/** Read the visible screen of an xterm Terminal into rows of cells. */
export function readScreen(term) {
  const buf = term.buffer.active;
  const rows = [];
  const cell = buf.getNullCell();
  for (let y = 0; y < term.rows; y++) {
    const line = buf.getLine(buf.viewportY + y);
    const row = [];
    for (let x = 0; x < term.cols; x++) {
      const c = line?.getCell(x, cell);
      if (!c) { row.push({ ch: " ", width: 1 }); continue; }
      const width = c.getWidth();
      if (width === 0) continue; // trailing half of a wide char
      const fg = c.isFgRGB() ? rgbHex(c.getFgColor()) : c.isFgPalette() ? paletteColor(c.getFgColor()) : null;
      const bg = c.isBgRGB() ? rgbHex(c.getBgColor()) : c.isBgPalette() ? paletteColor(c.getBgColor()) : null;
      row.push({
        ch: c.getChars() || " ", width, fg, bg,
        bold: !!c.isBold(), dim: !!c.isDim(), italic: !!c.isItalic(), underline: !!c.isUnderline(),
        strike: !!c.isStrikethrough(), inverse: !!c.isInverse(), invisible: !!c.isInvisible(),
      });
    }
    rows.push(row);
  }
  return { cols: term.cols, rows, cursor: { x: buf.cursorX, y: buf.cursorY } };
}

export function createTerminal(cols, rows) {
  const { Terminal } = require("@xterm/headless");
  return new Terminal({ cols, rows, allowProposedApi: true, scrollback: 0 });
}

/** Parse an ANSI string into a screen (used by the tests and for quick previews). */
export async function ansiToScreen(ansi, { cols = 80, rows = 24 } = {}) {
  const term = createTerminal(cols, rows);
  await new Promise((r) => term.write(ansi.replace(/\r?\n/g, "\r\n"), r));
  const screen = readScreen(term);
  term.dispose();
  return screen;
}

export function screenText(screen) {
  return screen.rows.map((r) => r.map((c) => c.ch).join("").trimEnd()).join("\n").replace(/\n+$/, "") + "\n";
}

// ---------- HTML ----------

const esc = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

function hexAlpha(hex, a) {
  const n = parseInt(hex.slice(1), 16);
  return `rgba(${n >> 16},${(n >> 8) & 255},${n & 255},${a})`;
}

/** Render a screen to a standalone HTML page sized cols*cellW x rows*cellH. */
export function screenToHtml(screen, opts = {}) {
  const { cellW = 12, cellH = 24, fg: dfg = "#cccccc", bg: dbg = "#0c0c0c", font = '"Cascadia Mono", Consolas, monospace', cursor = false } = opts;
  const fontSize = Math.round(cellH * 0.78);
  const out = [];
  screen.rows.forEach((row, y) => {
    out.push(`<div class="r">`);
    let x = 0;
    let blank = null; // run of blank cells with the same background
    const flush = () => { if (blank) { out.push(`<span class="c" style="width:${blank.n * cellW}px${blank.bg ? `;background:${blank.bg}` : ""}"></span>`); blank = null; } };
    for (const c of row) {
      let fg = c.fg ?? dfg, bg = c.bg;
      if (c.inverse) { [fg, bg] = [bg ?? dbg, c.fg ?? dfg]; }
      if (c.dim) fg = hexAlpha(fg, 0.55);
      const isCursor = cursor && y === screen.cursor.y && x === screen.cursor.x;
      if (isCursor) { [fg, bg] = [bg ?? dbg, c.fg ?? dfg]; }
      const ch = c.invisible ? " " : c.ch;
      if (ch === " " && !c.underline && !c.strike) {
        const key = bg ?? "";
        if (blank && blank.bg === key) blank.n += c.width; else { flush(); blank = { bg: key, n: c.width }; }
        x += c.width;
        continue;
      }
      flush();
      const style = [`width:${c.width * cellW}px`];
      if (bg) style.push(`background:${bg}`);
      const glyph = GLYPHS.get(ch);
      if (glyph) {
        const fill = glyph.alpha < 1 ? hexAlpha(fg.startsWith("#") ? fg : dfg, glyph.alpha) : fg;
        const boxes = glyph.rects.map(([gx, gy, gw, gh]) =>
          `<i style="left:${+(gx * 100).toFixed(3)}%;top:${+(gy * 100).toFixed(3)}%;width:${+(gw * 100).toFixed(3)}%;height:${+(gh * 100).toFixed(3)}%;background:${fill}"></i>`).join("");
        out.push(`<span class="c g" style="${style.join(";")}">${boxes}</span>`);
      } else {
        style.push(`color:${fg}`);
        if (c.bold) style.push("font-weight:700");
        if (c.italic) style.push("font-style:italic");
        const deco = [c.underline && "underline", c.strike && "line-through"].filter(Boolean).join(" ");
        if (deco) style.push(`text-decoration:${deco}`);
        out.push(`<span class="c" style="${style.join(";")}">${esc(ch)}</span>`);
      }
      x += c.width;
    }
    flush();
    out.push(`</div>`);
  });
  const w = screen.cols * cellW, h = screen.rows.length * cellH;
  return `<!doctype html><html><head><meta charset="utf-8"><style>
html,body{margin:0;padding:0;background:${dbg};overflow:hidden}
#t{width:${w}px;height:${h}px;color:${dfg};font:${fontSize}px/${cellH}px ${font};font-variant-ligatures:none}
.r{display:flex;height:${cellH}px}
.c{display:inline-block;flex:none;height:${cellH}px;text-align:center;overflow:visible;position:relative;white-space:pre}
.g i{position:absolute;display:block}
</style></head><body><div id="t">
${out.join("")}</div></body></html>
`;
}

// ---------- browser ----------

export function findBrowser(explicit) {
  const candidates = [
    explicit, process.env.TERM_SHOT_BROWSER,
    "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
    "C:/Program Files/Microsoft/Edge/Application/msedge.exe",
    "C:/Program Files/Google/Chrome/Application/chrome.exe",
    "/usr/bin/microsoft-edge", "/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  ].filter(Boolean);
  const found = candidates.find((p) => existsSync(p));
  if (!found) throw new Error("no Edge/Chrome found; pass --browser or set TERM_SHOT_BROWSER");
  return found;
}

function screenshot(browser, htmlPath, pngPath, w, h, profile) {
  execFileSync(browser, [
    "--headless=new", "--disable-gpu", "--hide-scrollbars", "--no-first-run", "--no-default-browser-check",
    "--force-device-scale-factor=1", `--user-data-dir=${profile}`,
    `--window-size=${w},${h}`, `--screenshot=${resolve(pngPath)}`, pathToFileURL(resolve(htmlPath)).href,
  ], { stdio: "ignore", timeout: 60000 });
  if (!existsSync(pngPath)) throw new Error(`browser did not write ${pngPath}`);
}

// ---------- pty ----------

function resolveCommand(cmd, args) {
  if (process.platform !== "win32" || /[\\/]/.test(cmd) && existsSync(cmd)) return [cmd, args];
  const exts = extname(cmd) ? [""] : [".exe", ".cmd", ".bat", ".com"];
  for (const dir of (process.env.PATH ?? "").split(delimiter)) {
    for (const ext of exts) {
      const p = join(dir, cmd + ext);
      if (dir && existsSync(p)) {
        return /\.(cmd|bat)$/i.test(p) ? [process.env.ComSpec ?? "cmd.exe", ["/d", "/c", p, ...args]] : [p, args];
      }
    }
  }
  return [cmd, args];
}

const unescape = (s) => s.replace(/\\(x[0-9a-fA-F]{2}|r|n|t|e|\\)/g, (_, e) =>
  e === "r" ? "\r" : e === "n" ? "\n" : e === "t" ? "\t" : e === "e" ? "\x1b" : e === "\\" ? "\\" : String.fromCharCode(parseInt(e.slice(1), 16)));

export function parseArgs(argv) {
  const o = { cols: 100, rows: 30, at: [1000], out: ".cache/shots/shot", cellW: 12, cellH: 24, inputs: [], command: [] };
  const sep = argv.indexOf("--");
  const opts = sep < 0 ? argv : argv.slice(0, sep);
  o.command = sep < 0 ? [] : argv.slice(sep + 1);
  for (let i = 0; i < opts.length; i++) {
    const a = opts[i], v = () => opts[++i];
    if (a === "--cols") o.cols = +v();
    else if (a === "--rows") o.rows = +v();
    else if (a === "--at") o.at = v().split(",").map(Number).sort((x, y) => x - y);
    else if (a === "--out") o.out = v();
    else if (a === "--cell") [o.cellW, o.cellH] = v().split("x").map(Number);
    else if (a === "--font") o.font = v();
    else if (a === "--fg") o.fg = v();
    else if (a === "--bg") o.bg = v();
    else if (a === "--cursor") o.cursor = true;
    else if (a === "--text") o.text = true;
    else if (a === "--html") o.html = true;
    else if (a === "--browser") o.browser = v();
    else if (a === "--input") { const s = v(), k = s.lastIndexOf("@"); o.inputs.push({ data: unescape(s.slice(0, k)), at: +s.slice(k + 1) }); }
    else throw new Error(`unknown option ${a}`);
  }
  if (!o.command.length) throw new Error("missing command after --");
  if (o.at.some((t) => !Number.isFinite(t) || t < 0)) throw new Error("--at takes ms values, e.g. 500,1500");
  return o;
}

async function main() {
  const o = parseArgs(process.argv.slice(2));
  const browser = findBrowser(o.browser);
  const pty = require("@lydell/node-pty");
  const term = createTerminal(o.cols, o.rows);
  const [file, args] = resolveCommand(o.command[0], o.command.slice(1));
  const env = { ...process.env, TERM: "xterm-256color", COLORTERM: "truecolor" };
  const p = pty.spawn(file, args, { name: "xterm-256color", cols: o.cols, rows: o.rows, cwd: process.cwd(), env });
  let exited = null;
  let onExited;
  const exitedP = new Promise((r) => (onExited = r));
  p.onData((d) => term.write(d));
  p.onExit((e) => { exited = e; onExited(); });
  term.onData((d) => { if (!exited) p.write(d); }); // answers to terminal queries (DA, cursor position)
  const t0 = Date.now();
  for (const i of o.inputs) setTimeout(() => { if (!exited) p.write(i.data); }, i.at);

  mkdirSync(dirname(resolve(o.out)), { recursive: true });
  const profile = mkdtempSync(join(tmpdir(), "term-shot-"));
  const w = o.cols * o.cellW, h = o.rows * o.cellH;
  const shots = [];
  let exitedEarly = null;
  try {
    for (const at of o.at) {
      const wait = t0 + at - Date.now();
      if (wait > 0) await new Promise((r) => setTimeout(r, wait));
      await new Promise((r) => term.write("", r));
      shots.push({ at, screen: readScreen(term) });
    }
  } finally {
    exitedEarly = exited;
    if (!exited) try { p.kill(); } catch {}
  }
  // Let the pty close before launching the browser: on Windows a browser started while the ConPTY pipes are still
  // open inherits them and process.exit then hangs.
  await Promise.race([exitedP, new Promise((r) => setTimeout(r, 3000))]);
  await new Promise((r) => setTimeout(r, 100));
  for (const { at, screen } of shots) {
    const base = `${o.out}-${at}`;
    writeFileSync(`${base}.html`, screenToHtml(screen, o));
    if (o.text) writeFileSync(`${base}.txt`, screenText(screen));
    screenshot(browser, `${base}.html`, `${base}.png`, w, h, profile);
    if (!o.html) rmSync(`${base}.html`);
    console.log(`${base}.png`);
  }
  try { rmSync(profile, { recursive: true, force: true }); } catch {}
  if (exitedEarly) console.log(`(command exited with code ${exitedEarly.exitCode} before the last capture)`);
  process.exit(0);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((e) => { console.error(`term-shot: ${e.message}`); process.exit(1); });
}
