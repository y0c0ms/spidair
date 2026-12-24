// The settings page as an overlay (ctx.ui.custom with overlay, docs/extensions.md "Overlay Mode"). Opened by /settings
// at the prompt. The rows come from every extension on the collect channel (_shared/settings-page.ts). Keys and rows
// are handled by the pure modules; this file wires them to Pi: value changes, a number dialog, the save notices, and
// the hand-over to Pi's own settings selector.
import type { ExtensionAPI, ExtensionContext, Theme } from "@earendil-works/pi-coding-agent";
import { matchesKey, type Component, type TUI } from "@earendil-works/pi-tui";
import {
  buildItems,
  collectRows,
  handlePageKey,
  newPageState,
  nextValue,
  parseNumber,
  saveAllRows,
  saveRow,
  type PageAction,
  type PageState,
  type SettingRow,
} from "../_shared/settings-page.ts";
import { renderSettingsLines } from "../_shared/settings-render.ts";
import { surfaced } from "./panels.ts";

const MAX_ROWS = 16;
const TITLE = "Settings";

// What the overlay returns when it closes.
export type SettingsResult = { kind: "close" } | { kind: "pi" };

interface Host {
  notify(message: string, type: "info" | "error"): void;
  input(title: string, placeholder?: string): Promise<string | undefined>;
}

// The overlay body. Holds the page state and calls the host for dialogs and notices.
export class SettingsComponent implements Component {
  state: PageState;
  readonly tui: TUI;
  readonly theme: Theme;
  readonly host: Host;
  readonly done: (result: SettingsResult) => void;

  constructor(tui: TUI, theme: Theme, rows: SettingRow[], host: Host, done: (result: SettingsResult) => void) {
    this.tui = tui;
    this.theme = theme;
    this.host = host;
    this.done = done;
    this.state = newPageState(buildItems(rows));
    this.rows = rows;
  }

  readonly rows: SettingRow[];

  render(width: number): string[] {
    const lines = renderSettingsLines(this.state, width, {
      title: TITLE,
      maxRows: MAX_ROWS,
      highlight: (t) => this.theme.fg("accent", t),
      border: (t) => this.theme.fg("borderAccent", t),
      dim: (t) => this.theme.fg("muted", t),
      warn: (t) => this.theme.fg("warning", t),
    });
    return surfaced(lines);
  }

  handleInput(data: string): void {
    const step = handlePageKey(this.state, data, {
      up: (d) => matchesKey(d, "up"),
      down: (d) => matchesKey(d, "down"),
      left: (d) => matchesKey(d, "left"),
      right: (d) => matchesKey(d, "right"),
      enter: (d) => matchesKey(d, "enter"),
      escape: (d) => matchesKey(d, "escape"),
    });
    this.state = step.state;
    if (step.action) this.act(step.action);
    this.tui.requestRender();
  }

  invalidate(): void {}

  private act(action: PageAction): void {
    switch (action.kind) {
      case "change": {
        const value = nextValue(action.row, action.row.value(), action.dir);
        this.setRow(action.row, value);
        return;
      }
      case "edit": {
        void this.editNumber(action.row);
        return;
      }
      case "save": {
        this.host.notify(saveRow(action.row, action.row.value()), "info");
        return;
      }
      case "save-all": {
        const notes = saveAllRows(this.rows);
        this.host.notify(notes.length > 0 ? notes.join("\n") : "Nothing to save: no row has a config key.", "info");
        return;
      }
      case "pi": {
        this.done({ kind: "pi" });
        return;
      }
      case "close": {
        this.done({ kind: "close" });
        return;
      }
    }
  }

  // A row setter may refuse a value (a child cannot raise a cap above its parent's). The refusal shows as a notice.
  private setRow(row: SettingRow, value: unknown): void {
    try {
      row.set(value);
    } catch (err) {
      this.host.notify(err instanceof Error ? err.message : String(err), "error");
    }
  }

  // A number row is edited in a small dialog. The value must be a number in the row's range.
  private async editNumber(row: SettingRow): Promise<void> {
    const range = `${row.min ?? "-∞"} to ${row.max ?? "∞"}`;
    const typed = await this.host.input(`${row.label} (${range})`, String(row.value()));
    if (typed === undefined) return;
    const value = parseNumber(row, typed);
    if (value === undefined) {
      this.host.notify(`${row.label} must be a number from ${range}, got "${typed}"`, "error");
      return;
    }
    this.setRow(row, value);
  }
}

// Opens the page. Resolves when it closes. `handOverPi` runs after the page closes when "Pi settings..." was chosen.
export async function openSettingsPage(pi: ExtensionAPI, ctx: ExtensionContext, handOverPi: () => void): Promise<void> {
  const rows = collectRows();
  const host: Host = {
    notify: (message, type) => ctx.ui.notify(message, type),
    input: (title, placeholder) => ctx.ui.input(title, placeholder),
  };
  const result = await ctx.ui.custom<SettingsResult>(
    (tui, theme, _keybindings, done) => new SettingsComponent(tui, theme, rows, host, done),
    { overlay: true, overlayOptions: { anchor: "center", width: "80%", maxHeight: "80%" } },
  );
  if (result?.kind === "pi") handOverPi();
}
