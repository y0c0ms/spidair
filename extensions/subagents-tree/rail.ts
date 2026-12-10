// Interactive Hybrid Rail TUI component for the right-side subagent view.
// Supports native pi-tui normalized mouse events (click, drag vertical/horizontal dividers,
// independent wheel scrolling) plus keyboard shortcuts when focused, without ever trapping
// the user out of the main chat prompt (nonCapturing overlay + main viewport width reflow).
import type { Theme } from "@earendil-works/pi-coding-agent";
import type { Component, TUI, TuiMouseEvent, TuiMouseEventResult } from "@earendil-works/pi-tui";
import { formatAge, formatTokens } from "../swarm-watch/format.ts";
import {
  clampRailWidthPct,
  clampTreeSplitPct,
  filterSwarmNodes,
  isActiveState,
  layerCount,
  loadTranscript,
  transcriptStamp,
  type RailLayoutConfig,
  type RailState,
  type SwarmNode,
} from "./model.ts";

export interface SwarmRailCallbacks {
  onClose: () => void;
  onSaveLayout: (next: RailLayoutConfig) => void;
  onLayoutPreview?: (next: RailLayoutConfig) => void;
  onToggleLeads?: () => void;
  onUnfocus?: () => void;
}

/** Theme tokens only (spidair-minimal): thinkingText is #B7B0E8, success/error/warning/muted/dim are its palette. */
export type RailColor = "thinkingText" | "muted" | "success" | "error" | "warning";
export interface StateMark {
  glyph: string;
  color: RailColor;
}

/** One glyph per state, all single-width and free of emoji. Tool calls share the working mark (both are live work). */
export function stateMark(state: RailState): StateMark {
  switch (state) {
    case "working":
    case "tool":
    case "manager":
      return { glyph: "●", color: "thinkingText" };
    case "waiting-child":
      return { glyph: "◌", color: "muted" };
    case "idle":
      return { glyph: "○", color: "muted" };
    case "done":
      return { glyph: "✔", color: "success" };
    case "dead":
    case "failed":
      return { glyph: "✖", color: "error" };
    case "stalled":
    case "orphaned":
      return { glyph: "!", color: "warning" };
  }
}

// Right-hand columns of a tree row: timer (own age, right-aligned), then tokens (right-aligned). One gutter space each.
export const TIMER_COL = 6;
export const TOKENS_COL = 5;

function fit(text: string, width: number): string {
  if (width <= 0) return "";
  if (text.length <= width) return text + " ".repeat(width - text.length);
  if (width === 1) return text[0] ?? "";
  return `${text.slice(0, width - 1)}…`;
}

/** Cuts text to width with an ellipsis; never wider than width. */
function cut(text: string, width: number): string {
  if (width <= 0) return "";
  if (text.length <= width) return text;
  if (width === 1) return "…";
  return `${text.slice(0, width - 1)}…`;
}

/** Word-wraps lines at whitespace boundaries so words do not split mid-word unless longer than width. */
export function wrapLines(lines: readonly string[], width: number): string[] {
  if (width <= 4) return [...lines];
  const out: string[] = [];
  for (const raw of lines) {
    if (raw.length <= width) {
      out.push(raw);
      continue;
    }
    const words = raw.split(/(\s+)/);
    let current = "";
    for (const part of words) {
      if (!part) continue;
      if (current.length + part.length <= width) {
        current += part;
        continue;
      }
      if (current.trimEnd()) {
        out.push(current.trimEnd());
        current = "";
      }
      const trimmed = part.trimStart();
      if (trimmed.length <= width) {
        current = trimmed;
      } else {
        let rest = trimmed;
        while (rest.length > width) {
          out.push(rest.slice(0, width));
          rest = rest.slice(width);
        }
        current = rest;
      }
    }
    if (current) out.push(current);
  }
  return out;
}

