// The prompt editor with the status line in its own frame.
// Mechanism: ctx.ui.setEditorComponent with a CustomEditor subclass (docs/extensions.md "Custom Editor").
// The editor keeps every normal behaviour: multi-line, history, paste, autocomplete, @ mentions and slash commands.
// Only the borders and the text rows change. The top and bottom borders come from `borders`, and each text row is
// wrapped in the frame (frame.ts). Pi's own top border is replaced by a marker, so no line hangs below the box.
// The mascot is not here: it is a widget above the editor (index.ts, ctx.ui.setWidget with placement aboveEditor).
//
// Where Enter goes (pi-tui editor.js): Enter runs handleInput -> submitValue() -> this.onSubmit(text). With the
// autocomplete popup open, Enter first applies the pick ("/login" becomes "/login "), then falls through to the same
// submitValue(). So every submit, typed or picked, reaches onSubmit. The frame intercepts onSubmit, not handleInput.
import { CustomEditor, type KeybindingsManager } from "@earendil-works/pi-coding-agent";
import { matchesKey, type EditorTheme, type TUI } from "@earendil-works/pi-tui";
import { FRAME_COLS } from "./format.ts";
import { frameRow, textCols } from "./frame.ts";
import { pasteAsPlaceholders } from "../_shared/image-placeholders.ts";
import { clearPastes, recordPaste, submitPastes } from "../_shared/paste-registry.ts";
import { statSync } from "node:fs";

const isImageFile = (absolute: string): boolean => {
  try {
    return statSync(absolute).isFile();
  } catch {
    return false;
  }
};

// Pi's bottom border is swapped for this marker so render() can find where the text rows end.
const BOTTOM_MARK = "\u0000spidair-frame-bottom";

export interface SlashCommand {
  name: "model" | "switch" | "login" | "settings";
  arg: string;
}

// `/model` (alias `/models`), `/switch`, `/login` and `/settings`, with an optional argument. Anything else is an ordinary prompt.
export function slashCommand(text: string): SlashCommand | undefined {
  const match = /^\/(models?|switch|login|settings)(?:\s+(.*))?$/.exec(text.trim());
  if (!match) return undefined;
  const word = match[1];
  const name = word === "models" ? "model" : word;
  if (name !== "model" && name !== "switch" && name !== "login" && name !== "settings") return undefined;
  return { name, arg: (match[2] ?? "").trim() };
}

export interface FrameOptions {
  // The top and bottom border lines for a terminal of `width` cells.
  borders(width: number): [string, string];
  // The glyph at the start and end of each text row.
  side: string;
  // Called on submit of a command we own. Return true when it was handled and must not reach Pi's handler.
  slash?(command: SlashCommand, editor: FrameEditor): boolean;
  // Called on the model-selector key (app.model.select, ctrl+l). Pi's own selector is not opened when this is set.
  models?(editor: FrameEditor): void;
  // Called when the editor text changes by typing or paste (not on submit, not on cursor moves).
  edited?(): void;
  // Called on alt+1..alt+9. Return true when it was handled (the welcome screen's resume keys); otherwise the key
  // goes on to Pi (extension shortcuts, the editor).
  altDigit?(n: number, editor: FrameEditor): boolean;
  // A click on the top border at column x of a frame `width` wide. Return true when it was handled (the
  // "↓ new below" hint jumps to the end of the transcript).
  topBorderClick?(x: number, width: number): boolean;
}

const ALT_DIGITS = [1, 2, 3, 4, 5, 6, 7, 8, 9];

export class FrameEditor extends CustomEditor {
  readonly options: FrameOptions;
  readonly keys: KeybindingsManager;
  // Pi's submit handler, set by the host through `onSubmit`. Command lines we own never reach it.
  builtInSubmit: ((text: string) => void) | undefined;

