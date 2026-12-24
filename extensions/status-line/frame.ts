// The prompt frame's text rows. Pure: no Pi imports, only pi-tui width helpers.
// A text row is "│" + two spaces, the text, one space and "│". Every row is exactly `width` cells.
import { truncateToWidth, visibleWidth } from "@earendil-works/pi-tui";
import { FRAME_COLS } from "./format.ts";

// The text width of a frame `width` cells wide.
export function textCols(width: number): number {
  return Math.max(0, width - FRAME_COLS);
}

export function frameRow(content: string, width: number, side: string): string {
  const inner = textCols(width);
  const body = visibleWidth(content) > inner ? truncateToWidth(content, inner, "") : content;
  const pad = " ".repeat(inner - visibleWidth(body));
  return `${side}  ${body}${pad} ${side}`;
}