/** One tree row as plain columns: label fills the left, then the timer and tokens columns. */
export function treeRowCells(node: SwarmNode, selected: boolean, innerW: number, collapsed: boolean): {
  glyph: string; head: string; label: string; pad: string; timer: string; tokens: string;
} {
  const leftW = Math.max(8, innerW - TIMER_COL - TOKENS_COL - 2);
  const prefix = selected ? "▸" : " ";
  const indent = node.depth === 0 ? "" : `${"  ".repeat(node.depth - 1)}└─`;
  const head = `${prefix}${indent}`;
  const room = leftW - head.length - 2; // glyph and its space
  const workers = collapsed && node.workers > 0 ? ` · ${node.workers} ${node.workers === 1 ? "worker" : "workers"}` : "";
  let label: string;
  if (node.name.length + workers.length <= room) label = node.name + workers;
  else if (room - workers.length >= 4) label = cut(node.name, room - workers.length) + workers;
  else label = cut(node.name + workers, room);
  const pad = " ".repeat(Math.max(0, room - label.length));
  const tokValue = collapsed ? node.subtreeTokens : node.tokens;
  const timer = node.ownAgeMs === undefined ? "" : formatAge(node.ownAgeMs);
  const tokens = tokValue !== undefined && tokValue > 0 ? formatTokens(tokValue) : "-";
  return {
    glyph: stateMark(node.state).glyph,
    head,
    label,
    pad,
    timer: timer.padStart(TIMER_COL),
    tokens: tokens.padStart(TOKENS_COL),
  };
}

export class SwarmRailComponent implements Component {
  private nodes: SwarmNode[];
  private leadsMode: boolean;
  private layout: RailLayoutConfig;
  private selectedIndex = 0;
  private treeScroll = 0;
  private txScroll = 0;
  private txFollowBottom = true;
  private filter = "";
  private filterFocused = false;
  private focusPane: "tree" | "tx" = "tree";
  private readonly collapsed = new Set<string>();
  private txCache: { id: string; stamp: string; lines: string[] } | undefined;
  private draggingH = false;
  private draggingV = false;
  private bottomReserve = 5;
  private lastBodyRows = 20;
  private lastTreeRows = 10;
  private lastTreeStartRow = 1;
  private lastDividerRow = 11;
  private lastFilterRow = -1;
  private readonly tui?: TUI;
  private readonly theme?: Theme;
  private readonly cb: SwarmRailCallbacks;

  constructor(
    nodes: SwarmNode[],
    leadsMode: boolean,
    layout: RailLayoutConfig,
    cb: SwarmRailCallbacks,
    tui?: TUI,
    theme?: Theme,
  ) {
    this.nodes = nodes;
    this.leadsMode = leadsMode;
    this.layout = {
      railWidthPct: clampRailWidthPct(layout.railWidthPct),
      treeSplitPct: clampTreeSplitPct(layout.treeSplitPct),
    };
    this.cb = cb;
    this.tui = tui;
    this.theme = theme;
    const activeIdx = nodes.findIndex((n) => n.depth >= 1 && isActiveState(n.state));
    this.selectedIndex = activeIdx >= 0 ? activeIdx : Math.min(1, Math.max(0, nodes.length - 1));
  }

  setBottomReserve(rows: number): void {
    this.bottomReserve = Math.max(4, Math.round(rows));
  }

  getLayout(): RailLayoutConfig {
    return { ...this.layout };
  }

  getFilter(): string {
    return this.filter;
  }

  /** Rows on screen: filtered, minus the rows under a collapsed node. */
  private rows(): SwarmNode[] {
    const visible = filterSwarmNodes(this.nodes, this.filter);
    const hidden = new Set<string>();
    return visible.filter((n) => {
      const parent = n.parentId;
      if (parent !== undefined && (hidden.has(parent) || this.collapsed.has(parent))) {
        hidden.add(n.id);
        return false;
      }
      return true;
    });
  }

  getSelectedNode(): SwarmNode | undefined {
    const visible = this.rows();
    return visible[Math.min(this.selectedIndex, Math.max(0, visible.length - 1))];
  }

  /** Which pane has focus (indigo border). Tab toggles; a click focuses the pane clicked. */
  getFocusPane(): "tree" | "tx" {
    return this.focusPane;
  }