  constructor(tui: TUI, theme: EditorTheme, keybindings: KeybindingsManager, options: FrameOptions) {
    super(tui, theme, keybindings);
    this.keys = keybindings;
    this.options = options;
    // The host assigns onSubmit (interactive-mode.js). That assignment is kept as builtInSubmit, and the property
    // read by Pi's editor is a wrapper that checks our commands first.
    Object.defineProperty(this, "onSubmit", {
      configurable: true,
      enumerable: true,
      get: () => (text: string) => this.submitLine(text),
      set: (fn: ((text: string) => void) | undefined) => {
        this.builtInSubmit = fn;
      },
    });
  }

  // A command we handle never reaches Pi, so its pastes are dropped here. Any other submit keeps its pastes for the
  // input handler (extensions/paste-file), which takes them.
  submitLine(text: string): void {
    const command = slashCommand(text);
    if (command && this.options.slash?.(command, this)) {
      clearPastes();
      return;
    }
    submitPastes();
    this.builtInSubmit?.(text);
  }

  // Pi pastes a clipboard image as its file path (interactive-mode handleClipboardPaste). That path is shown as
  // [Image #N] instead. The file is kept in the placeholder registry and sent to the model at submit.
  insertTextAtCursor(text: string): void {
    const placed = pasteAsPlaceholders(text, this.getText(), isImageFile);
    if (placed) {
      super.insertTextAtCursor(placed.insert);
      return;
    }
    super.insertTextAtCursor(text);
  }

  // Pi's bracketed-paste path (pi-tui editor). The text is recorded for paste-file, then Pi pastes it as usual. Pi
  // declares handlePaste private in its types, so the override is checked at runtime only (the repo has no tsc step).
  handlePaste(pastedText: string): void {
    recordPaste(pastedText);
    super.handlePaste(pastedText);
  }

  // Pi embeds its "Working" text in this editor's top border. The bottom row already shows the spinner and
  // elapsed time, so the embedded text is dropped here.
  setWorkingStatusIndicator(_indicator: unknown): void {
    super.setWorkingStatusIndicator(undefined);
  }

  render(width: number): string[] {
    if (width <= FRAME_COLS) return super.render(width);
    // The base render lays out the text at the text width: top border, text rows, bottom marker, autocomplete.
    const body = super.render(textCols(width));
    const end = body.indexOf(BOTTOM_MARK);
    if (end < 0) return body;
    const [top, bottom] = this.options.borders(width);
    const rows = body.slice(1, end).map((row) => frameRow(row, width, this.options.side));
    // Autocomplete rows sit below the frame, indented to the text column.
    const below = body.slice(end + 1).map((row) => `   ${row}`);
    return [top, ...rows, bottom, ...below];
  }

  // Clicks on the frame's top border (row 0) go to topBorderClick; everything else is the editor's.
  // Pi's TuiMouseEvent: type is "press" | "release" | "click" | "move" | … and button a name, so a hover ("move")
  // must not count: only a left click does.
  handleMouse(event: { x: number; y: number; width: number; type?: string; button?: unknown }): unknown {
    if (event.y === 0 && event.type === "click" && event.button === "left") {
      if (this.options.topBorderClick?.(event.x, event.width)) return { handled: true };
    }
    return (super.handleMouse as (e: unknown) => unknown)(event);
  }

  protected renderBottomBorder(_width: number, _hiddenLineCount: number): string {
    return BOTTOM_MARK;
  }

  handleInput(data: string): void {
    // With the menu open, Enter applies the highlighted item: "/models" would submit "scoped-models". An exact
    // command of ours closes the menu first, so Enter submits what was typed.
    if (this.keys.matches(data, "tui.input.submit") && this.isShowingAutocomplete() && slashCommand(this.getText())) super.handleInput("\x1b");
    if (this.options.altDigit) {
      const n = ALT_DIGITS.find((d) => matchesKey(data, `alt+${d}` as Parameters<typeof matchesKey>[1]));
      if (n !== undefined && this.options.altDigit(n, this)) return;
    }
    if (this.options.models && this.keys.matches(data, "app.model.select")) {
      this.options.models(this);
      return;
    }
    const before = this.getText();
    super.handleInput(data);
    // A change of the text is typing, whether a key or a paste. Submit clears the text, so it is not typing.
    if (this.options.edited && this.getText() !== before && !this.keys.matches(data, "tui.input.submit")) this.options.edited();
  }
}
