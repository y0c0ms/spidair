// Design B: a tool call and its result drawn as one box. Pi renders the call and the result as two components, one
// under the other, so the box is drawn in parts: the call draws the top border (its header inside it) and any
// rows under the header; the result draws its rows and the bottom border. A running call has no bottom yet: the
// box is open until the result arrives. The border colour is the state: accent running, success ok, error failed,
// warning interrupted. Lines are cut, never wrapped, so the right border stays straight.
import type { Component } from "@earendil-works/pi-tui";
import { truncateToWidth, visibleWidth } from "@earendil-works/pi-tui";

// open: top + rows + a dashed bottom, for a call still streaming in (no result component yet).
export type CardPart = "top" | "side" | "bottom" | "open";
export type CardTone = "accent" | "success" | "error" | "warning";

export interface CardOptions {
  part: CardPart;
  // Painted lines: the header first for "top", then body rows.
  lines: string[];
  pad: number;
  border: (s: string) => string;
  // A blank line above the card (the space between blocks).
  blankBefore?: boolean;
}

export const CARD_MIN_WIDTH = 24;

// Control characters other than ESC (colour codes) move the cursor: a CR from a CRLF file sends it back to the start
// of the row, the padding then overwrites the text and the right border lands mid-row. Tabs become 4 spaces, the
// rest go.
export function cleanCardLine(s: string): string {
  return s.replace(/\t/g, "    ").replace(/[\x00-\x08\x0a-\x1a\x1c-\x1f\x7f]/g, "");
}

// The lines of one card part at a width. Pure, for tests.
export function cardLines(o: CardOptions, width: number): string[] {
  const pad = " ".repeat(o.pad);
  const w = Math.max(CARD_MIN_WIDTH, width - o.pad);
  const inner = w - 4;
  const out: string[] = o.blankBefore ? [" "] : [];
  const fit = (s: string) => {
    const cut = truncateToWidth(cleanCardLine(s), inner, "…");
    return cut + " ".repeat(Math.max(0, inner - visibleWidth(cut)));
  };
  const side = (s: string) => `${pad}${o.border("│")} ${fit(s)} ${o.border("│")}`;
  let body = o.lines;
  if (o.part === "top" || o.part === "open") {
    const head = truncateToWidth(cleanCardLine(o.lines[0] ?? ""), w - 6, "…");
    const fill = Math.max(0, w - 5 - visibleWidth(head));
    out.push(`${pad}${o.border("╭─")} ${head} ${o.border(`${"─".repeat(fill)}╮`)}`);
    body = o.lines.slice(1);
  }
  for (const line of body) out.push(side(line));
  if (o.part === "bottom") out.push(`${pad}${o.border(`╰${"─".repeat(w - 2)}╯`)}`);
  if (o.part === "open") out.push(`${pad}${o.border(`╰${"┄".repeat(w - 2)}╯`)}`);
  return out;
}

// The lines are fixed at construction (a new state builds a new Card), so a render is cached per width: Pi renders
// the whole transcript on each frame, keypresses included, and 300 uncached cards cost ~65 ms a frame.
export class Card implements Component {
  private readonly o: CardOptions;
  private cacheWidth = -1;
  private cache: string[] = [];
  constructor(o: CardOptions) {
    this.o = o;
  }
  render(width: number): string[] {
    if (width !== this.cacheWidth) {
      this.cache = cardLines(this.o, width);
      this.cacheWidth = width;
    }
    return this.cache;
  }
  invalidate(): void {
    this.cacheWidth = -1;
  }
}