  update(nodes: SwarmNode[], leadsMode: boolean): void {
    const prevId = this.getSelectedNode()?.id;
    const prevIdx = this.selectedIndex;
    this.nodes = nodes;
    this.leadsMode = leadsMode;
    const visible = this.rows();
    if (prevId) {
      const idx = visible.findIndex((n) => n.id === prevId);
      if (idx >= 0) {
        this.selectedIndex = idx;
      } else {
        // Previously selected subagent finished and was removed: advance to the next running subagent.
        const nextRunning = visible.findIndex((n, i) => i >= Math.max(1, prevIdx) && n.depth >= 1);
        const firstRunning = visible.findIndex((n) => n.depth >= 1);
        this.selectedIndex = nextRunning >= 0 ? nextRunning : firstRunning >= 0 ? firstRunning : 0;
        this.txScroll = 0;
        this.txFollowBottom = true;
      }
    }
    this.tui?.requestRender();
  }

  private applyLayout(next: RailLayoutConfig, persist: boolean): void {
    const clamped: RailLayoutConfig = {
      railWidthPct: clampRailWidthPct(next.railWidthPct),
      treeSplitPct: clampTreeSplitPct(next.treeSplitPct),
    };
    const changed =
      clamped.railWidthPct !== this.layout.railWidthPct || clamped.treeSplitPct !== this.layout.treeSplitPct;
    this.layout = clamped;
    if (changed) this.cb.onLayoutPreview?.(this.getLayout());
    if (persist) this.cb.onSaveLayout(this.getLayout());
    this.tui?.requestRender();
  }

  /** Native pi-tui normalized mouse handler: drag dividers, click rows/filter, independent wheel scroll. */
  handleMouse(event: TuiMouseEvent): TuiMouseEventResult | undefined {
    const termCols =
      (this.tui as unknown as { terminal?: { columns?: number } } | undefined)?.terminal?.columns ??
      process.stdout?.columns ??
      120;

    if (event.type === "wheel") {
      const delta = event.wheelDelta ?? 0;
      const step = delta < 0 ? -2 : 2;
      if (event.y < this.lastDividerRow) {
        const visible = this.rows();
        const maxScroll = Math.max(0, visible.length - this.lastTreeRows);
        this.treeScroll = Math.max(0, Math.min(maxScroll, this.treeScroll + step));
      } else {
        this.txFollowBottom = false;
        this.txScroll = Math.max(0, this.txScroll + step);
      }
      return { handled: true, render: true };
    }

    if (event.type === "press" && event.button === "left") {
      // Left vertical border drag (width resize)
      if (event.x <= 1) {
        this.draggingV = true;
        return { handled: true, capture: true, render: false };
      }
      // Horizontal divider drag (tree vs transcript split)
      if (Math.abs(event.y - this.lastDividerRow) <= 1) {
        this.draggingH = true;
        return { handled: true, capture: true, render: false };
      }
      // Click on filter bar -> focus filter for typing
      if (this.lastFilterRow >= 0 && event.y === this.lastFilterRow) {
        this.filterFocused = true;
        this.focusPane = "tree";
        return { handled: true, focus: true, render: true };
      }
      // Click on a tree row -> select that agent
      if (event.y >= this.lastTreeStartRow && event.y < this.lastDividerRow) {
        this.focusPane = "tree";
        const rowOffset = event.y - this.lastTreeStartRow;
        const idx = this.treeScroll + rowOffset;
        const visible = this.rows();
        if (idx >= 0 && idx < visible.length) {
          this.selectedIndex = idx;
          this.txScroll = 0;
          this.txFollowBottom = true;
          this.filterFocused = false;
          this.cb.onUnfocus?.();
          return { handled: true, render: true };
        }
      }
      // Click in the transcript pane -> focus it
      if (event.y > this.lastDividerRow) this.focusPane = "tx";
      return { handled: true, render: true };
    }

    if (event.type === "drag") {
      if (this.draggingV) {
        const desiredCols = Math.max(24, termCols - event.screenX);
        const pct = clampRailWidthPct(Math.round((desiredCols / Math.max(40, termCols)) * 100));
        this.applyLayout({ ...this.layout, railWidthPct: pct }, false);
        return { handled: true, capture: true, render: true };
      }
      if (this.draggingH) {
        const treeRowsDesired = event.y - this.lastTreeStartRow;
        const pct = clampTreeSplitPct(Math.round((treeRowsDesired / Math.max(6, this.lastBodyRows)) * 100));
        this.applyLayout({ ...this.layout, treeSplitPct: pct }, false);
        return { handled: true, capture: true, render: true };
      }
      return undefined;
    }

    if (event.type === "release") {
      if (this.draggingV || this.draggingH) {
        this.draggingV = false;
        this.draggingH = false;
        this.applyLayout(this.layout, true);
        return { handled: true, render: true };
      }
      return undefined;
    }

    return undefined;
  }

