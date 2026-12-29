// A KWin script (Plasma 6, Wayland): keeps a Chromium window over the Browser tab's part of a terminal window.
// Prototype of the other way to show a real browser (docs/engine/design/browser-tab.md); spidair does not load it.
// PART is what spidair would have to tell: the tab's place in the terminal window, in pixels. `share` is the column's left
// edge as a share of the width, `cell` the width of a cell, `edge` the terminal's own margin.
const PART = { share: 0.36, top: 42, bottom: 115, cell: 9, edge: 2 };
const isTerminal = (w) => /ghostty/.test(w.resourceClass) && w.normalWindow;
const isBrowser = (w) => /chromium/i.test(w.resourceClass) && w.normalWindow;
let terminal = null;
let browser = null;

function place() {
  const c = terminal.clientGeometry;
  const left = PART.edge + PART.cell * Math.round(((c.width - 2 * PART.edge) * PART.share) / PART.cell);
  browser.frameGeometry = {
    x: c.x + left,
    y: c.y + PART.top,
    width: c.width - left - PART.edge,
    height: c.height - PART.top - PART.bottom,
  };
}

function glue() {
  if (!terminal || !browser) return;
  browser.noBorder = true;
  browser.skipTaskbar = browser.skipSwitcher = browser.skipPager = true;
  browser.setMaximize(false, false);
  place();
  terminal.frameGeometryChanged.connect(place);
  terminal.minimizedChanged.connect(() => (browser.minimized = terminal.minimized));
  terminal.desktopsChanged.connect(() => (browser.desktops = terminal.desktops));
  terminal.closed.connect(() => browser.closeWindow());
  // The two come to the front together, the browser on top.
  workspace.windowActivated.connect((w) => {
    if (w === browser) workspace.raiseWindow(terminal);
    if (w === browser || w === terminal) workspace.raiseWindow(browser);
  });
}

for (const w of workspace.windowList()) {
  if (isTerminal(w)) terminal = w;
  if (isBrowser(w)) browser = w;
}
glue();
workspace.windowAdded.connect((w) => {
  if (!browser && isBrowser(w)) {
    browser = w;
    glue();
  }
});