  handleInput(data: string): void {
    if (this.filterFocused) {
      if (data === "\x1b" || data === "\r" || data === "\n") {
        if (data === "\x1b") this.filter = "";
        this.filterFocused = false;
        this.selectedIndex = 0;
        this.treeScroll = 0;
        this.cb.onUnfocus?.();
        this.tui?.requestRender();
        return;
      }
      if (data === "\x7f" || data === "\b") {
        this.filter = this.filter.slice(0, -1);
        this.selectedIndex = 0;
        this.treeScroll = 0;
        this.tui?.requestRender();
        return;
      }
      if (data.length === 1 && data >= " " && data <= "~") {
        this.filter += data;
        this.selectedIndex = 0;
        this.treeScroll = 0;
        this.tui?.requestRender();
        return;
      }
      return;
    }

    if (data === "\x1b" || data === "q") {
      if (this.filter) {
        this.filter = "";
        this.selectedIndex = 0;
        this.treeScroll = 0;
        this.tui?.requestRender();
        return;
      }
      this.cb.onClose();
      return;
    }
    if (data === "/") {
      this.filterFocused = true;
      this.tui?.requestRender();
      return;
    }
    if (data === "\t") {
      this.focusPane = this.focusPane === "tree" ? "tx" : "tree";
      this.tui?.requestRender();
      return;
    }
    if (data === " ") {
      const sel = this.getSelectedNode();
      if (sel && sel.depth >= 1 && sel.workers > 0) {
        if (this.collapsed.has(sel.id)) this.collapsed.delete(sel.id);
        else this.collapsed.add(sel.id);
        this.tui?.requestRender();
      }
      return;
    }
    if (data === "\x1b[A" || data === "k") {
      this.moveSelection(-1);
      return;
    }
    if (data === "\x1b[B" || data === "j") {
      this.moveSelection(1);
      return;
    }
    if (data === "\x1b[5~" || data === "K") {
      this.txScroll = Math.max(0, this.txScroll - 3);
      this.tui?.requestRender();
      return;
    }
    if (data === "\x1b[6~" || data === "J") {
      this.txScroll += 3;
      this.tui?.requestRender();
      return;
    }
    if (data === "-" || data === "_") {
      this.applyLayout({ ...this.layout, treeSplitPct: this.layout.treeSplitPct - 5 }, true);
      return;
    }
    if (data === "+" || data === "=") {
      this.applyLayout({ ...this.layout, treeSplitPct: this.layout.treeSplitPct + 5 }, true);
      return;
    }
    if (data === "<" || data === "[") {
      this.applyLayout({ ...this.layout, railWidthPct: this.layout.railWidthPct - 4 }, true);
      return;
    }
    if (data === ">" || data === "]") {
      this.applyLayout({ ...this.layout, railWidthPct: this.layout.railWidthPct + 4 }, true);
      return;
    }
    if (data === "l" && this.cb.onToggleLeads) {
      this.cb.onToggleLeads();
      return;
    }
  }

  private moveSelection(delta: number): void {
    const visible = this.rows();
    if (visible.length === 0) return;
    this.selectedIndex = Math.max(0, Math.min(visible.length - 1, this.selectedIndex + delta));
    this.txScroll = 0;
    if (this.selectedIndex < this.treeScroll) this.treeScroll = this.selectedIndex;
    if (this.selectedIndex >= this.treeScroll + this.lastTreeRows) {
      this.treeScroll = this.selectedIndex - this.lastTreeRows + 1;
    }
    this.tui?.requestRender();
  }

  invalidate(): void {
    // stateless render
  }

  render(width: number): string[] {
    const w = Math.max(24, width);
    const innerW = w - 3; // left border + 1 char left pad + 1 char right margin so tags/tokens never clip
    const termRows =
      (this.tui as unknown as { terminal?: { rows?: number } } | undefined)?.terminal?.rows ??
      (typeof process.stdout?.rows === "number" && process.stdout.rows > 12 ? process.stdout.rows : 32);
    const totalRows = Math.max(12, termRows - this.bottomReserve);

    const visible = this.rows();
    const showSearch = this.filterFocused || this.filter.length > 0 || this.nodes.length > 8;

    // No top status header line: Manager starts directly at row 0 (or row 1 when filter bar is visible).
    const chromeRows = (showSearch ? 1 : 0) + 1 + 1;
    const bodyRows = Math.max(8, totalRows - chromeRows);
    this.lastBodyRows = bodyRows;

    // Tree height is strictly governed by layout.treeSplitPct — filtering never shifts the divider.
    const treeRows = Math.max(3, Math.min(bodyRows - 3, Math.round((bodyRows * this.layout.treeSplitPct) / 100)));
    const txRows = Math.max(3, bodyRows - treeRows);
    this.lastTreeRows = treeRows;
    this.lastFilterRow = showSearch ? 0 : -1;
    this.lastTreeStartRow = showSearch ? 1 : 0;
    this.lastDividerRow = this.lastTreeStartRow + treeRows;

    if (this.selectedIndex >= visible.length) this.selectedIndex = Math.max(0, visible.length - 1);
    const maxTreeScroll = Math.max(0, visible.length - treeRows);
    if (this.treeScroll > maxTreeScroll) this.treeScroll = maxTreeScroll;

    const out: string[] = [];
    const fg = (token: string, text: string) =>
      this.theme ? this.theme.fg(token as Parameters<Theme["fg"]>[0], text) : text;
    const bold = (text: string) => (this.theme ? this.theme.bold(text) : text);
    // Indigo (theme border, #5B6EE1) on the focused pane only; the other pane keeps the dim border.
    const bar = (pane: "tree" | "tx") => fg(this.focusPane === pane ? "border" : "borderMuted", "│");
    const treeBar = bar("tree");
    const txBar = bar("tx");
    const boxLine = (text: string, colorToken?: string) => {
      const fitted = fit(text, innerW);
      return `${treeBar} ${colorToken ? fg(colorToken, fitted) : fitted}`;
    };
    const leftW = innerW - TIMER_COL - TOKENS_COL - 2;

    // 1. Optional filter bar (only shown when >8 agents or active filter)
    if (showSearch) {
      const countStr = `${visible.length}/${this.nodes.length}↕`;
      const prompt = this.filterFocused ? `/ ${this.filter}▎` : this.filter ? `/ ${this.filter}` : `/ filter...`;
      const maxPrompt = Math.max(4, innerW - countStr.length - 1);
      const shownPrompt = prompt.slice(0, maxPrompt);
      const fGap = Math.max(1, innerW - shownPrompt.length - countStr.length);
      out.push(`${treeBar} ${fg(this.filterFocused ? "accent" : "dim", shownPrompt)}${" ".repeat(fGap)}${fg("dim", countStr)}`);
    }

    // 2. Tree viewport (strictly treeRows lines). Columns: label | timer (right) | tokens (right). Never wraps.
    const slice = visible.slice(this.treeScroll, this.treeScroll + treeRows);
    for (let i = 0; i < treeRows; i++) {
      const node = slice[i];
      if (!node) {
        out.push(boxLine(i === 0 && visible.length === 0 ? "(no matching agents)" : "", "dim"));
        continue;
      }
      const absIdx = this.treeScroll + i;
      const isSel = absIdx === this.selectedIndex;
      // Dead and orphaned rows are dim as a whole. Dead keeps the red cross; orphaned is the warning '!' (no work, no error).
      const cells = treeRowCells(node, isSel, innerW, this.collapsed.has(node.id));
      const mark = stateMark(node.state);
      const dim = node.state === "dead" || node.state === "orphaned";
      const headText = fg(isSel && !dim ? "accent" : dim ? "dim" : "muted", cells.head);
      const glyph = fg(mark.color, cells.glyph);
      const labelText = dim
        ? fg("dim", cells.label + cells.pad)
        : isSel
          ? bold(fg("accent", cells.label + cells.pad))
          : cells.label + cells.pad;
      const timerTok = node.state === "stalled" ? "warning" : "dim";
      const timerText = fg(timerTok, cells.timer);
      const tokText = fg("dim", cells.tokens);
      out.push(`${treeBar} ${headText}${glyph} ${labelText} ${timerText} ${tokText}`);
    }

    // 3. Horizontal divider (draggable)
    const divLabel = ` ${this.layout.treeSplitPct}% `;
    const side = Math.max(1, Math.floor((innerW - divLabel.length) / 2));
    const divLine = `${"─".repeat(side)}${divLabel}${"─".repeat(Math.max(1, innerW - side - divLabel.length))}`;
    out.push(fg("borderMuted", `├${fit(divLine, innerW + 1)}`));

    // 4. Selected agent transcript header
    const sel = this.getSelectedNode();
    const selMark = sel ? stateMark(sel.state) : undefined;
    const txHead = sel ? `${sel.name}${sel.model ? ` (${sel.model})` : ""}` : "no agent selected";
    const headGlyph = selMark ? fg(selMark.color, selMark.glyph) : "";
    out.push(`${txBar} ${headGlyph}${headGlyph ? " " : ""}${bold(fg("accent", fit(txHead, innerW - (headGlyph ? 2 : 0))))}`);

    // 5. Selected agent live transcript (themed like main chat, word-wrapped, independent scroll)
    const styledWrapped: string[] = [];
    if (sel) {
      for (const rawLine of this.transcriptOf(sel)) {
        const prefixKind =
          rawLine.startsWith("› ")
            ? "› "
            : rawLine.startsWith("● ")
              ? "● "
              : rawLine.startsWith("  └") || rawLine.startsWith("  [")
                ? "  └"
                : rawLine.startsWith("✕ ")
                  ? "✕ "
                  : "";
        for (const wLine of wrapLines([rawLine], innerW)) {
          const fitted = fit(wLine, innerW);
          if (prefixKind === "› ") styledWrapped.push(fg("accent", fitted));
          else if (prefixKind === "● ") styledWrapped.push(bold(fg("success", fitted)));
          else if (prefixKind === "  └") styledWrapped.push(fg("dim", fitted));
          else if (prefixKind === "✕ ") styledWrapped.push(fg("error", fitted));
          else styledWrapped.push(fitted);
        }
      }
    }
    const maxTxScroll = Math.max(0, styledWrapped.length - txRows);
    if (this.txFollowBottom) this.txScroll = maxTxScroll;
    if (this.txScroll >= maxTxScroll) {
      this.txScroll = maxTxScroll;
      this.txFollowBottom = true;
    }
    const txSlice = styledWrapped.slice(this.txScroll, this.txScroll + txRows);
    for (let i = 0; i < txRows; i++) {
      out.push(`${txBar} ${txSlice[i] ?? " ".repeat(innerW)}`);
    }
    return out;
  }

  /** Transcript of the selected row, re-read only when its files change (render runs on every frame). */
  private transcriptOf(node: SwarmNode): string[] {
    const stamp = transcriptStamp(node);
    if (this.txCache && this.txCache.id === node.id && this.txCache.stamp === stamp) return this.txCache.lines;
    const lines = loadTranscript(node);
    this.txCache = { id: node.id, stamp, lines };
    return lines;
  }
}
